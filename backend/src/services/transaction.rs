use chrono::Utc;
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::errors::AppError;
use crate::models::{
    CreateTransactionRequest, PaginatedResponse, Transaction, TransactionFilter,
    TransactionMember,
};

/// The UI checks duplicates and writes while holding the same family lock as
/// the AI and MCP paths. A retry only acknowledges the exact preview it saw.
pub async fn create_checked(
    pool: &PgPool,
    user: Uuid,
    family: Uuid,
    req: &CreateTransactionRequest,
    accepted: Option<(Uuid, i64)>,
) -> Result<Result<Transaction, super::booking::Candidate>, AppError> {
    let mut tx = pool.begin().await?;
    super::booking::lock_family(&mut tx, family).await?;
    if let Some(candidate) = super::booking::duplicate(&mut tx, family, req).await? {
        if Some((candidate.id, candidate.revision)) != accepted {
            return Ok(Err(candidate));
        }
    }
    let row = insert_transaction(&mut tx, user, family, req).await?;
    tx.commit().await?;
    Ok(Ok(row))
}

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

pub(crate) async fn validate_transaction(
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
    if let Some(raw) = &f.ids {
        let ids: Result<Vec<_>,_> = raw.split(',').take(100).map(Uuid::parse_str).collect();
        q.push(" AND t.id = ANY(").push_bind(ids.unwrap_or_default()).push(")");
    }
    if let Some(name) = &f.category_name {
        q.push(" AND EXISTS (SELECT FROM categories c WHERE c.id = t.category_id AND c.name = ")
            .push_bind(name).push(")");
    }
    if let Some(person) = &f.social_member {
        q.push(" AND EXISTS (SELECT FROM transaction_members m WHERE m.transaction_id = t.id AND m.member_name ILIKE ")
            .push_bind(format!("%{person}%")).push(")");
    }
    if f.social_only == Some(true) {
        q.push(" AND EXISTS (SELECT FROM categories c WHERE c.id = t.category_id AND c.name LIKE '%人情%')");
    }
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
    // A short non-empty page (or empty first page) already tells us the
    // exact count. Avoid a second full text/member scan for sparse searches.
    let order = if filter.sort_by.as_deref() == Some("amount_desc") {
        " ORDER BY t.amount DESC, t.date DESC, t.id LIMIT "
    } else {
        " ORDER BY t.date DESC, t.time DESC, t.id LIMIT "
    };
    let mut data = filtered("SELECT t.* FROM transactions t", family_id, &filter)
        .push(order)
        .push_bind(i64::from(per_page) + 1)
        .push(" OFFSET ")
        .push_bind(offset)
        .build_query_as()
        .fetch_all(pool)
        .await?;
    let total = if data.len() <= per_page as usize && (offset == 0 || !data.is_empty()) {
        offset + data.len() as i64
    } else {
        data.truncate(per_page as usize);
        filtered("SELECT COUNT(*) FROM transactions t", family_id, &filter)
            .build_query_scalar()
            .fetch_one(pool)
            .await?
    };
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
    let transaction = update_linked(&mut tx, user_id, family_id, txn_id, &req).await?;
    tx.commit().await?;
    Ok(transaction)
}

pub(crate) async fn update_linked(
    tx: &mut PgConnection, user_id: Uuid, family_id: Uuid, txn_id: Uuid, req: &CreateTransactionRequest,
) -> Result<Transaction, AppError> {
    let transaction = update_transaction_in(tx, user_id, family_id, txn_id, req).await?;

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
         SET revision = revision + 1, category_id = $1, subcategory_id = $2, type = $3, amount = $4, currency = $5,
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

mod ledger_csv;
pub use ledger_csv::{export_stream, import_csv};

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

pub async fn delete_transaction<'e>(
    exec: impl sqlx::PgExecutor<'e>,
    family_id: Uuid,
    txn_id: Uuid,
) -> Result<(), AppError> {
    let result =
        sqlx::query("DELETE FROM transactions WHERE id = $1 AND family_id = $2")
            .bind(txn_id)
            .bind(family_id)
            .execute(exec)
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
