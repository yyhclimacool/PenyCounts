//! A batch belongs to the originating chat message. All state changes and ledger
//! writes share one transaction, including linked gifts and individual reversals.
use chrono::{NaiveDate, NaiveTime};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, PgConnection, PgPool};
use uuid::Uuid;

use super::{social_gift, transaction};
use crate::errors::AppError;
use crate::middleware::AuthUser;
use crate::models::{CreateSocialGiftRequest, CreateTransactionRequest, Transaction};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Candidate {
    pub id: Uuid,
    pub date: NaiveDate,
    pub time: NaiveTime,
    pub amount: Decimal,
    pub currency: String,
    pub note: Option<String>,
    pub author: String,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct CategoryChoice {
    pub category_id: Uuid,
    pub subcategory_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub entry: CreateTransactionRequest,
    pub gift: Option<CreateSocialGiftRequest>,
    pub merchant: Option<String>,
    pub rule_applied: bool,
    pub suggested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_choice: Option<CategoryChoice>,
    pub duplicate: Option<Candidate>,
    pub similar_line: Option<usize>,
    pub transaction_id: Option<Uuid>,
    pub revision: Option<i64>,
    pub undone: bool,
}

impl Item {
    pub fn new(entry: CreateTransactionRequest) -> Self {
        Self {
            entry,
            gift: None,
            merchant: None,
            rule_applied: false,
            suggested: false,
            previous_choice: None,
            duplicate: None,
            similar_line: None,
            transaction_id: None,
            revision: None,
            undone: false,
        }
    }

    fn posted(&mut self, transaction: Transaction) {
        self.transaction_id = Some(transaction.id);
        self.revision = Some(transaction.revision);
        self.duplicate = None;
        self.similar_line = None;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Recorded,
    Cancelled,
    Undone,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Booking {
    pub id: Uuid,
    pub version: i32,
    pub state: State,
    pub items: Vec<Item>,
}

#[derive(Deserialize)]
pub struct Change {
    pub version: i32,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Confirm {
        #[serde(default)]
        allow_duplicates: Vec<usize>,
    },
    Cancel,
    Remove {
        index: usize,
    },
    Edit {
        index: usize,
        entry: CreateTransactionRequest,
    },
    Undo {
        index: Option<usize>,
    },
}

fn stale() -> AppError {
    AppError::Conflict("这笔账单已变更，请刷新后核对，未执行本次操作".into())
}

// Serialize check-and-insert across family members, even when no matching
// transaction exists yet. Never hold a lock while waiting for a model.
pub(super) async fn lock_family(conn: &mut PgConnection, family: Uuid) -> Result<(), AppError> {
    sqlx::query("SELECT id FROM families WHERE id=$1 FOR NO KEY UPDATE")
        .bind(family)
        .fetch_one(conn)
        .await?;
    Ok(())
}

/// An AI response can arrive after the account left or switched this family.
/// Re-check inside the write transaction as well as at the HTTP boundary.
async fn lock_chat_family(conn: &mut PgConnection, auth: &AuthUser) -> Result<(), AppError> {
    let current = sqlx::query_scalar::<_, Uuid>(
        "SELECT u.default_family_id FROM users u
         JOIN family_members m ON m.user_id=u.id AND m.family_id=u.default_family_id
         WHERE u.id=$1 FOR SHARE OF u,m",
    )
    .bind(auth.user_id)
    .fetch_optional(&mut *conn)
    .await?;
    if current != Some(auth.family_id) {
        return Err(AppError::FamilyChanged);
    }
    lock_family(conn, auth.family_id).await
}

pub async fn duplicate(
    conn: &mut PgConnection,
    family: Uuid,
    row: &CreateTransactionRequest,
) -> Result<Option<Candidate>, AppError> {
    Ok(sqlx::query_as(
        "SELECT t.id,t.date,t.time,t.amount,t.currency,t.note,t.revision,u.nickname AS author
         FROM transactions t JOIN users u ON u.id=t.user_id
         WHERE t.family_id=$1 AND t.date=$2 AND t.amount=$3 AND t.currency=$4 AND t.type=$5
           AND ((NULLIF(trim($6::text),'') IS NOT NULL AND
                     lower(trim(split_part(t.note, ' · ', 1)))=lower(trim(split_part($6,' · ',1))))
                OR (t.category_id=$7 AND (t.note IS NULL OR $6 IS NULL
                    OR abs(extract(epoch FROM t.time - $8::time)) <= 600)))
         ORDER BY abs(extract(epoch FROM t.time - $8::time)), t.id LIMIT 1",
    )
    .bind(family)
    .bind(row.date)
    .bind(row.amount)
    .bind(&row.currency)
    .bind(&row.r#type)
    .bind(&row.note)
    .bind(row.category_id)
    .bind(row.time)
    .fetch_optional(conn)
    .await?)
}

pub(super) async fn check(
    conn: &mut PgConnection,
    family: Uuid,
    items: &mut [Item],
) -> Result<(), AppError> {
    for index in 0..items.len() {
        let (previous, rest) = items.split_at_mut(index);
        let item = &mut rest[0];
        let row = &item.entry;
        transaction::validate_transaction(conn, family, row).await?;
        if row
            .members
            .iter()
            .flatten()
            .any(|n| n.trim().is_empty() || n.chars().count() > 100)
            || row
                .location
                .as_ref()
                .is_some_and(|s| s.chars().count() > 255)
        {
            return Err(AppError::Validation("请检查成员姓名和地点长度".into()));
        }
        item.duplicate = duplicate(conn, family, row).await?;
        item.similar_line = previous.iter().position(|p| {
            let a = &p.entry;
            a.date == row.date
                && a.amount == row.amount
                && a.currency == row.currency
                && a.r#type == row.r#type
                && a.category_id == row.category_id
                && a.note == row.note
        });
    }
    Ok(())
}

pub(super) async fn post_item(
    conn: &mut PgConnection,
    auth: &AuthUser,
    item: &mut Item,
) -> Result<(), AppError> {
    let txn =
        transaction::insert_transaction(conn, auth.user_id, auth.family_id, &item.entry).await?;
    if let Some(gift) = &item.gift {
        social_gift::validate(gift)?;
        social_gift::insert_gift(conn, auth.user_id, auth.family_id, gift, Some(txn.id)).await?;
    }
    item.posted(txn);
    Ok(())
}

async fn post(
    conn: &mut PgConnection,
    auth: &AuthUser,
    batch: &mut Booking,
) -> Result<(), AppError> {
    for item in &mut batch.items {
        post_item(conn, auth, item).await?;
    }
    batch.state = State::Recorded;
    Ok(())
}

async fn save(conn: &mut PgConnection, auth: &AuthUser, batch: &Booking) -> Result<(), AppError> {
    let updated=sqlx::query("UPDATE chat_messages SET booking=$1 WHERE id=$2 AND family_id=$3 AND user_id=$4 AND role='user'")
        .bind(Json(batch)).bind(batch.id).bind(auth.family_id).bind(auth.user_id).execute(conn).await?;
    if updated.rows_affected() != 1 {
        return Err(stale());
    }
    Ok(())
}

pub async fn start(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    items: Vec<Item>,
) -> Result<Booking, AppError> {
    if items.is_empty() || items.len() > 50 {
        return Err(AppError::Validation("每次请提交 1 至 50 笔账单".into()));
    }
    let mut conn = pool.begin().await?;
    lock_chat_family(&mut conn, auth).await?;
    let message = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM chat_messages WHERE id=$1 AND family_id=$2 AND user_id=$3
         AND role='user' AND booking IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(auth.family_id)
    .bind(auth.user_id)
    .fetch_optional(&mut *conn)
    .await?;
    if message.is_none() {
        return Err(stale());
    }
    let mut batch = Booking {
        id,
        version: 1,
        state: State::Pending,
        items,
    };
    check(&mut conn, auth.family_id, &mut batch.items).await?;
    if batch.items.len() == 1 && batch.items[0].duplicate.is_none() {
        post(&mut conn, auth, &mut batch).await?;
    }
    save(&mut conn, auth, &batch).await?;
    conn.commit().await?;
    Ok(batch)
}

// A card can never address a transaction ID supplied by the browser.
async fn lock_original(
    conn: &mut PgConnection,
    auth: &AuthUser,
    item: &Item,
) -> Result<Uuid, AppError> {
    let id = item.transaction_id.ok_or_else(stale)?;
    if item.undone {
        return Err(stale());
    }
    sqlx::query_scalar("SELECT id FROM transactions WHERE id=$1 AND family_id=$2 AND user_id=$3 AND revision=$4 FOR UPDATE")
        .bind(id).bind(auth.family_id).bind(auth.user_id).bind(item.revision)
        .fetch_optional(conn).await?.ok_or_else(stale)
}

pub async fn change(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
    req: Change,
) -> Result<Booking, AppError> {
    let mut conn = pool.begin().await?;
    lock_chat_family(&mut conn, auth).await?;
    let Json(mut batch) = sqlx::query_scalar::<_, Json<Booking>>(
        "SELECT booking FROM chat_messages WHERE id=$1 AND family_id=$2 AND user_id=$3
         AND booking IS NOT NULL FOR UPDATE",
    )
    .bind(id)
    .bind(auth.family_id)
    .bind(auth.user_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| AppError::NotFound("未找到自己的记账记录".into()))?;
    if batch.version != req.version {
        return Err(stale());
    }
    let pending = batch.state == State::Pending;
    let recorded = batch.state == State::Recorded;
    match req.action {
        Action::Confirm { allow_duplicates } if pending => {
            let old: Vec<_> = batch
                .items
                .iter()
                .map(|i| i.duplicate.as_ref().map(|d| (d.id, d.revision)))
                .collect();
            check(&mut conn, auth.family_id, &mut batch.items).await?;
            let mut needs_review = false;
            for (index, item) in batch.items.iter().enumerate() {
                let candidate = item.duplicate.as_ref().map(|d| (d.id, d.revision));
                if candidate.is_some() && candidate != old[index] {
                    needs_review = true;
                }
                if (candidate.is_some() || item.similar_line.is_some())
                    && !allow_duplicates.contains(&index)
                {
                    needs_review = true;
                }
            }
            // A second device may have booked a matching row since preview.
            // Return a refreshed pending card for explicit confirmation.
            if !needs_review {
                post(&mut conn, auth, &mut batch).await?;
            }
        }
        Action::Cancel if pending => batch.state = State::Cancelled,
        Action::Remove { index } if pending && index < batch.items.len() => {
            batch.items.remove(index);
            if batch.items.is_empty() {
                batch.state = State::Cancelled;
            } else {
                check(&mut conn, auth.family_id, &mut batch.items).await?;
            }
        }
        Action::Edit { index, entry } if pending || recorded => {
            let item = batch.items.get_mut(index).ok_or_else(stale)?;
            if let Some(gift) = &mut item.gift {
                let Some([person]) = entry.members.as_deref() else {
                    return Err(AppError::Validation("人情账单须保留一位往来对象".into()));
                };
                if entry.category_id != item.entry.category_id
                    || entry.subcategory_id != item.entry.subcategory_id
                    || entry.r#type != item.entry.r#type
                    || person.trim().is_empty()
                {
                    return Err(AppError::Validation(
                        "人情账单须保留原分类和一位往来对象".into(),
                    ));
                }
                gift.person_name = person.trim().to_owned();
                if entry.note != item.entry.note {
                    gift.note.clone_from(&entry.note);
                }
                gift.date = entry.date;
                gift.amount = entry.amount;
                gift.currency = entry.currency.clone();
            }
            if item.entry.category_id != entry.category_id
                || item.entry.subcategory_id != entry.subcategory_id
            {
                item.previous_choice = None;
                item.rule_applied = false;
                item.suggested = true;
            }
            item.entry = entry;
            if pending {
                check(&mut conn, auth.family_id, &mut batch.items).await?;
            } else {
                let txn_id = lock_original(&mut conn, auth, item).await?;
                let result = transaction::update_linked(
                    &mut conn,
                    auth.user_id,
                    auth.family_id,
                    txn_id,
                    &item.entry,
                )
                .await?;
                if let Some(gift) = &item.gift {
                    sqlx::query(
                        "UPDATE social_gifts SET note=$1 WHERE family_id=$2 AND transaction_id=$3",
                    )
                    .bind(&gift.note)
                    .bind(auth.family_id)
                    .bind(txn_id)
                    .execute(&mut *conn)
                    .await?;
                }
                item.posted(result);
            }
        }
        Action::Undo { index } if recorded => {
            if index.is_some_and(|i| i >= batch.items.len() || batch.items[i].undone) {
                return Err(stale());
            }
            for (i, item) in batch.items.iter_mut().enumerate() {
                if item.undone || index.is_some_and(|j| j != i) {
                    continue;
                }
                let txn_id = lock_original(&mut conn, auth, item).await?;
                // Both member allocations and linked gifts cascade with this entry.
                transaction::delete_transaction(&mut *conn, auth.family_id, txn_id).await?;
                item.undone = true;
            }
            if batch.items.iter().all(|i| i.undone) {
                batch.state = State::Undone;
            }
        }
        _ => return Err(stale()),
    }
    batch.version += 1;
    save(&mut conn, auth, &batch).await?;
    conn.commit().await?;
    Ok(batch)
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Rule {
    pub id: Uuid,
    pub merchant: String,
    pub r#type: String,
    pub category_id: Uuid,
    pub subcategory_id: Option<Uuid>,
}
#[derive(Deserialize)]
pub struct RuleRequest {
    merchant: String,
    category_id: Uuid,
    subcategory_id: Option<Uuid>,
}

pub async fn rules(pool: &PgPool, family: Uuid) -> Result<Vec<Rule>, AppError> {
    Ok(
        sqlx::query_as("SELECT * FROM ai_merchant_rules WHERE family_id=$1 ORDER BY merchant,type")
            .bind(family)
            .fetch_all(pool)
            .await?,
    )
}

pub async fn remember(pool: &PgPool, family: Uuid, rule: RuleRequest) -> Result<Rule, AppError> {
    let name = rule.merchant.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::Validation("商家名称须为 1 至 100 个字符".into()));
    }
    sqlx::query_as(
        "INSERT INTO ai_merchant_rules (family_id,merchant,type,category_id,subcategory_id)
        SELECT $1,$2,c.type,c.id,$4 FROM categories c
        WHERE c.id=$3 AND (c.user_id IS NULL OR c.family_id=$1)
          AND ($4::uuid IS NULL OR EXISTS(SELECT FROM subcategories s WHERE s.category_id=c.id
            AND s.id=$4 AND (s.user_id IS NULL OR s.family_id=$1)))
        ON CONFLICT (family_id,type,lower(merchant)) DO UPDATE
        SET category_id=EXCLUDED.category_id,subcategory_id=EXCLUDED.subcategory_id RETURNING *",
    )
    .bind(family)
    .bind(name)
    .bind(rule.category_id)
    .bind(rule.subcategory_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Validation("请选择当前家庭的分类".into()))
}

pub async fn forget(pool: &PgPool, family: Uuid, id: Uuid) -> Result<(), AppError> {
    sqlx::query("DELETE FROM ai_merchant_rules WHERE family_id=$1 AND id=$2")
        .bind(family)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub(super) async fn match_rule(
    pool: &PgPool,
    family: Uuid,
    kind: &str,
    name: &str,
) -> Result<Option<Rule>, AppError> {
    Ok(sqlx::query_as::<_, Rule>(
        "SELECT * FROM ai_merchant_rules WHERE family_id=$1 AND type=$2 AND lower(merchant)=lower($3)")
        .bind(family).bind(kind).bind(name.trim()).fetch_optional(pool).await?)
}

// Repeated choices are a suggestion only. Never turn model guesses into a rule.
pub async fn classify(
    pool: &PgPool,
    family: Uuid,
    item: &mut Item,
    explicit: bool,
) -> Result<(), AppError> {
    let Some(name) = item.merchant.as_deref() else {
        return Ok(());
    };
    if explicit {
        return Ok(());
    }
    let row = &mut item.entry;
    if let Some(rule) = match_rule(pool, family, &row.r#type, name).await? {
        row.category_id = rule.category_id;
        row.subcategory_id = rule.subcategory_id;
        item.rule_applied = true;
    } else {
        // Compare the last two matching entries, not arbitrary matching rows
        // years apart separated by contradictory user corrections.
        let recent = sqlx::query_as::<_, CategoryChoice>(
            "SELECT category_id,subcategory_id FROM transactions
             WHERE family_id=$1 AND type=$2 AND lower(trim(split_part(note,' · ',1)))=lower($3)
             ORDER BY date DESC, time DESC, created_at DESC, id LIMIT 2",
        )
        .bind(family)
        .bind(&row.r#type)
        .bind(name)
        .fetch_all(pool)
        .await?;
        if let [a, b] = recent.as_slice() {
            if a == b {
                item.suggested = true;
                item.previous_choice = Some(a.clone());
            }
        }
    }
    Ok(())
}
