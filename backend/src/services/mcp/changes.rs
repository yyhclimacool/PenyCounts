//! Single-record mutations. Never hold a database lock while awaiting user confirmation.
use rmcp::model::CallToolResult;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{ai_tools, begin_write, tool_error, Access, CategoryTree, Scope, ToolContext};
use crate::{
    errors::AppError,
    models::{CreateSocialGiftRequest, SocialGift, Transaction},
    services::{social_gift, transaction},
};

pub(super) async fn apply(
    ctx: &ToolContext,
    access: &Access,
    action: &str,
    args: &Value,
) -> Result<CallToolResult, AppError> {
    let social = matches!(action, "update_social_gift" | "delete_social_gift");
    let key = if social {
        "record_id"
    } else {
        "transaction_id"
    };
    let id: Uuid = serde_json::from_value(args[key].clone())
        .map_err(|_| AppError::Validation("请提供完整的记录 ID".into()))?;
    let tree = CategoryTree::load(&ctx.pool, ctx.family_id).await?;
    let mut tx = begin_write(ctx, access, Scope::Manage).await?;

    // The unified 人情 query reports ledger IDs for booked gifts, including
    // CSV entries without a gift. Also accept a gift's own ID, but never an
    // unrelated transaction. Keep the same ledger-first lock order as REST.
    let ledger = sqlx::query_as::<_, Transaction>(
        "SELECT t.* FROM transactions t
         JOIN categories c ON c.id=t.category_id
         LEFT JOIN social_gifts g ON g.transaction_id=t.id AND g.family_id=t.family_id
         WHERE t.family_id=$1 AND (t.id=$2 OR ($3 AND g.id=$2))
           AND (NOT $3 OR c.name LIKE '%人情%' OR g.id IS NOT NULL)
         FOR UPDATE OF t",
    )
    .bind(ctx.family_id)
    .bind(id)
    .bind(social)
    .fetch_optional(&mut *tx)
    .await?;
    let txn_id = ledger.as_ref().map(|t| t.id);
    let gift = sqlx::query_as::<_, SocialGift>(
        "SELECT * FROM social_gifts WHERE family_id=$1 AND
         (transaction_id=$2 OR ($3 AND $2 IS NULL AND transaction_id IS NULL AND id=$4))
         FOR UPDATE",
    )
    .bind(ctx.family_id)
    .bind(txn_id)
    .bind(social)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let revision = ledger
        .as_ref()
        .map(|t| t.revision)
        .or_else(|| gift.as_ref().map(|g| g.revision))
        .ok_or_else(|| AppError::NotFound("记录不存在或已删除，请重新查询当前家庭".into()))?;
    let members: Vec<String> = sqlx::query_scalar(
        "SELECT member_name FROM transaction_members WHERE transaction_id=$1 ORDER BY member_name",
    )
    .bind(txn_id)
    .fetch_all(&mut *tx)
    .await?;
    let linked = txn_id.is_some() && gift.is_some();
    let mut result = json!({
        "family_name": access.family_name, "transaction_id": txn_id, "linked": linked,
        "record_id": if social { Some(id) } else { gift.as_ref().map(|g| g.id) },
    });

    if matches!(action, "delete_transaction" | "delete_social_gift") {
        let mut preview = result.clone();
        preview["revision"] = json!(revision);
        if let Some(t) = &ledger {
            preview["type"] = json!(t.r#type);
            preview["category"] = json!(tree.path(t.category_id, t.subcategory_id));
            preview["amount"] = json!(format!("{:.2}", t.amount));
            preview["currency"] = json!(t.currency);
            preview["date"] = json!(t.date);
            preview["time"] = json!(t.time);
            preview["members"] = json!(members);
            preview["note"] = json!(t.note);
            preview["location"] = json!(t.location);
        }
        if let Some(g) = &gift {
            preview["gift"] = json!({
                "id":g.id, "type":g.r#type, "person_name":g.person_name,
                "amount":format!("{:.2}", g.amount), "currency":g.currency,
                "date":g.date, "occasion":g.occasion, "relation":g.relation, "note":g.note,
            });
        }
        let snapshot = json!([access.id, action, id, preview]);
        let code = format!("{:x}", Sha256::digest(snapshot.to_string()));
        match args["confirm_delete"].as_str() {
            None => {
                let message = if linked {
                    "未删除。账单与人情记录将一起删除，请展示预览并获得用户明确确认。"
                } else {
                    "未删除。请展示预览并获得用户明确确认。"
                };
                return Ok(CallToolResult::structured(json!({
                    "status":"confirmation_required", "deleted":false, "message":message,
                    "preview":preview, "confirm_delete":code,
                })));
            }
            Some(value) if value != code => {
                return Err(AppError::Conflict(
                    "确认码不匹配或记录已变化，未删除。请重新预览并确认".into(),
                ));
            }
            Some(_) => {}
        }
        // Deleting the ledger cascades to its shares and linked gift.
        if let Some(txn_id) = txn_id {
            transaction::delete_transaction(&mut *tx, ctx.family_id, txn_id).await?;
        } else {
            sqlx::query(
                "DELETE FROM social_gifts WHERE family_id=$1 AND id=$2 AND transaction_id IS NULL",
            )
            .bind(ctx.family_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        result["status"] = json!("deleted");
        result["deleted"] = json!(true);
    } else {
        if args["revision"].as_i64() != Some(revision) {
            return Err(AppError::Conflict(
                "记录已变化，未修改。请重新查询并核对后再提交".into(),
            ));
        }
        match (action, &ledger, &gift) {
            ("update_transaction", Some(t), _) => {
                let req =
                    ai_tools::transaction_patch(&tree, t, &members, args).map_err(tool_error)?;
                let updated =
                    transaction::update_linked(&mut tx, ctx.user_id, ctx.family_id, t.id, &req)
                        .await?;
                result["category"] = json!(tree.path(updated.category_id, updated.subcategory_id));
                result["transaction"] = json!(req);
            }
            ("update_social_gift", _, Some(g)) => {
                let req = ai_tools::gift_patch(g, args).map_err(tool_error)?;
                let time = ai_tools::arg_time(args, "time");
                if txn_id.is_none() && (time.is_some() || req.kind.is_some()) {
                    return Err(AppError::Validation(
                        "未记账的人情记录没有账单时间或子分类，请省略 time 和 kind".into(),
                    ));
                }
                social_gift::update_locked(&mut tx, g, &req, time).await?;
                result["gift"] = json!(req);
            }
            ("update_social_gift", Some(t), None) => {
                let attached = edit_imported_gift(&mut tx, ctx, &tree, t, &members, args).await?;
                result["linked"] = json!(attached);
            }
            _ => return Err(AppError::Validation("记录类型与工具不匹配".into())),
        }
        result["status"] = json!("updated");
        result["revision"] = json!(revision + 1);
    }
    tx.commit().await?;
    Ok(CallToolResult::structured(result))
}

/// A CSV 人情 entry can exist without a structured gift. Attach one only
/// when the edit explicitly supplies gift-only metadata, never a second bill.
async fn edit_imported_gift(
    conn: &mut PgConnection,
    ctx: &ToolContext,
    tree: &CategoryTree,
    t: &Transaction,
    members: &[String],
    args: &Value,
) -> Result<bool, AppError> {
    let old_type = if t.r#type == "income" {
        "receive"
    } else {
        "give"
    };
    let direction = args["type"].as_str().unwrap_or(old_type);
    let kind = args["kind"].as_str();
    let mut fields = args.clone();
    // The gift's direction is not a transaction type.
    if let Some(object) = fields.as_object_mut() {
        object.remove("type");
    }
    let mut req = ai_tools::transaction_patch(tree, t, members, &fields).map_err(tool_error)?;
    if direction != old_type || kind.is_some() {
        let target = social_gift::ledger_target(
            &mut *conn,
            ctx.family_id,
            direction,
            social_gift::ledger_subcategory(direction, kind),
        )
        .await?
        .ok_or_else(|| AppError::Validation("找不到对应的人情分类".into()))?;
        req.r#type = social_gift::ledger_type(direction).into();
        req.category_id = target.category_id;
        req.subcategory_id = target.subcategory_id;
    }
    if let Some(person) = args["person_name"].as_str() {
        req.members = Some(vec![person.trim().into()]);
    }
    let attach =
        args.get("occasion").is_some() || args["relation"].as_str().is_some_and(|r| !r.is_empty());
    if attach {
        let [person] = req.members.as_deref().unwrap_or_default() else {
            return Err(AppError::Validation(
                "登记人情事由或关系时，请明确指定一位往来对象".into(),
            ));
        };
        let gift = CreateSocialGiftRequest {
            r#type: direction.into(),
            person_name: person.clone(),
            relation: args["relation"]
                .as_str()
                .filter(|r| !r.is_empty())
                .map(String::from),
            occasion: args["occasion"].as_str().unwrap_or("其他").into(),
            amount: req.amount,
            currency: req.currency.clone(),
            date: req.date,
            note: req.note.clone(),
            kind: kind.map(String::from),
        };
        social_gift::validate(&gift)?;
        social_gift::insert_gift(&mut *conn, ctx.user_id, ctx.family_id, &gift, Some(t.id)).await?;
        req.note = social_gift::ledger_note(&gift.occasion, gift.note.as_deref(), kind);
    }
    transaction::update_transaction_in(conn, ctx.user_id, ctx.family_id, t.id, &req).await?;
    Ok(attach)
}
