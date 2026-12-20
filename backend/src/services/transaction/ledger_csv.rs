//! Keep the original human-readable columns. The versioned final column carries
//! identities and exact allocations that cannot be represented by display names.
use std::collections::{HashMap, HashSet};

use chrono::{Datelike, NaiveDate, NaiveTime};
use futures::{Stream, TryStreamExt};
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::{PgConnection, PgPool, QueryBuilder};
use uuid::Uuid;

use super::{
    classify_transaction, filtered, split_amount, validate_amount, validate_currency, write_shares,
};
use crate::errors::AppError;
use crate::models::{CategoryWithSubs, CreateTransactionRequest, ImportResult, TransactionFilter};

const META: &str = "PenyCounts_v2";
const DISPLAY: [&str; 12] = [
    "备注",
    "日期",
    "分类",
    "子分类",
    "金额",
    "收支",
    "流水",
    "月份",
    "人员",
    "地点",
    "币种",
    "时间",
];

#[derive(sqlx::FromRow)]
struct ExportRow {
    note: Option<String>,
    date: NaiveDate,
    time: NaiveTime,
    currency: String,
    category: String,
    subcategory: Option<String>,
    amount: Decimal,
    r#type: String,
    location: Option<String>,
    members: Option<String>,
    metadata: String,
}

impl ExportRow {
    fn fields(self) -> [String; 13] {
        let income = self.r#type == "income";
        [
            self.note.unwrap_or_default(),
            self.date.format("%Y/%m/%d").to_string(),
            self.category,
            self.subcategory.unwrap_or_default(),
            self.amount.to_string(),
            if income { "收入" } else { "支出" }.into(),
            format!(
                "{}{} {}",
                if income { "" } else { "-" },
                self.currency,
                self.amount
            ),
            format!("{} 月", self.date.month()),
            self.members.unwrap_or_default(),
            self.location.unwrap_or_default(),
            self.currency,
            self.time.to_string(),
            self.metadata,
        ]
    }
}

pub fn export_stream(
    pool: PgPool,
    family_id: Uuid,
    filter: TransactionFilter,
) -> impl Stream<Item = Result<String, AppError>> {
    async_stream::try_stream! {
        let mut query = filtered(
            "SELECT t.note, t.date, t.time, t.currency, c.name AS category, s.name AS subcategory,
               t.amount, t.type, t.location, m.members,
               json_build_object(
                 'id', t.id, 'category', c.id, 'system', c.user_id IS NULL,
                 'subcategory', s.id, 'sub_system', s.user_id IS NULL,
                 'shares', COALESCE(m.shares, '[]'::json),
                 'gift', CASE WHEN g.id IS NOT NULL THEN json_build_object(
                   'person', g.person_name, 'relation', g.relation, 'occasion', g.occasion, 'note', g.note)
                 END
               )::text AS metadata
             FROM transactions t
             JOIN categories c ON c.id = t.category_id
             LEFT JOIN subcategories s ON s.id = t.subcategory_id
             LEFT JOIN social_gifts g ON g.transaction_id = t.id AND g.family_id = t.family_id
             LEFT JOIN LATERAL (
               SELECT string_agg(member_name, ', ' ORDER BY member_name) AS members,
                      json_agg(json_build_array(member_name, share_amount::text) ORDER BY member_name) AS shares
               FROM transaction_members WHERE transaction_id = t.id
             ) m ON true",
            family_id, &filter,
        );
        query.push(" ORDER BY t.date, t.created_at, t.id");
        let mut rows = query.build_query_as::<ExportRow>().fetch(&pool);
        let mut writer = csv::Writer::from_writer(b"\xEF\xBB\xBF".to_vec());
        writer.write_record(DISPLAY.into_iter().chain([META])).map_err(csv_error)?;
        while let Some(row) = rows.try_next().await? {
            writer.write_record(row.fields()).map_err(csv_error)?;
            if writer.get_ref().len() >= 64 * 1024 {
                yield finish(writer)?;
                writer = csv::Writer::from_writer(Vec::new());
            }
        }
        yield finish(writer)?;
    }
}

fn csv_error(_: impl std::fmt::Display) -> AppError {
    AppError::Internal("无法生成 CSV".into())
}

fn finish(writer: csv::Writer<Vec<u8>>) -> Result<String, AppError> {
    String::from_utf8(writer.into_inner().map_err(csv_error)?).map_err(csv_error)
}

#[derive(Deserialize)]
struct Metadata {
    id: Uuid,
    category: Uuid,
    system: bool,
    subcategory: Option<Uuid>,
    sub_system: bool,
    shares: Vec<(String, Decimal)>,
    gift: Option<Gift>,
}

#[derive(Deserialize)]
struct Gift {
    person: String,
    relation: Option<String>,
    occasion: String,
    note: Option<String>,
}

struct Entry {
    line: usize,
    id: Uuid,
    transaction: CreateTransactionRequest,
    shares: Vec<(String, Decimal)>,
    gift: Option<Gift>,
    source: Option<Uuid>,
}

struct Columns(HashMap<String, usize>);

impl Columns {
    fn new(header: &csv::StringRecord) -> Result<Self, AppError> {
        let mut cols = HashMap::new();
        for (index, field) in header.iter().enumerate() {
            let name = field.trim();
            if !name.is_empty() && cols.insert(name.to_owned(), index).is_some() {
                return Err(AppError::Validation(format!("重复的列名 {name}")));
            }
        }
        for name in ["日期", "收支", "金额"] {
            if !cols.contains_key(name) {
                return Err(AppError::Validation(format!("CSV 缺少必填列 {name}")));
            }
        }
        Ok(Self(cols))
    }

    fn parse(
        &self,
        line: usize,
        row: &csv::StringRecord,
        categories: &[CategoryWithSubs],
    ) -> Result<Entry, String> {
        let get = |name: &str| self.0.get(name).and_then(|&i| row.get(i)).unwrap_or("");
        let meta: Option<Metadata> = if self.0.contains_key(META) {
            Some(serde_json::from_str(get(META)).map_err(|_| "无效的交易恢复信息")?)
        } else {
            None
        };
        let kind = match get("收支").trim() {
            "支出" => "expense",
            "收入" => "income",
            _ => return Err("无效收支类型".into()),
        };
        let date_str = get("日期").trim();
        let date = NaiveDate::parse_from_str(date_str, "%Y/%m/%d")
            .or_else(|_| NaiveDate::parse_from_str(date_str, "%Y-%m-%d"))
            .map_err(|_| "无效日期")?;
        let time = match get("时间").trim() {
            "" => NaiveTime::MIN,
            t => t
                .parse()
                .or_else(|_| NaiveTime::parse_from_str(t, "%H:%M"))
                .map_err(|_| "无效时间")?,
        };
        let currency = match get("币种").trim() {
            "" => "CNY".to_owned(),
            s => s.to_uppercase(),
        };
        let amount = Decimal::from_str_exact(get("金额").trim()).map_err(|_| "无效金额")?;
        validate_amount(amount)
            .and_then(|_| validate_currency(&currency))
            .map_err(|e| e.to_string())?;
        let note = get("备注");
        let location = get("地点");
        if location.chars().count() > 255 {
            return Err("地点过长".into());
        }
        let (category_id, subcategory_id) = resolve_category(
            categories,
            kind,
            get("分类").trim(),
            self.0.contains_key("子分类").then(|| get("子分类").trim()),
            note,
            meta.as_ref(),
        )?;
        let (source, shares, gift) = if let Some(meta) = meta {
            let mut seen = HashSet::new();
            let mut sum = Decimal::ZERO;
            for (name, value) in &meta.shares {
                if name.trim().is_empty()
                    || !seen.insert(name)
                    || value.is_sign_negative()
                    || value.normalize().scale() > 2
                    || *value > amount
                {
                    return Err("无效的人员分摊".into());
                }
                sum = sum.checked_add(*value).ok_or("无效的人员分摊")?;
            }
            if !meta.shares.is_empty() && sum != amount {
                return Err("分摊合计与金额不符".into());
            }
            if let Some(gift) = &meta.gift {
                if !seen.contains(&gift.person)
                    || gift.occasion.trim().is_empty()
                    || gift.occasion.chars().count() > 255
                    || gift
                        .relation
                        .as_ref()
                        .is_some_and(|s| s.chars().count() > 100)
                    || !categories
                        .iter()
                        .any(|c| c.id == category_id && c.name.contains("人情"))
                {
                    return Err("人情对象、分类或场合无效".into());
                }
            }
            (Some(meta.id), meta.shares, meta.gift)
        } else {
            let names = get("人员").split(',').map(String::from).collect::<Vec<_>>();
            let shares = split_amount(amount, &names)
                .into_iter()
                .map(|(name, share)| (name.to_owned(), share))
                .collect();
            (None, shares, None)
        };
        if shares.iter().any(|(name, _)| name.chars().count() > 100) {
            return Err("成员名称过长".into());
        }
        Ok(Entry {
            line,
            id: Uuid::new_v4(),
            source,
            shares,
            gift,
            transaction: CreateTransactionRequest {
                category_id,
                subcategory_id,
                r#type: kind.to_owned(),
                amount,
                currency,
                date,
                time,
                note: (!note.is_empty()).then(|| note.to_owned()),
                location: (!location.is_empty()).then(|| location.to_owned()),
                members: None,
            },
        })
    }
}

// Only resolve IDs against categories visible in the destination family.
// For a different family match a unique name of the same origin and direction.
fn resolve_category(
    categories: &[CategoryWithSubs],
    kind: &str,
    name: &str,
    sub: Option<&str>,
    note: &str,
    meta: Option<&Metadata>,
) -> Result<(Uuid, Option<Uuid>), String> {
    let available = || categories.iter().filter(|c| c.r#type == kind);
    let exact = meta.and_then(|m| available().find(|c| c.id == m.category));
    let mut matches = available()
        .filter(|c| c.name == name && meta.is_none_or(|m| m.system == c.user_id.is_none()));
    let direct = if let Some(c) = exact {
        Some(c)
    } else {
        let candidate = matches.next();
        if matches.next().is_some() {
            return Err("存在同名分类，请明确分类".into());
        }
        candidate
    };
    let (category, hint) = match direct {
        Some(c) => (
            c,
            if sub.is_none() {
                classify_transaction(name, note, kind).1
            } else {
                None
            },
        ),
        None if meta.is_some() => return Err(format!("缺少分类 {name}，请先导入配置")),
        None => {
            let (guessed, child) = classify_transaction(name, note, kind);
            let fallback = if kind == "expense" {
                "其他支出"
            } else {
                "其他收入"
            };
            let system = |n: &str| available().find(|c| c.user_id.is_none() && c.name == n);
            (
                system(guessed)
                    .or_else(|| system(fallback))
                    .ok_or("未找到匹配分类")?,
                child,
            )
        }
    };
    if let Some(id) = meta.and_then(|m| m.subcategory) {
        if category.subcategories.iter().any(|s| s.id == id) {
            return Ok((category.id, Some(id)));
        }
    }
    let child = sub.filter(|s| !s.is_empty()).or(hint);
    let mut candidates = category.subcategories.iter().filter(|s| {
        Some(s.name.as_str()) == child && meta.is_none_or(|m| m.sub_system == s.user_id.is_none())
    });
    let id = candidates.next().map(|s| s.id);
    if candidates.next().is_some() {
        return Err("存在同名子分类，请明确分类".into());
    }
    if id.is_none() && meta.is_some_and(|m| m.subcategory.is_some()) {
        return Err("缺少子分类，请先导入配置".into());
    }
    Ok((category.id, id))
}

fn skip(report: &mut ImportResult, line: usize, error: &str) {
    report.skipped += 1;
    if report.errors.len() < 100 {
        report.errors.push(format!("行 {line}，{error}"));
    }
}

async fn insert_batch(
    conn: &mut PgConnection,
    user: Uuid,
    family: Uuid,
    batch: &mut Vec<Entry>,
    report: &mut ImportResult,
) -> Result<(), AppError> {
    let sources: Vec<_> = batch.iter().filter_map(|e| e.source).collect();
    if !sources.is_empty() {
        // Namespace restored IDs per destination. Replaying a v2 file must
        // never duplicate a transaction or replace edits to an existing row.
        let mut ids: HashMap<Uuid, Uuid> = sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT source, uuid_generate_v5($1, source::text)
             FROM unnest($2::uuid[]) AS source
             WHERE NOT EXISTS (SELECT FROM transactions WHERE family_id = $1 AND id = source)",
        )
        .bind(family)
        .bind(sources)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .collect();
        batch.retain_mut(|entry| {
            let Some(source) = entry.source else {
                return true;
            };
            if let Some(id) = ids.remove(&source) {
                entry.id = id;
                true
            } else {
                skip(report, entry.line, "该交易已存在");
                false
            }
        });
    }
    if batch.is_empty() {
        return Ok(());
    }

    let mut q = QueryBuilder::new(
        "INSERT INTO transactions (id, user_id, family_id, category_id, subcategory_id, type,
            amount, currency, date, time, location, note) ",
    );
    q.push_values(batch.iter(), |mut b, entry| {
        let row = &entry.transaction;
        b.push_bind(entry.id)
            .push_bind(user)
            .push_bind(family)
            .push_bind(row.category_id)
            .push_bind(row.subcategory_id)
            .push_bind(&row.r#type)
            .push_bind(row.amount)
            .push_bind(&row.currency)
            .push_bind(row.date)
            .push_bind(row.time)
            .push_bind(&row.location)
            .push_bind(&row.note);
    });
    let inserted: HashSet<Uuid> = q
        .push(" ON CONFLICT (id) DO NOTHING RETURNING id")
        .build_query_scalar()
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .collect();
    report.imported += inserted.len();
    batch.retain(|entry| {
        if inserted.contains(&entry.id) {
            return true;
        }
        skip(report, entry.line, "该交易已恢复");
        false
    });

    let shares: Vec<_> = batch
        .iter()
        .flat_map(|entry| {
            entry
                .shares
                .iter()
                .map(|(name, amount)| (entry.id, name.as_str(), *amount))
        })
        .collect();
    write_shares(conn, user, family, &shares).await?;

    let gifts = batch
        .iter()
        .filter_map(|e| e.gift.as_ref().map(|g| (e, g)))
        .collect::<Vec<_>>();
    if !gifts.is_empty() {
        let mut q = QueryBuilder::new(
            "INSERT INTO social_gifts (user_id, family_id, transaction_id, type, person_name,
                relation, occasion, amount, currency, date, note) ",
        );
        q.push_values(gifts, |mut b, (entry, gift)| {
            let row = &entry.transaction;
            b.push_bind(user)
                .push_bind(family)
                .push_bind(entry.id)
                .push_bind(if row.r#type == "income" {
                    "receive"
                } else {
                    "give"
                })
                .push_bind(&gift.person)
                .push_bind(&gift.relation)
                .push_bind(&gift.occasion)
                .push_bind(row.amount)
                .push_bind(&row.currency)
                .push_bind(row.date)
                .push_bind(&gift.note);
        });
        q.build().execute(&mut *conn).await?;
    }
    batch.clear();
    Ok(())
}

pub async fn import_csv(
    pool: &PgPool,
    user: Uuid,
    family: Uuid,
    content: &str,
) -> Result<ImportResult, AppError> {
    let mut reader = csv::Reader::from_reader(content.trim_start_matches('\u{feff}').as_bytes());
    let header = reader
        .headers()
        .map_err(|_| AppError::Validation("无效 CSV 表头".into()))?;
    let columns = Columns::new(header)?;
    let categories = crate::services::category::get_all_categories_with_subs(pool, family).await?;
    let mut report = ImportResult {
        total: 0,
        imported: 0,
        skipped: 0,
        errors: Vec::new(),
    };
    let mut batch = Vec::with_capacity(500);
    let mut tx = pool.begin().await?;
    for result in reader.records() {
        report.total += 1;
        let line = report.total + 1;
        match result
            .map_err(|_| "列数或格式不正确".to_owned())
            .and_then(|row| columns.parse(line, &row, &categories))
        {
            Ok(entry) => batch.push(entry),
            Err(err) => skip(&mut report, line, &err),
        }
        if batch.len() == 500 {
            insert_batch(&mut tx, user, family, &mut batch, &mut report).await?;
        }
    }
    insert_batch(&mut tx, user, family, &mut batch, &mut report).await?;
    tx.commit().await?;
    Ok(report)
}
