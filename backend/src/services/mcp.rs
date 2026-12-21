//! External bookkeeping tools. Listing and dispatch share the same scope checks.
mod changes;

use std::sync::LazyLock;

use chrono::Local;
use rmcp::model::{CallToolResult, ContentBlock, Tool, ToolAnnotations};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::{
    ai_tools::{self, CategoryTree, ToolContext},
    booking, category,
    mcp_tokens::{Access, Scope},
    member,
};
use crate::{errors::AppError, middleware::AuthUser};

pub struct LedgerTool {
    action: &'static str,
    scope: Scope,
    pub definition: Tool,
    validator: jsonschema::Validator,
}

// Reuse the agent's parameter descriptions and enumerations, but validate the
// stricter public contract before passing arguments to the lenient chat parser.
static CATALOG: LazyLock<Result<Vec<LedgerTool>, String>> = LazyLock::new(|| {
    let definitions = ai_tools::definitions();
    let specs = [
        ("get_context", "查看绑定家庭、当前日期时间、可用收支分类与子分类、常用人员。记账前先核对。"),
        ("query_transactions", "按日期范围查账，返回分页明细及整个范围按币种的收支合计。按金额降序可查最大几笔。"),
        ("get_statistics", "按币种统计月度收支趋势、分类占比、子分类或人员分摊。"),
        ("query_social_gifts", "查人情账单和人情簿，按币种汇总送出和收到；记录较多时按日期或姓名缩小范围。"),
        ("create_transaction", "新增单笔收支，分类取自 penycounts_get_context，默认当天、CNY。红包、礼金或礼物请改用 penycounts_create_social_gift。"),
        ("create_social_gift", "记录单笔人情往来，同时记入账本并关联对方。不要再为同一笔调用普通记账。"),
        ("update_transaction", "按账单 ID 和 revision 修改单笔收支。仅传要改的字段，其他字段保留。关联人情的金额、日期、币种、方向、对方同步更新。"),
        ("delete_transaction", "删除单笔账单及其关联人情记录。先只传 transaction_id 预览，向用户展示影响并获得明确确认后回传 confirm_delete。"),
        ("update_social_gift", "按人情查询返回的 record_id 和 revision 修改单笔人情，保留未提供的字段并同步关联账单。"),
        ("delete_social_gift", "删除单笔人情及其关联账单。先只传 record_id 预览，向用户展示影响并获得明确确认后回传 confirm_delete。"),
    ];
    specs
        .into_iter()
        .map(|(action, description)| build_tool(action, description, &definitions))
        .collect()
});

fn build_tool(
    action: &'static str,
    description: &'static str,
    definitions: &Value,
) -> Result<LedgerTool, String> {
    let mut schema = if action == "get_context" {
        json!({"type":"object","properties":{}})
    } else {
        let source = definitions
            .as_array()
            .and_then(|tools| tools.iter().find(|t| t["function"]["name"] == action))
            .ok_or_else(|| format!("缺少工具定义 {action}"))?;
        source["function"]["parameters"].clone()
    };
    schema["additionalProperties"] = json!(false);
    let scope = match action {
        "get_context" | "query_transactions" | "get_statistics" | "query_social_gifts" => {
            Scope::Read
        }
        "create_transaction" | "create_social_gift" => Scope::Create,
        "update_transaction" | "update_social_gift" => {
            schema["required"] = if action == "update_transaction" {
                json!(["transaction_id", "revision"])
            } else {
                json!(["record_id", "revision"])
            };
            // ID, revision and at least one actual change.
            schema["minProperties"] = json!(3);
            let p = &mut schema["properties"];
            p["revision"] = json!({"type":"integer","minimum":1,"description":"最近一次查询、创建或修改返回的版本号；版本冲突时先重新查询并向用户核对"});
            p["currency"] =
                json!({"type":"string","description":"新币种代码，如 CNY，不做汇率换算"});
            p["note"]["description"] = json!("新备注，空字符串清空");
            if action == "update_transaction" {
                p["location"] =
                    json!({"type":"string","maxLength":255,"description":"新地点，空字符串清空"});
                p["subcategory_name"]["description"] = json!("新二级分类，空字符串清空");
                p["members"]["description"] = json!("替换分摊人员，空数组清空");
            } else {
                p["time"] = json!({"type":"string","description":"已记账的人情可改时间 HH:MM"});
                p["relation"]["enum"]
                    .as_array_mut()
                    .ok_or("缺少关系枚举")?
                    .push(json!(""));
                p["relation"]["description"] = json!("新关系，空字符串清空");
            }
            Scope::Manage
        }
        "delete_transaction" | "delete_social_gift" => {
            schema["properties"]["confirm_delete"] = json!({
                "type":"string","pattern":"^[0-9a-f]{64}$",
                "description":"首次省略。仅当用户明确同意删除本次预览中的记录时，回传对应的确认码。"
            });
            Scope::Manage
        }
        _ => return Err(format!("工具权限未定义：{action}")),
    };
    let props = schema["properties"]
        .as_object_mut()
        .ok_or("工具参数定义无效")?;
    for (key, prop) in props.iter_mut() {
        match key.as_str() {
            "transaction_id" | "record_id" => prop["format"] = json!("uuid"),
            "date" | "start_date" | "end_date" => prop["format"] = json!("date"),
            "time" => prop["pattern"] = json!("^([01][0-9]|2[0-3]):[0-5][0-9]$"),
            "year" | "month" | "limit" => {
                prop["minimum"] = json!(1);
                prop["maximum"] = json!(match key.as_str() {
                    "year" => 9999,
                    "month" => 12,
                    _ => 200,
                });
            }
            "currency" => prop["pattern"] = json!("^[A-Za-z]{3}$"),
            "amount" => prop["exclusiveMinimum"] = json!(0),
            "members" => {
                prop["maxItems"] = json!(100);
                prop["items"] = json!({"type":"string","pattern":"\\S","maxLength":100});
            }
            "subcategory_name" if action == "update_transaction" => {
                prop["maxLength"] = json!(100);
                prop["pattern"] = json!("^$|\\S");
            }
            "merchant" | "person_name" | "member_name" | "category_name" | "subcategory_name" => {
                prop["maxLength"] = json!(100);
                prop["pattern"] = json!("\\S");
            }
            _ => {}
        }
    }
    if action == "query_transactions" {
        props.insert(
            "offset".into(),
            json!({"type":"integer","minimum":0,"maximum":2147483647,
            "description":"分页起点，默认 0；下页传上次的 next_offset，null 表示已结束"}),
        );
    }
    if scope == Scope::Create {
        props.insert("confirm_duplicate".into(), json!({"type":"string","pattern":"^[0-9a-f]{64}$",
            "description":"首次省略。疑似重复时必须先询问用户；明确确认另记一笔后，原参数不变并回传确认码。"}));
    }
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .map_err(|e| e.to_string())?;
    let Value::Object(input) = schema else {
        return Err("工具定义无效".into());
    };
    let definition = Tool::new(format!("penycounts_{action}"), description, input)
        .with_annotations(
            ToolAnnotations::new()
                .read_only(scope == Scope::Read)
                .destructive(scope == Scope::Manage)
                .idempotent(scope == Scope::Read)
                .open_world(false),
        );
    Ok(LedgerTool {
        action,
        scope,
        definition,
        validator,
    })
}

// Both tools/list and tools/call use this filter. Clients can call by name
// without first asking for the list.
pub fn available(
    scope: Scope,
) -> Result<impl Iterator<Item = &'static LedgerTool>, rmcp::ErrorData> {
    let tools = CATALOG.as_ref().map_err(|e| {
        tracing::error!(error = %e, "invalid MCP tool schema");
        rmcp::ErrorData::internal_error("无法加载记账工具", None)
    })?;
    Ok(tools.iter().filter(move |t| t.scope <= scope))
}

impl LedgerTool {
    pub async fn call(&self, pool: &PgPool, access: &Access, args: Value) -> CallToolResult {
        if let Err(err) = self.validator.validate(&args) {
            return CallToolResult::error(vec![ContentBlock::text(format!("参数无效：{err}"))]);
        }
        let ctx = ToolContext {
            pool: pool.clone(),
            family_id: access.family_id,
            user_id: access.user_id,
            now: Local::now().fixed_offset(),
        };
        match self.run(&ctx, access, args).await {
            Ok(result) => result,
            Err(e) => {
                let message = match e {
                    AppError::Internal(_) => "账本服务暂不可用，请先查账核对再重试".into(),
                    _ => e.to_string(),
                };
                CallToolResult::error(vec![ContentBlock::text(message)])
            }
        }
    }

    async fn run(
        &self,
        ctx: &ToolContext,
        access: &Access,
        mut args: Value,
    ) -> Result<CallToolResult, AppError> {
        match self.action {
            "get_context" => {
                let (categories, members) = tokio::try_join!(
                    category::get_all_categories_with_subs(&ctx.pool, ctx.family_id),
                    member::list_members(&ctx.pool, ctx.family_id),
                )?;
                let categories: Vec<_> = categories.into_iter().map(|c| json!({
                    "type": c.r#type, "name": c.name,
                    "subcategories": c.subcategories.into_iter().map(|s| s.name).collect::<Vec<_>>()
                })).collect();
                Ok(CallToolResult::structured(json!({
                    "family_id": ctx.family_id, "family_name": access.family_name,
                    "can_create": access.can_create, "can_manage": access.can_manage, "now": ctx.now,
                    "categories": categories, "members": members.into_iter().map(|m| m.name).collect::<Vec<_>>(),
                })))
            }
            "query_transactions" => {
                let data = ai_tools::transaction_data(ctx, &args)
                    .await
                    .map_err(tool_error)?;
                Ok(CallToolResult::structured(data))
            }
            "query_social_gifts" => {
                let (output, items) = ai_tools::gift_data(ctx, &args).await.map_err(tool_error)?;
                let mut result = CallToolResult::success(vec![ContentBlock::text(output.text)]);
                result.structured_content = Some(json!({ "items": items }));
                Ok(result)
            }
            "get_statistics" => {
                let output = ai_tools::execute(ctx, self.action, &args.to_string())
                    .await
                    .map_err(tool_error)?;
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    output.text,
                )]))
            }
            "create_transaction" | "create_social_gift" if access.can_create => {
                let tree = CategoryTree::load(&ctx.pool, ctx.family_id).await?;
                let confirmation = args
                    .as_object_mut()
                    .and_then(|m| m.remove("confirm_duplicate"));
                let item = ai_tools::prepare_item(ctx, &tree, self.action, &args, None)
                    .await
                    .map_err(tool_error)?;
                record(
                    ctx,
                    access,
                    &tree,
                    item,
                    args,
                    confirmation.as_ref().and_then(Value::as_str),
                )
                .await
            }
            "update_transaction" | "delete_transaction" | "update_social_gift"
            | "delete_social_gift"
                if access.can_manage =>
            {
                changes::apply(ctx, access, self.action, &args).await
            }
            _ => Err(AppError::Forbidden("令牌未授权此操作".into())),
        }
    }
}

fn tool_error(message: String) -> AppError {
    if message.starts_with("数据库操作失败:") {
        AppError::Internal(message)
    } else {
        AppError::Validation(message)
    }
}

async fn begin_write(
    ctx: &ToolContext,
    access: &Access,
    scope: Scope,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, AppError> {
    let mut tx = ctx.pool.begin().await?;
    booking::lock_family(&mut tx, ctx.family_id).await?;
    // Check again after waiting for other writers, and serialize with revocation.
    let valid = sqlx::query_scalar::<_, bool>(
        "SELECT can_create AND (NOT $4 OR can_manage) FROM mcp_tokens
         WHERE id=$1 AND user_id=$2 AND family_id=$3 AND expires_at > clock_timestamp() FOR SHARE",
    )
    .bind(access.id)
    .bind(ctx.user_id)
    .bind(ctx.family_id)
    .bind(scope == Scope::Manage)
    .fetch_optional(&mut *tx)
    .await?;
    if valid != Some(true) {
        return Err(AppError::Forbidden("令牌已失效或没有操作权限".into()));
    }
    Ok(tx)
}

async fn record(
    ctx: &ToolContext,
    access: &Access,
    tree: &CategoryTree,
    mut item: booking::Item,
    mut args: Value,
    confirmation: Option<&str>,
) -> Result<CallToolResult, AppError> {
    let mut tx = begin_write(ctx, access, Scope::Create).await?;
    booking::check(&mut tx, ctx.family_id, std::slice::from_mut(&mut item)).await?;
    if let Some(candidate) = &item.duplicate {
        // A confirmed insert must invalidate the code even if the closest
        // candidate remains unchanged. Unrelated amounts don't affect it.
        let matches: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM transactions WHERE family_id=$1 AND date=$2
             AND type=$3 AND amount=$4 AND currency=$5 ORDER BY id",
        )
        .bind(ctx.family_id)
        .bind(item.entry.date)
        .bind(&item.entry.r#type)
        .bind(item.entry.amount)
        .bind(&item.entry.currency)
        .fetch_all(&mut *tx)
        .await?;
        args.sort_all_objects();
        let fingerprint = json!([
            access.id,
            args,
            item.entry.date,
            item.entry.category_id,
            item.entry.subcategory_id,
            candidate.id,
            candidate.revision,
            matches
        ]);
        let code = format!("{:x}", Sha256::digest(fingerprint.to_string()));
        if confirmation != Some(&code) {
            return Ok(CallToolResult::structured(json!({
                "status":"possible_duplicate", "recorded":false,
                "message":"未入账。请先向用户核对已有记录，只有明确确认是另一笔时才用原参数和本次确认码重试。",
                "existing":candidate, "confirm_duplicate":code,
            })));
        }
    } else if confirmation.is_some() {
        return Err(AppError::Conflict(
            "原重复记录已变化，未入账，请重新核对".into(),
        ));
    }
    let auth = AuthUser {
        user_id: ctx.user_id,
        family_id: ctx.family_id,
    };
    booking::post_item(&mut tx, &auth, &mut item).await?;
    tx.commit().await?;
    Ok(CallToolResult::structured(json!({
        "status":"recorded", "recorded":true, "family_name":access.family_name,
        "transaction_id":item.transaction_id, "social_gift":item.gift.is_some(), "revision":item.revision,
        "record_id":item.gift.as_ref().and(item.transaction_id),
        "category":tree.path(item.entry.category_id, item.entry.subcategory_id),
        "transaction":item.entry,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_schema_rejects_bad_dates_times_and_untrusted_fields() {
        let tool = available(Scope::Manage)
            .unwrap()
            .find(|t| t.action == "create_transaction")
            .unwrap();
        let valid = json!({"type":"expense","amount":10.25,"category_name":"餐饮美食"});
        assert!(tool.validator.is_valid(&valid));
        for (key, value) in [
            ("date", json!("2026-02-30")),
            ("time", json!("25:01")),
            ("family_id", json!("another")),
            ("amount", json!(-1)),
            ("members", json!([1])),
        ] {
            let mut args = valid.clone();
            args[key] = value;
            assert!(!tool.validator.is_valid(&args), "{key}");
        }
    }
}
