//! Exercises the public HTTP boundary, including the real MCP transport.
use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    http::Request,
    Router,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use crate::{config::AppConfig, models::RegisterRequest, services::auth};

struct Client {
    app: Router,
    jwt: String,
    family: Uuid,
}

impl Client {
    async fn new(pool: &PgPool) -> Self {
        let config = Arc::new(AppConfig {
            database_url: String::new(),
            jwt_secret: "test only".into(),
            jwt_expiry_hours: 1,
            server_host: String::new(),
            server_port: 0,
            frontend_url: "https://ledger.example".into(),
        });
        let login = auth::register(
            pool,
            &config,
            RegisterRequest {
                username: Uuid::new_v4().to_string(),
                password: "test only".into(),
            },
        )
        .await
        .unwrap();
        Self {
            app: super::create_router(pool.clone(), config),
            jwt: login.token,
            family: login.user.default_family_id.unwrap(),
        }
    }

    async fn send(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "ledger.example")
            .header("authorization", format!("Bearer {token}"))
            .header("x-family-id", self.family.to_string())
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status().as_u16();
        let bytes = to_bytes(res.into_body(), 1_000_000).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn issue(&self, can_create: bool) -> Value {
        let (status, body) = self
            .send(
                "POST",
                "/api/mcp/tokens",
                &self.jwt,
                json!({"name":"测试", "can_create":can_create}),
            )
            .await;
        assert_eq!(status, 201);
        body
    }

    async fn manager(&self) -> String {
        let (status, body) = self
            .send(
                "POST",
                "/api/mcp/tokens",
                &self.jwt,
                json!({"name":"完整读写", "can_create":true, "can_manage":true}),
            )
            .await;
        assert_eq!(status, 201);
        assert_eq!(body["info"]["can_manage"], true);
        body["token"].as_str().unwrap().to_owned()
    }

    async fn data(&self, token: &str, name: &str, args: Value) -> Value {
        let response = self.call(token, name, args).await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        response["result"]["structuredContent"].clone()
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> Value {
        let (status, body) = self
            .send(
                "POST",
                "/api/mcp",
                token,
                json!({"jsonrpc":"2.0","id":42,"method":method,"params":params}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["id"], 42);
        body
    }

    async fn call(&self, token: &str, name: &str, args: Value) -> Value {
        self.rpc(
            token,
            "tools/call",
            json!({"name":format!("penycounts_{name}"),"arguments":args}),
        )
        .await
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_manage_is_opt_in_and_family_scoped(pool: PgPool) {
    let c = Client::new(&pool).await;
    let other = Client::new(&pool).await;
    let manager = c.manager().await;
    let list = c.rpc(&manager, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 10);
    let changes: Vec<_> = tools
        .iter()
        .filter(|t| t["annotations"]["destructiveHint"] == true)
        .collect();
    assert_eq!(changes.len(), 4);
    for can_create in [false, true] {
        let issued = c.issue(can_create).await;
        assert_eq!(issued["info"]["can_manage"], false);
        for tool in &changes {
            let r = c
                .rpc(
                    issued["token"].as_str().unwrap(),
                    "tools/call",
                    json!({"name":tool["name"],"arguments":{}}),
                )
                .await;
            assert_eq!(r["error"]["code"], -32602);
        }
    }
    let txn = c
        .data(
            &manager,
            "create_transaction",
            json!({
                "amount":20,"type":"expense","category_name":"餐饮美食"
            }),
        )
        .await;
    let foreign = other.manager().await;
    for name in ["update_transaction", "delete_transaction"] {
        let mut args = json!({"transaction_id":txn["transaction_id"]});
        if name == "update_transaction" {
            args["revision"] = txn["revision"].clone();
            args["amount"] = json!(30);
        }
        let result = other.call(&foreign, name, args).await;
        assert_eq!(result["result"]["isError"], true, "{result}");
    }
    let non_gift = c
        .call(
            &manager,
            "delete_social_gift",
            json!({"record_id":txn["transaction_id"]}),
        )
        .await;
    assert_eq!(non_gift["result"]["isError"], true);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_transaction_patch_preserves_omissions_and_rejects_stale_writes(pool: PgPool) {
    let c = Client::new(&pool).await;
    let token = c.manager().await;
    let txn = c
        .data(
            &token,
            "create_transaction",
            json!({
                "amount":12.34,"type":"expense","category_name":"餐饮美食","date":"2026-01-02",
                "note":"午餐","members":["小李","小王"]
            }),
        )
        .await;
    let id = &txn["transaction_id"];
    let target = json!({"transaction_id":id});
    let preview = c.data(&token, "delete_transaction", target.clone()).await;
    assert_eq!(preview["status"], "confirmation_required");
    let range = json!({"start_date":"2026-01-01","end_date":"2026-01-31"});
    let page = c.data(&token, "query_transactions", range.clone()).await;
    assert_eq!(page["items"][0]["revision"], 1);
    let patch = json!({"transaction_id":id,"revision":1,"type":"income","category_name":"工资薪酬",
        "amount":42.55,"currency":"USD","location":"上海","date":"2026-01-12","time":"16:05"});
    let (a, b) = tokio::join!(
        c.call(&token, "update_transaction", patch.clone()),
        c.call(&token, "update_transaction", patch)
    );
    assert_ne!(a["result"]["isError"], b["result"]["isError"], "{a} {b}");
    let stale = c
        .call(
            &token,
            "delete_transaction",
            json!({
                "transaction_id":id,"confirm_delete":preview["confirm_delete"]
            }),
        )
        .await;
    assert_eq!(stale["result"]["isError"], true);
    let updated = c.data(&token, "query_transactions", range.clone()).await;
    let row = &updated["items"][0];
    assert_eq!(row["amount"], "42.55");
    assert_eq!(row["revision"], 2);
    assert_eq!(row["currency"], "USD");
    assert_eq!(row["type"], "income");
    assert_eq!(row["time"], "16:05:00");
    assert_eq!(row["location"], "上海");
    assert_eq!(row["note"], "午餐");
    assert!(row["members"].as_str().unwrap().contains("小李"));
    let cleared = c.data(&token,"update_transaction",json!({
        "transaction_id":id,"revision":2,"note":"","members":[],"location":"","subcategory_name":""
    })).await;
    assert_eq!(cleared["revision"], 3);
    let preview = c.data(&token, "delete_transaction", target).await;
    assert!(preview["preview"]["note"].is_null());
    let delete = json!({"transaction_id":id,"confirm_delete":preview["confirm_delete"]});
    assert_eq!(
        c.data(&token, "delete_transaction", delete.clone()).await["deleted"],
        true
    );
    assert_eq!(
        c.call(&token, "delete_transaction", delete).await["result"]["isError"],
        true
    );
    assert_eq!(
        c.data(&token, "query_transactions", range).await["total"],
        0
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_gift_and_ledger_share_one_revision_and_delete_together(pool: PgPool) {
    let c = Client::new(&pool).await;
    let token = c.manager().await;
    let gift = c
        .data(
            &token,
            "create_social_gift",
            json!({
                "type":"give","amount":88,"person_name":"张三","kind":"红包","date":"2026-01-01"
            }),
        )
        .await;
    let page = c
        .data(&token, "query_social_gifts", json!({"person_name":"张三"}))
        .await;
    let item = &page["items"][0];
    assert_eq!(item["record_id"], gift["transaction_id"]);
    let args = json!({"record_id":item["record_id"],"revision":item["revision"],
        "type":"receive","amount":199,"currency":"HKD","person_name":"李四","kind":"礼金",
        "relation":"朋友","occasion":"婚礼","note":"补记","date":"2026-02-01","time":"09:12"});
    let result = c.data(&token, "update_social_gift", args).await;
    assert_eq!(result["revision"], 2);
    let target = json!({"transaction_id":gift["transaction_id"]});
    let preview = c.data(&token, "delete_transaction", target).await;
    assert_eq!(preview["preview"]["amount"], "199.00");
    assert_eq!(preview["preview"]["currency"], "HKD");
    assert_eq!(preview["preview"]["type"], "income");
    assert_eq!(preview["preview"]["linked"], true);
    let bad = c
        .call(
            &token,
            "update_transaction",
            json!({
                "transaction_id":gift["transaction_id"],"revision":2,"members":[],"amount":22
            }),
        )
        .await;
    assert_eq!(bad["result"]["isError"], true);
    let patch = c
        .data(
            &token,
            "update_transaction",
            json!({
                "transaction_id":gift["transaction_id"],"revision":2,"members":["小李"],"amount":200
            }),
        )
        .await;
    assert_eq!(patch["revision"], 3);
    let info: (String, String, String, String) =
        sqlx::query_as("SELECT person_name,relation,occasion,amount::text FROM social_gifts")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        info,
        ("小李".into(), "朋友".into(), "婚礼".into(), "200.00".into())
    );
    let id = &item["record_id"];
    let preview = c
        .data(&token, "delete_social_gift", json!({"record_id":id}))
        .await;
    let deleted = c
        .data(
            &token,
            "delete_social_gift",
            json!({
                "record_id":id,"confirm_delete":preview["confirm_delete"]
            }),
        )
        .await;
    assert_eq!(deleted["deleted"], true);
    let counts: (i64,i64,i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM transactions),(SELECT count(*) FROM social_gifts),(SELECT count(*) FROM transaction_members)"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (0, 0, 0));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_edits_imports_and_unbooked_gifts_without_duplicating_the_ledger(pool: PgPool) {
    let c = Client::new(&pool).await;
    let token = c.manager().await;
    let imported = c
        .data(
            &token,
            "create_transaction",
            json!({
                "type":"expense","amount":300,"category_name":"人情往来","members":["小方"]
            }),
        )
        .await;
    let id = &imported["transaction_id"];
    let attached = c
        .data(
            &token,
            "update_social_gift",
            json!({
                "record_id":id,"revision":1,"occasion":"乔迁","relation":"同事","amount":320
            }),
        )
        .await;
    assert_eq!(attached["linked"], true);
    let counts: (i64,i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM transactions), (SELECT count(transaction_id) FROM social_gifts)"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (1, 1));

    let unbooked: Uuid = sqlx::query_scalar(
        "INSERT INTO social_gifts(user_id,family_id,type,person_name,occasion,amount,currency,date)
         SELECT created_by,id,'give','小旧','生日',50,'CNY',current_date FROM families WHERE id=$1 RETURNING id"
    ).bind(c.family).fetch_one(&pool).await.unwrap();
    let patch = json!({"record_id":unbooked,"revision":1,"amount":68,"note":"改金额"});
    assert_eq!(
        c.data(&token, "update_social_gift", patch.clone()).await["revision"],
        2
    );
    assert_eq!(
        c.call(&token, "update_social_gift", patch).await["result"]["isError"],
        true
    );
    let page = c
        .data(&token, "query_social_gifts", json!({"person_name":"小旧"}))
        .await;
    assert_eq!(page["items"][0]["revision"], 2);
    assert!(page["items"][0]["transaction_id"].is_null());

    let preview = c
        .data(&token, "delete_transaction", json!({"transaction_id":id}))
        .await;
    assert_eq!(preview["preview"]["linked"], true);
    let wrong = c
        .call(
            &token,
            "delete_social_gift",
            json!({
                "record_id":id,"confirm_delete":preview["confirm_delete"]
            }),
        )
        .await;
    assert_eq!(wrong["result"]["isError"], true);
    c.data(
        &token,
        "delete_transaction",
        json!({
            "transaction_id":id,"confirm_delete":preview["confirm_delete"]
        }),
    )
    .await;
    let remaining: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM social_gifts")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, vec![unbooked]);
    let preview = c
        .data(&token, "delete_social_gift", json!({"record_id":unbooked}))
        .await;
    assert_eq!(preview["preview"]["linked"], false);
    c.data(
        &token,
        "delete_social_gift",
        json!({
            "record_id":unbooked,"confirm_delete":preview["confirm_delete"]
        }),
    )
    .await;
    assert_eq!(
        c.data(&token, "query_social_gifts", json!({})).await["items"],
        json!([])
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_read_only_and_revocation(pool: PgPool) {
    let c = Client::new(&pool).await;
    let issued = c.issue(false).await;
    let token = issued["token"].as_str().unwrap();
    let init = c.rpc(token, "initialize", json!({
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}
    })).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let list = c.rpc(token, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));
    let denied = c
        .call(
            token,
            "create_transaction",
            json!({
                "type":"expense","category_name":"餐饮美食","amount":15
            }),
        )
        .await;
    assert!(denied["error"].is_object() || denied["result"]["isError"] == true);
    assert_eq!(c.send("POST", "/api/mcp", &c.jwt, json!({})).await.0, 401);
    assert_eq!(
        c.send("GET", "/api/mcp/tokens", token, Value::Null).await.0,
        401
    );
    let (_, list) = c.send("GET", "/api/mcp/tokens", &c.jwt, Value::Null).await;
    assert_eq!(list[0]["name"], "测试");
    assert!(!list.to_string().contains(token));
    let path = format!("/api/mcp/tokens/{}", issued["info"]["id"].as_str().unwrap());
    assert_eq!(c.send("DELETE", &path, &c.jwt, Value::Null).await.0, 204);
    assert_eq!(c.send("POST", "/api/mcp", token, json!({})).await.0, 401);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_rejects_untrusted_origins_and_expired_tokens(pool: PgPool) {
    let c = Client::new(&pool).await;
    let issued = c.issue(true).await;
    let token = issued["token"].as_str().unwrap();
    let req = Request::post("/api/mcp")
        .header("host", "ledger.example")
        .header("origin", "https://unrelated.example")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(c.app.clone().oneshot(req).await.unwrap().status(), 403);
    sqlx::query("UPDATE mcp_tokens SET expires_at=now() WHERE family_id=$1")
        .bind(c.family)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(c.send("POST", "/api/mcp", token, json!({})).await.0, 401);
    let (_, tokens) = c.send("GET", "/api/mcp/tokens", &c.jwt, Value::Null).await;
    assert_eq!(tokens, json!([]));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_checks_concurrent_creates_and_links_gifts(pool: PgPool) {
    let c = Client::new(&pool).await;
    let issued = c.issue(true).await;
    let token = issued["token"].as_str().unwrap();
    let list = c.rpc(token, "tools/list", json!({})).await;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 6);
    let mut args = json!({"type":"expense","amount":23.45,"category_name":"餐饮美食",
        "date":"2026-12-01","time":"12:00","note":"午饭","members":["小明","小李"]});
    let (a, b) = tokio::join!(
        c.call(token, "create_transaction", args.clone()),
        c.call(token, "create_transaction", args.clone())
    );
    let status = |r: &Value| r["result"]["structuredContent"]["status"].clone();
    let (ok, duplicate) = if status(&a) == "recorded" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(status(&ok), "recorded", "{ok}");
    assert_eq!(status(&duplicate), "possible_duplicate", "{duplicate}");
    let range = json!({"start_date":"2026-12-01","end_date":"2026-12-31"});
    let query = c.call(token, "query_transactions", range).await;
    assert_eq!(query["result"]["structuredContent"]["total"], 1, "{query}");
    assert_eq!(
        query["result"]["structuredContent"]["items"][0]["amount"],
        "23.45"
    );
    args["confirm_duplicate"] =
        duplicate["result"]["structuredContent"]["confirm_duplicate"].clone();
    assert_eq!(
        status(&c.call(token, "create_transaction", args.clone()).await),
        "recorded"
    );
    assert_ne!(
        status(&c.call(token, "create_transaction", args).await),
        "recorded"
    );
    let gift = c
        .call(
            token,
            "create_social_gift",
            json!({
                "type":"give","amount":88,"date":"2026-12-02","person_name":"小王","kind":"红包"
            }),
        )
        .await;
    assert_eq!(status(&gift), "recorded", "{gift}");
    let gifts = c
        .call(token, "query_social_gifts", json!({"person_name":"小王"}))
        .await;
    assert!(gifts["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("88.00"));
    let stats = c
        .call(
            token,
            "get_statistics",
            json!({"stat_type":"monthly_trend","year":2026}),
        )
        .await;
    assert!(stats["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("134.90"));
    let counts: (i64,i64,i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM transactions), (SELECT count(transaction_id) FROM social_gifts), (SELECT count(*) FROM chat_messages)"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (3, 1, 0));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn mcp_pins_the_family_and_expires_with_membership(pool: PgPool) {
    let c = Client::new(&pool).await;
    let other = Client::new(&pool).await;
    let issued = c.issue(true).await;
    let token = issued["token"].as_str().unwrap();
    let user: Uuid = sqlx::query_scalar("SELECT created_by FROM families WHERE id=$1")
        .bind(c.family)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO family_members(family_id,user_id) VALUES ($1,$2)")
        .bind(other.family)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET default_family_id=$1 WHERE id=$2")
        .bind(other.family)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    let info = other.call(token, "get_context", json!({})).await;
    assert_eq!(
        info["result"]["structuredContent"]["family_id"],
        c.family.to_string()
    );
    let entry =
        json!({"type":"expense","amount":99,"category_name":"餐饮美食","date":"2026-12-04"});
    let write = other.call(token, "create_transaction", entry).await;
    assert_eq!(write["result"]["structuredContent"]["recorded"], true);
    let target: (Uuid, Uuid) = sqlx::query_as("SELECT family_id, user_id FROM transactions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(target, (c.family, user));
    let second = other.issue(false).await;
    let page = other
        .call(
            second["token"].as_str().unwrap(),
            "query_transactions",
            json!({"start_date":"2026-12-01","end_date":"2026-12-31"}),
        )
        .await;
    assert_eq!(page["result"]["structuredContent"]["total"], 0);
    let path = format!("/api/mcp/tokens/{}", issued["info"]["id"].as_str().unwrap());
    assert_eq!(
        other.send("DELETE", &path, &other.jwt, Value::Null).await.0,
        404
    );
    sqlx::query("DELETE FROM family_members WHERE family_id=$1 AND user_id=$2")
        .bind(c.family)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(c.send("POST", "/api/mcp", token, json!({})).await.0, 401);
}
