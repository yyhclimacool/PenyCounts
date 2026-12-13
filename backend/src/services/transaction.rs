use std::collections::HashMap;
use std::str::FromStr;

use chrono::{Datelike, NaiveTime, Utc};
use futures::TryStreamExt;
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::errors::AppError;
use crate::models::{
    CreateTransactionRequest, ImportResult, PaginatedResponse, Transaction, TransactionFilter,
    TransactionMember,
};

pub async fn create_transaction(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    req: CreateTransactionRequest,
) -> Result<Transaction, AppError> {
    let mut tx = pool.begin().await?;
    let transaction = insert_transaction(&mut tx, user_id, family_id, &req).await?;
    tx.commit().await?;
    Ok(transaction)
}

/// Insert a transaction plus its member shares on an existing connection, so
/// callers can bundle it with other writes in one DB transaction.
pub(crate) async fn insert_transaction(
    conn: &mut PgConnection,
    user_id: Uuid,
    family_id: Uuid,
    req: &CreateTransactionRequest,
) -> Result<Transaction, AppError> {
    validate_transaction(conn, family_id, req).await?;
    let transaction = sqlx::query_as::<_, Transaction>(
        "INSERT INTO transactions (id, user_id, family_id, category_id, subcategory_id, type, amount, currency, date, time, location, note, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         RETURNING *",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(family_id)
    .bind(req.category_id)
    .bind(req.subcategory_id)
    .bind(&req.r#type)
    .bind(req.amount)
    .bind(&req.currency)
    .bind(req.date)
    .bind(req.time)
    .bind(&req.location)
    .bind(&req.note)
    .bind(Utc::now())
    .fetch_one(&mut *conn)
    .await?;

    if let Some(members) = &req.members {
        write_members(conn, user_id, family_id, transaction.id, req.amount, members).await?;
    }

    Ok(transaction)
}

pub(crate) fn validate_amount(amount: Decimal) -> Result<(), AppError> {
    if amount <= Decimal::ZERO
        || amount.normalize().scale() > 2
        || amount >= Decimal::from(10_000_000_000_000_i64)
    {
        return Err(AppError::Validation(
            "金额须大于零，整数最多 13 位，小数最多两位".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_currency(currency: &str) -> Result<(), AppError> {
    if currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase()) {
        return Err(AppError::Validation("请使用三位大写币种代码".into()));
    }
    Ok(())
}

async fn validate_transaction(
    conn: &mut PgConnection,
    family_id: Uuid,
    req: &CreateTransactionRequest,
) -> Result<(), AppError> {
    validate_amount(req.amount)?;
    validate_currency(&req.currency)?;
    let valid = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT FROM categories c
            WHERE c.id = $1 AND (c.user_id IS NULL OR c.family_id = $2) AND c.type = $3
            AND ($4::uuid IS NULL OR EXISTS (
                SELECT FROM subcategories s WHERE s.id = $4 AND s.category_id = c.id
                AND (s.user_id IS NULL OR s.family_id = $2))))",
    )
    .bind(req.category_id)
    .bind(family_id)
    .bind(&req.r#type)
    .bind(req.subcategory_id)
    .fetch_one(&mut *conn)
    .await?;
    if !valid {
        return Err(AppError::Validation("分类、子分类或收支方向不匹配".into()));
    }
    Ok(())
}

// Stable order keeps the extra cents with the same people after CSV round trips.
fn split_amount(amount: Decimal, members: &[String]) -> Vec<(&str, Decimal)> {
    let mut names: Vec<_> = members
        .iter()
        .map(|m| m.trim())
        .filter(|m| !m.is_empty())
        .collect();
    names.sort_unstable();
    names.dedup();
    let count = names.len() as i64;
    if count == 0 {
        return Vec::new();
    }
    let mut normalized = amount;
    normalized.rescale(2);
    let cents = normalized.mantissa() as i64;
    names
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let extra = i64::from((i as i64) < cents % count);
            (name, Decimal::new(cents / count + extra, 2))
        })
        .collect()
}

async fn write_shares(
    conn: &mut PgConnection,
    user_id: Uuid,
    family_id: Uuid,
    rows: &[(Uuid, &str, Decimal)],
) -> Result<(), AppError> {
    if rows.is_empty() {
        return Ok(());
    }
    for chunk in rows.chunks(5000) {
        let mut q = QueryBuilder::new(
            "INSERT INTO transaction_members (transaction_id, member_name, share_amount) ",
        );
        q.push_values(chunk, |mut b, (id, name, share)| {
            b.push_bind(*id).push_bind(*name).push_bind(*share);
        });
        q.build().execute(&mut *conn).await?;
    }
    let mut names: Vec<_> = rows.iter().map(|r| r.1).collect();
    names.sort_unstable();
    names.dedup();
    sqlx::query(
        "INSERT INTO members (user_id, family_id, name)
         SELECT $1, $2, name FROM unnest($3::text[]) AS names(name)
         ORDER BY name ON CONFLICT (family_id, name) DO NOTHING",
    )
    .bind(user_id)
    .bind(family_id)
    .bind(names)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn write_members(
    conn: &mut PgConnection,
    user_id: Uuid,
    family_id: Uuid,
    txn_id: Uuid,
    amount: Decimal,
    members: &[String],
) -> Result<(), AppError> {
    let rows: Vec<_> = split_amount(amount, members)
        .into_iter()
        .map(|(name, share)| (txn_id, name, share))
        .collect();
    write_shares(conn, user_id, family_id, &rows).await
}

pub async fn get_transaction(
    pool: &PgPool,
    family_id: Uuid,
    txn_id: Uuid,
) -> Result<Transaction, AppError> {
    let txn = sqlx::query_as::<_, Transaction>(
        "SELECT * FROM transactions WHERE id = $1 AND family_id = $2",
    )
    .bind(txn_id)
    .bind(family_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Transaction not found".to_string()))?;
    Ok(txn)
}

pub async fn get_transaction_members(
    pool: &PgPool,
    family_id: Uuid,
    txn_id: Uuid,
) -> Result<Vec<TransactionMember>, AppError> {
    // A left join distinguishes an empty split from a missing or inaccessible entry.
    let rows: Vec<(Option<Uuid>, Option<String>, Option<Decimal>)> = sqlx::query_as(
        "SELECT m.id, m.member_name, m.share_amount FROM transactions t
         LEFT JOIN transaction_members m ON m.transaction_id = t.id
         WHERE t.id = $1 AND t.family_id = $2 ORDER BY m.member_name",
    )
    .bind(txn_id)
    .bind(family_id)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Err(AppError::NotFound("Transaction not found".into()));
    }
    Ok(rows
        .into_iter()
        .filter_map(|(id, name, share)| {
            Some(TransactionMember {
                id: id?,
                transaction_id: txn_id,
                member_name: name?,
                share_amount: share?,
            })
        })
        .collect())
}

pub(crate) fn pagination(page: Option<u32>, size: Option<u32>) -> (u32, u32, i64) {
    let page = page.unwrap_or(1).max(1);
    let size = size.unwrap_or(20).clamp(1, 100);
    (page, size, i64::from(page - 1) * i64::from(size))
}

fn filtered<'a>(
    select: &str,
    family_id: Uuid,
    f: &'a TransactionFilter,
) -> QueryBuilder<'a, Postgres> {
    let mut q = QueryBuilder::new(select.to_owned());
    q.push(" WHERE t.family_id = ").push_bind(family_id);
    macro_rules! condition {
        ($field:expr, $sql:literal) => {
            if let Some(value) = $field {
                q.push(concat!(" AND ", $sql)).push_bind(value);
            }
        };
    }
    condition!(f.start_date, "t.date >= ");
    condition!(f.end_date, "t.date <= ");
    condition!(f.category_id, "t.category_id = ");
    condition!(f.subcategory_id, "t.subcategory_id = ");
    condition!(f.r#type.as_deref(), "t.type = ");
    condition!(f.currency.as_deref(), "t.currency = ");
    condition!(f.min_amount, "t.amount >= ");
    condition!(f.max_amount, "t.amount <= ");
    if let Some(name) = &f.member_name {
        q.push(" AND EXISTS (SELECT FROM transaction_members m WHERE m.transaction_id = t.id AND m.member_name = ")
            .push_bind(name).push(")");
    }
    if let Some(text) = f.search.as_deref().filter(|s| !s.is_empty()) {
        let pattern = format!("%{text}%");
        q.push(" AND (t.note ILIKE ").push_bind(pattern.clone())
            .push(" OR t.location ILIKE ").push_bind(pattern.clone())
            .push(" OR EXISTS (SELECT FROM transaction_members m WHERE m.transaction_id = t.id AND m.member_name ILIKE ")
            .push_bind(pattern).push("))");
    }
    q
}

pub async fn list_transactions(
    pool: &PgPool,
    family_id: Uuid,
    filter: TransactionFilter,
) -> Result<PaginatedResponse<Transaction>, AppError> {
    let (page, per_page, offset) = pagination(filter.page, filter.per_page);
    let total = filtered("SELECT COUNT(*) FROM transactions t", family_id, &filter)
        .build_query_scalar()
        .fetch_one(pool)
        .await?;
    let data = filtered("SELECT t.* FROM transactions t", family_id, &filter)
        .push(" ORDER BY t.date DESC, t.time DESC, t.id LIMIT ")
        .push_bind(i64::from(per_page))
        .push(" OFFSET ")
        .push_bind(offset)
        .build_query_as()
        .fetch_all(pool)
        .await?;
    Ok(PaginatedResponse {
        data,
        total,
        page,
        per_page,
    })
}

pub async fn update_transaction(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    txn_id: Uuid,
    req: CreateTransactionRequest,
) -> Result<Transaction, AppError> {
    let mut tx = pool.begin().await?;
    let transaction = update_transaction_in(&mut tx, user_id, family_id, txn_id, &req).await?;

    let counterpart: Option<String> = sqlx::query_scalar(
        "SELECT person_name FROM social_gifts WHERE transaction_id = $1 AND family_id = $2 FOR UPDATE",
    ).bind(txn_id).bind(family_id).fetch_optional(&mut *tx).await?;
    if let Some(old) = counterpart {
        let social: bool =
            sqlx::query_scalar("SELECT name LIKE '%人情%' FROM categories WHERE id = $1")
                .bind(req.category_id)
                .fetch_one(&mut *tx)
                .await?;
        let shares = split_amount(req.amount, req.members.as_deref().unwrap_or_default());
        let person = match shares.as_slice() {
            [(name, _)] => *name,
            many if many.iter().any(|(name, _)| *name == old) => &old,
            _ => {
                return Err(AppError::Validation(
                    "请保留人情往来的对方，或只指定一位新成员".into(),
                ))
            }
        };
        if !social {
            return Err(AppError::Validation(
                "关联人情记录的交易须使用人情分类".into(),
            ));
        }
        sqlx::query(
            "UPDATE social_gifts SET amount = $1, date = $2,
             type = CASE WHEN $3 = 'income' THEN 'receive' ELSE 'give' END,
             person_name = $4, currency = $5 WHERE transaction_id = $6 AND family_id = $7",
        )
        .bind(transaction.amount)
        .bind(transaction.date)
        .bind(&transaction.r#type)
        .bind(person)
        .bind(&transaction.currency)
        .bind(txn_id)
        .bind(family_id)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(transaction)
}

/// Overwrite a transaction and replace its member shares on an existing
/// connection. `req.members = None` clears the members.
pub(crate) async fn update_transaction_in(
    conn: &mut PgConnection,
    user_id: Uuid,
    family_id: Uuid,
    txn_id: Uuid,
    req: &CreateTransactionRequest,
) -> Result<Transaction, AppError> {
    validate_transaction(conn, family_id, req).await?;
    let transaction = sqlx::query_as::<_, Transaction>(
        "UPDATE transactions
         SET category_id = $1, subcategory_id = $2, type = $3, amount = $4, currency = $5,
             date = $6, time = $7, location = $8, note = $9
         WHERE id = $10 AND family_id = $11
         RETURNING *",
    )
    .bind(req.category_id)
    .bind(req.subcategory_id)
    .bind(&req.r#type)
    .bind(req.amount)
    .bind(&req.currency)
    .bind(req.date)
    .bind(req.time)
    .bind(&req.location)
    .bind(&req.note)
    .bind(txn_id)
    .bind(family_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| AppError::NotFound("Transaction not found".to_string()))?;

    sqlx::query("DELETE FROM transaction_members WHERE transaction_id = $1")
        .bind(txn_id)
        .execute(&mut *conn)
        .await?;

    if let Some(members) = &req.members {
        write_members(conn, user_id, family_id, txn_id, req.amount, members).await?;
    }

    Ok(transaction)
}

pub async fn export_csv(
    pool: &PgPool,
    family_id: Uuid,
    filter: TransactionFilter,
) -> Result<String, AppError> {
    let mut query = filtered(
        "SELECT t.note, t.date, t.time, t.currency, c.name as category_name, s.name as subcategory_name,
           t.amount, t.type, t.location,
           COALESCE((SELECT string_agg(DISTINCT m.member_name, ', ' ORDER BY m.member_name)
                     FROM transaction_members m WHERE m.transaction_id = t.id), '') as members
         FROM transactions t
         LEFT JOIN categories c ON c.id = t.category_id
         LEFT JOIN subcategories s ON s.id = t.subcategory_id",
        family_id, &filter,
    );
    query.push(" ORDER BY t.date, t.created_at, t.id");
    let mut rows = query.build_query_as::<ExportRow>().fetch(pool);
    let mut csv =
        String::from("\u{FEFF}备注,日期,分类,子分类,金额,收支,流水,月份,人员,地点,币种,时间\n");
    while let Some(row) = rows.try_next().await? {
        let note = row.note.as_deref().unwrap_or("");
        let date_str = row.date.format("%Y/%m/%d").to_string();
        let cat = row.category_name.as_deref().unwrap_or("");
        let sub = row.subcategory_name.as_deref().unwrap_or("");
        let amount_f = row.amount.to_string();
        let type_label = if row.r#type == "income" { "收入" } else { "支出" };
        let flow = if row.r#type == "income" {
            format!("{} {}", row.currency, row.amount)
        } else {
            format!("-{} {}", row.currency, row.amount)
        };
        let flow = csv_escape(&flow);
        let month = format!("{} 月", row.date.month());
        let members = &row.members;
        let location = row.location.as_deref().unwrap_or("");

        let escaped_note = csv_escape(note);
        let escaped_cat = csv_escape(cat);
        let escaped_sub = csv_escape(sub);
        let escaped_members = csv_escape(members);
        let escaped_location = csv_escape(location);

        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{}\n",
            escaped_note,
            date_str,
            escaped_cat,
            escaped_sub,
            amount_f,
            type_label,
            flow,
            month,
            escaped_members,
            escaped_location,
            csv_escape(&row.currency),
            row.time
        ));
    }

    Ok(csv)
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains(['\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[derive(sqlx::FromRow)]
struct ExportRow {
    time: NaiveTime,
    currency: String,
    note: Option<String>,
    date: chrono::NaiveDate,
    category_name: Option<String>,
    subcategory_name: Option<String>,
    amount: Decimal,
    r#type: String,
    location: Option<String>,
    members: String,
}

pub async fn clear_all_transactions(
    pool: &PgPool,
    family_id: Uuid,
) -> Result<u64, AppError> {
    // Clear transactions and the family's members atomically. transaction_members
    // rows cascade-delete with their transactions; members has no FK from them,
    // so it can be cleared independently.
    let mut tx = pool.begin().await?;

    let result = sqlx::query("DELETE FROM transactions WHERE family_id = $1")
        .bind(family_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("DELETE FROM members WHERE family_id = $1")
        .bind(family_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(result.rows_affected())
}

pub async fn delete_transaction(
    pool: &PgPool,
    family_id: Uuid,
    txn_id: Uuid,
) -> Result<(), AppError> {
    let result =
        sqlx::query("DELETE FROM transactions WHERE id = $1 AND family_id = $2")
            .bind(txn_id)
            .bind(family_id)
            .execute(pool)
            .await?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("Transaction not found".to_string()));
    }
    Ok(())
}

fn has_keyword(text: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| text.contains(kw))
}

fn classify_transaction(csv_cat: &str, note: &str, txn_type: &str) -> (&'static str, Option<&'static str>) {
    let text = format!("{} {}", csv_cat.trim(), note.trim()).to_lowercase();

    // ── 收入 ──
    if txn_type == "income" {
        if has_keyword(&text, &["饭补", "补贴"]) {
            return ("工资薪酬", Some("补贴"));
        }
        if has_keyword(&text, &["顺风车", "兼职", "外快"]) {
            return ("兼职副业", Some("兼职"));
        }
        if has_keyword(&text, &["红包", "压岁", "礼金", "人情", "见面"]) {
            return ("人情收入", Some("收到红包"));
        }
        return ("其他收入", Some("其他"));
    }

    // ── 支出 ──

    // 人情往来
    if csv_cat == "人情往来"
        || has_keyword(&text, &["红包", "礼金", "拜年", "喜酒", "见面礼", "压岁钱"])
    {
        let sub = if has_keyword(&text, &["买衣服", "摇摇椅", "买鞋", "高血压药", "摘草莓"]) {
            "礼物"
        } else {
            "红包礼金"
        };
        return ("人情往来", Some(sub));
    }

    // 金融保险
    if csv_cat == "社保缴费保险"
        || has_keyword(&text, &["保险", "社保", "众安", "信用卡还款", "还房贷"])
    {
        if text.contains("还房贷") {
            return ("居家生活", Some("房租/房贷"));
        }
        return ("金融保险", Some("保险费"));
    }

    // 医疗健康
    if csv_cat == "看病药品保健"
        || has_keyword(&text, &[
            "挂号", "门诊", "医院", "挂水", "中药", "买药", "药品",
            "体检", "蛋白粉", "保健", "靶向", "肠胃", "心脏检查", "免疫", "钙片",
        ])
    {
        let sub = if has_keyword(&text, &["挂号", "门诊", "挂水", "检查", "肠胃", "心脏"]) {
            "门诊挂号"
        } else if has_keyword(&text, &["中药", "买药", "药品", "靶向", "药", "钙片"]) {
            "药品"
        } else if text.contains("体检") {
            "体检"
        } else {
            "保健品"
        };
        return ("医疗健康", Some(sub));
    }

    // 教育学习
    if csv_cat == "教育费"
        || csv_cat == "玩具育儿教育"
        || has_keyword(&text, &["学费", "学杂", "杂费", "玩具", "自行车", "三棱镜", "四驱"])
    {
        let sub = if has_keyword(&text, &["学费", "学杂", "杂费"]) {
            "学费"
        } else {
            "培训课程"
        };
        return ("教育学习", Some(sub));
    }

    // 交通出行
    if csv_cat == "爱车养车停车"
        || csv_cat == "交通和旅行"
        || has_keyword(&text, &[
            "加油", "停车", "打车", "出租", "地铁", "公交", "高速", "过路",
            "通行", "火车票", "罚款", "违章", "违停", "车船", "车险", "交强", "etc",
        ])
    {
        let sub = if text.contains("加油") {
            "加油"
        } else if text.contains("停车") {
            "停车费"
        } else if has_keyword(&text, &["打车", "出租", "高德打车", "滴滴"]) {
            "打车"
        } else if has_keyword(&text, &["高速", "过路", "etc", "通行", "火车"]) {
            "高速过路"
        } else if has_keyword(&text, &["地铁", "公交"]) {
            "公交地铁"
        } else {
            "车辆保养"
        };
        return ("交通出行", Some(sub));
    }

    // 居家生活
    if csv_cat == "生活缴费"
        || csv_cat == "生活费"
        || has_keyword(&text, &["燃气", "电费", "水电", "水费", "自来水", "物业", "快递费"])
    {
        let sub = if has_keyword(&text, &["燃气", "电费", "水电", "水费", "自来水"]) {
            "水电燃气"
        } else if text.contains("物业") {
            "物业费"
        } else {
            "家居用品"
        };
        return ("居家生活", Some(sub));
    }

    // 购物消费 - 服饰鞋包
    if csv_cat == "家居服饰鞋帽"
        || has_keyword(&text, &[
            "衣服", "鞋", "裤", "内裤", "文胸", "棉袄", "大衣", "马甲",
            "始祖鸟", "hoka", "拉杆箱", "背心裙", "貂皮", "暖宝", "羽绒",
            "adidas", "balabala", "过年装饰",
        ])
    {
        return ("购物消费", Some("服饰鞋包"));
    }

    // 通讯网络（话费/宽带/会员订阅）—— 放在数码电子之前优先匹配
    if csv_cat == "通讯网络"
        || has_keyword(&text, &[
            "话费", "充话费", "流量充值", "中国移动", "中国联通", "中国电信",
            "宽带", "网费", "网络费", "光纤", "上网费",
            "会员", "vip", "视频会员", "音乐会员", "订阅", "爱奇艺", "优酷",
            "腾讯视频", "芒果tv", "哔哩哔哩", "b站", "网飞", "netflix",
            "spotify", "网盘", "云盘", "百度网盘",
        ])
    {
        let sub = if has_keyword(&text, &[
            "话费", "充话费", "流量充值", "中国移动", "中国联通", "中国电信",
        ]) {
            "手机话费"
        } else if has_keyword(&text, &["宽带", "网费", "网络费", "光纤", "上网费"]) {
            "宽带网络"
        } else {
            "会员订阅"
        };
        return ("通讯网络", Some(sub));
    }

    // 购物消费 - 数码电子
    if csv_cat == "电子充值"
        || has_keyword(&text, &[
            "airpods", "iphone", "大疆", "电视屏幕", "app store",
            "苹果", "充值", "百度", "夸克", "阿里云",
            "微信读书", "腾讯", "qq", "迅雷", "cursor", "vpn",
        ])
    {
        return ("购物消费", Some("数码电子"));
    }

    // 购物消费 - 化妆护肤
    if csv_cat == "美容美发护肤"
        || has_keyword(&text, &["护肤", "化妆", "做头发", "梳子", "美妆", "卷发", "美容"])
    {
        return ("购物消费", Some("化妆护肤"));
    }

    // 购物消费 - 日用百货
    if csv_cat == "日常生活用品"
        || has_keyword(&text, &[
            "洗手液", "抽纸", "防尘罩", "鲜花", "除臭", "伞", "木条",
            "手套", "清洁", "油壶", "锅", "卫生棉", "手机壳", "手机壳",
        ])
    {
        return ("购物消费", Some("日用百货"));
    }

    // 购物消费 - 母婴用品
    if has_keyword(&text, &["水杯", "母婴"]) {
        return ("购物消费", Some("母婴用品"));
    }

    // 购物消费 - generic
    if csv_cat == "购物"
        || has_keyword(&text, &["珍珠", "吊坠", "手表", "彩灯", "装饰", "钻戒"])
    {
        return ("购物消费", None);
    }

    // 餐饮美食
    if csv_cat == "早中晚餐"
        || csv_cat == "日常买菜零食"
        || has_keyword(&text, &[
            "午饭", "午餐", "晚饭", "晚餐", "早餐", "食堂", "外卖",
            "买菜", "零食", "水果", "草莓", "面馆", "超市", "吃饭",
            "美团", "盒马", "叮咚", "百果园", "卤", "糕点", "小笼包",
            "可乐", "北冰洋", "海鲜", "螺狮粉", "辣子鸡", "火腿",
            "面包", "鸡蛋", "香槟", "矿泉水", "炸串", "老乡鸡",
            "知味观", "卷饼", "好利来", "澳洲牛奶",
        ])
    {
        let sub = if has_keyword(&text, &["午饭", "午餐"]) {
            "午餐"
        } else if has_keyword(&text, &["晚饭", "晚餐"]) {
            "晚餐"
        } else if has_keyword(&text, &["早餐", "早饭"]) {
            "早餐"
        } else if text.contains("外卖") || (text.contains("美团") && !text.contains("买菜")) {
            "外卖"
        } else if has_keyword(&text, &["吃饭", "涮肉", "烤肉", "火锅", "面馆", "老乡鸡", "聚餐"]) {
            "聚餐"
        } else if csv_cat == "日常买菜零食"
            || has_keyword(&text, &[
                "买菜", "菜场", "菜市场", "生鲜", "蔬菜", "盒马", "叮咚",
                "超市", "百果园", "水果", "草莓", "鸡蛋", "海鲜", "火腿",
            ])
        {
            "日常买菜"
        } else {
            "零食饮料"
        };
        return ("餐饮美食", Some(sub));
    }

    // 休闲娱乐
    if csv_cat == "娱乐消遣"
        || has_keyword(&text, &[
            "滑雪", "乒乓", "运动", "电影", "烟花", "游玩",
            "上香", "竹径", "农庄",
        ])
    {
        let sub = if has_keyword(&text, &["滑雪", "旅游", "游玩", "上香", "竹径", "农庄"]) {
            "旅游度假"
        } else if has_keyword(&text, &["乒乓", "运动"]) {
            "运动健身"
        } else if text.contains("电影") {
            "电影演出"
        } else {
            "运动健身"
        };
        return ("休闲娱乐", Some(sub));
    }

    ("其他支出", Some("其他"))
}

async fn insert_batch(
    conn: &mut PgConnection,
    user_id: Uuid,
    family_id: Uuid,
    batch: &[(Uuid, CreateTransactionRequest)],
) -> Result<(), AppError> {
    if batch.is_empty() {
        return Ok(());
    }
    let mut q = QueryBuilder::new(
        "INSERT INTO transactions (id, user_id, family_id, category_id, subcategory_id, type,
         amount, currency, date, time, location, note, created_at) ",
    );
    q.push_values(batch, |mut b, (id, row)| {
        b.push_bind(*id)
            .push_bind(user_id)
            .push_bind(family_id)
            .push_bind(row.category_id)
            .push_bind(row.subcategory_id)
            .push_bind(&row.r#type)
            .push_bind(row.amount)
            .push_bind(&row.currency)
            .push_bind(row.date)
            .push_bind(row.time)
            .push_bind(&row.location)
            .push_bind(&row.note)
            .push_bind(Utc::now());
    });
    q.build().execute(&mut *conn).await?;
    let shares: Vec<_> = batch
        .iter()
        .flat_map(|(id, row)| {
            split_amount(row.amount, row.members.as_deref().unwrap_or_default())
                .into_iter()
                .map(move |(name, share)| (*id, name, share))
        })
        .collect();
    write_shares(conn, user_id, family_id, &shares).await
}

pub async fn import_csv(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    content: &str,
) -> Result<ImportResult, AppError> {
    let categories =
        crate::services::category::get_all_categories_with_subs(pool, family_id).await?;

    struct CatInfo {
        id: Uuid,
        subs: HashMap<String, Uuid>,
    }
    let mut cat_lookup: HashMap<(String, String), CatInfo> = HashMap::new();
    for cat in &categories {
        let subs: HashMap<String, Uuid> = cat
            .subcategories
            .iter()
            .map(|s| (s.name.clone(), s.id))
            .collect();
        cat_lookup.insert(
            (cat.name.clone(), cat.r#type.clone()),
            CatInfo { id: cat.id, subs },
        );
    }

    let content = content.trim_start_matches('\u{feff}');
    let mut reader = csv::Reader::from_reader(content.as_bytes());

    // Map columns by header name so we support both the old layout and the new
    // export format that inserts a 「子分类」 column at index 3. Fallbacks match
    // the legacy positional layout.
    let header = reader.headers().ok().cloned();
    let find = |name: &str| -> Option<usize> {
        header
            .as_ref()
            .and_then(|h| h.iter().position(|c| c.trim() == name))
    };
    let idx_note = find("备注").unwrap_or(0);
    let idx_date = find("日期").unwrap_or(1);
    let idx_cat = find("分类").unwrap_or(2);
    let idx_sub = find("子分类");
    let idx_currency = find("币种");
    let idx_time = find("时间");
    let idx_amount = find("金额").unwrap_or(3);
    let idx_type = find("收支").unwrap_or(4);
    let idx_member = find("人员").unwrap_or(7);
    let idx_location = find("地点").unwrap_or(8);

    let mut total = 0usize;
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut errors: Vec<String> = vec![];

    let mut tx = pool.begin().await?;

    let mut batch = Vec::with_capacity(500);
    for result in reader.records() {
        total += 1;
        let row = total + 1;
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                errors.push(format!("行 {}: 解析错误 - {}", row, e));
                skipped += 1;
                continue;
            }
        };

        let note = record.get(idx_note).unwrap_or("").trim().to_string();
        let date_str = record.get(idx_date).unwrap_or("").trim();
        let csv_category = record.get(idx_cat).unwrap_or("").trim().to_string();
        let csv_sub = idx_sub
            .and_then(|i| record.get(i))
            .unwrap_or("")
            .trim()
            .to_string();
        let amount_str = record.get(idx_amount).unwrap_or("").trim();
        let type_str = record.get(idx_type).unwrap_or("").trim();
        let member_str = record.get(idx_member).unwrap_or("").trim().to_string();
        let location = record.get(idx_location).unwrap_or("").trim().to_string();

        let date = match chrono::NaiveDate::parse_from_str(date_str, "%Y/%m/%d") {
            Ok(d) => d,
            Err(_) => {
                errors.push(format!("行 {}: 无效日期 '{}'", row, date_str));
                skipped += 1;
                continue;
            }
        };

        let amount = match Decimal::from_str(amount_str) {
            Ok(a) => a,
            Err(_) => {
                errors.push(format!("行 {}: 无效金额 '{}'", row, amount_str));
                skipped += 1;
                continue;
            }
        };

        let currency = idx_currency
            .and_then(|i| record.get(i))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("CNY")
            .to_uppercase();
        let time = match idx_time.and_then(|i| record.get(i)).map(str::trim) {
            None | Some("") => NaiveTime::MIN,
            Some(v) => match v
                .parse::<NaiveTime>()
                .or_else(|_| NaiveTime::parse_from_str(v, "%H:%M"))
            {
                Ok(t) => t,
                Err(_) => {
                    errors.push(format!("行 {row}: 无效时间 '{v}'"));
                    skipped += 1;
                    continue;
                }
            },
        };
        if let Err(e) = validate_amount(amount).and_then(|_| validate_currency(&currency)) {
            errors.push(format!("行 {row}: {e}"));
            skipped += 1;
            continue;
        }
        let txn_type = match type_str {
            "支出" => "expense",
            "收入" => "income",
            _ => {
                errors.push(format!("行 {}: 无效收支类型 '{}'", row, type_str));
                skipped += 1;
                continue;
            }
        };

        // Prefer the explicit 分类/子分类 columns when they match real categories
        // (i.e. our own export format round-trips exactly). Otherwise fall back to
        // keyword-based classification for free-form / external CSVs.
        let direct = cat_lookup.get(&(csv_category.clone(), txn_type.to_string()));
        let (category_id, subcategory_id) = if let Some(info) = direct {
            let sid = if !csv_sub.is_empty() {
                info.subs.get(&csv_sub).copied()
            } else {
                None
            };
            // Preserve an explicitly empty subcategory in an exported ledger.
            let sid = sid.or_else(|| {
                if idx_sub.is_some() && csv_sub.is_empty() {
                    return None;
                }
                let (_, kw_sub) = classify_transaction(&csv_category, &note, txn_type);
                kw_sub.and_then(|name| info.subs.get(name).copied())
            });
            (info.id, sid)
        } else {
            let (cat_name, sub_name) = classify_transaction(&csv_category, &note, txn_type);
            let cat_key = (cat_name.to_string(), txn_type.to_string());
            if let Some(info) = cat_lookup.get(&cat_key) {
                let sid = sub_name.and_then(|name| info.subs.get(name).copied());
                (info.id, sid)
            } else {
                let fallback = if txn_type == "expense" { "其他支出" } else { "其他收入" };
                let fb_key = (fallback.to_string(), txn_type.to_string());
                if let Some(info) = cat_lookup.get(&fb_key) {
                    let sid = info.subs.get("其他").copied();
                    (info.id, sid)
                } else {
                    errors.push(format!("行 {}: 未找到匹配分类", row));
                    skipped += 1;
                    continue;
                }
            }
        };

        let members: Vec<String> = if member_str.is_empty() {
            vec![]
        } else {
            member_str
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };

        if location.chars().count() > 255 || members.iter().any(|m| m.chars().count() > 100) {
            errors.push(format!("行 {row}: 地点或成员名称过长"));
            skipped += 1;
            continue;
        }
        batch.push((
            Uuid::new_v4(),
            CreateTransactionRequest {
                category_id,
                subcategory_id,
                r#type: txn_type.to_owned(),
                amount,
                currency,
                date,
                time,
                location: (!location.is_empty()).then_some(location),
                note: (!note.is_empty()).then_some(note),
                members: Some(members),
            },
        ));
        if batch.len() == 500 {
            insert_batch(&mut tx, user_id, family_id, &batch).await?;
            batch.clear();
        }
        imported += 1;
    }
    insert_batch(&mut tx, user_id, family_id, &batch).await?;
    tx.commit().await?;

    tracing::info!(
        total = total,
        imported = imported,
        skipped = skipped,
        "svc::import_csv: import completed"
    );

    Ok(ImportResult {
        total,
        imported,
        skipped,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_conserves_cents_and_ignores_duplicates() {
        let names = ["C", " A ", "", "B", "A"].map(String::from);
        for cents in [1, 2, 3, 1000, 999_999_999_999_999] {
            let amount = Decimal::new(cents, 2);
            let shares = split_amount(amount, &names);
            assert_eq!(shares.len(), 3);
            assert_eq!(shares.iter().map(|s| s.1).sum::<Decimal>(), amount);
            assert!(shares[0].1 - shares[2].1 <= Decimal::new(1, 2));
        }
        assert_eq!(
            split_amount(Decimal::TEN, &names)[0],
            ("A", Decimal::new(334, 2))
        );
    }

    #[test]
    fn pagination_widens_before_multiplication() {
        assert_eq!(pagination(Some(0), Some(0)), (1, 1, 0));
        assert_eq!(pagination(Some(u32::MAX), Some(101)).2, 429_496_729_400);
    }

    #[test]
    fn invalid_amounts_are_rejected_before_storage() {
        for value in ["0", "-1", "0.001", "10000000000000"] {
            assert!(validate_amount(value.parse().unwrap()).is_err());
        }
        assert!(validate_amount("1.000".parse().unwrap()).is_ok());
    }
}
