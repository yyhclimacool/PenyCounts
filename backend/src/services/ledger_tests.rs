//! Run with DATABASE_URL pointing at a disposable PostgreSQL server and
//! `cargo test --locked -- --include-ignored`. SQLx creates a database per test.

use super::{ai, ai_tools, auth, family, stats, transaction};
use crate::config::AppConfig;
use crate::errors::AppError;
use crate::models::{LlmConfigRequest, RegisterRequest, SaveReportRequest, TransactionFilter};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

async fn fixture(pool: &PgPool) -> (Uuid, Uuid) {
    let user = sqlx::query_scalar("INSERT INTO users (email,nickname,password_hash) VALUES ('test','test','unused') RETURNING id")
        .fetch_one(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let family = family::create_default_family(&mut tx, user).await.unwrap();
    tx.commit().await.unwrap();
    (user, family)
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn filtered_csv_preserves_members_time_and_currency(pool: PgPool) {
    let (user, family) = fixture(&pool).await;
    let csv = "备注,日期,分类,金额,收支,人员,时间,币种\nlunch,2026/01/31,餐饮美食,10,支出,\"A,A,B,C\",11:22:33,USD\ntea,2026/01/31,餐饮美食,2,支出,A,12:10:00,CNY\n";
    let imported = transaction::import_csv(&pool, user, family, csv)
        .await
        .unwrap();
    assert_eq!(imported.imported, 2);
    let filter = || -> TransactionFilter {
        serde_json::from_value(json!({"member_name":"A","search":"lunch"})).unwrap()
    };
    let page = transaction::list_transactions(&pool, family, filter())
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    let id = page.data[0].id;
    assert!(matches!(
        transaction::get_transaction_members(&pool, Uuid::new_v4(), id).await,
        Err(AppError::NotFound(_))
    ));
    let members = transaction::get_transaction_members(&pool, family, id)
        .await
        .unwrap();
    assert_eq!(members.len(), 3);
    assert_eq!(
        members.iter().map(|m| m.share_amount).sum::<Decimal>(),
        Decimal::TEN
    );
    use futures::TryStreamExt;
    let exported = transaction::export_stream(pool.clone(), family, filter())
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
        .concat();
    assert!(exported.contains("\"A, B, C\""));
    assert!(!exported.contains("tea"));
    let mut tx = pool.begin().await.unwrap();
    let other = family::create_default_family(&mut tx, user).await.unwrap();
    tx.commit().await.unwrap();
    transaction::import_csv(&pool, user, other, &exported)
        .await
        .unwrap();
    let restored = transaction::list_transactions(&pool, other, filter())
        .await
        .unwrap();
    assert_eq!(restored.data[0].currency, "USD");
    assert_eq!(restored.data[0].time, page.data[0].time);
    assert_eq!(
        stats::monthly_trend(&pool, family, "CNY", 2026)
            .await
            .unwrap()[0]
            .expense,
        Decimal::from(2)
    );
    let ctx = ai_tools::ToolContext {
        pool,
        user_id: user,
        family_id: family,
        now: chrono::Utc::now().fixed_offset(),
    };
    let out = ai_tools::execute(
        &ctx,
        "query_transactions",
        r#"{"start_date":"2026-01-01","end_date":"2026-01-31"}"#,
    )
    .await
    .unwrap();
    assert!(out.text.contains("USD 总收入 0.00 / 总支出 10.00"));
    assert!(out.text.contains("CNY 总收入 0.00 / 总支出 2.00"));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn failed_activation_does_not_disable_current_config(pool: PgPool) {
    let (user, family) = fixture(&pool).await;
    let config = ai::create_llm_config(
        &pool,
        user,
        family,
        LlmConfigRequest {
            provider: "test".into(),
            api_url: "https://example.invalid".into(),
            api_key: None,
            model_name: "test".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        ai::set_active_llm_config(&pool, family, Uuid::new_v4()).await,
        Err(AppError::NotFound(_))
    ));
    let configs = ai::get_llm_configs(&pool, family).await.unwrap();
    assert_eq!(configs[0].id, config.id);
    assert!(configs[0].is_active);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn parallel_report_writes_share_one_archive_entry(pool: PgPool) {
    let (user, family) = fixture(&pool).await;
    let save = |month| {
        ai::save_report(
            &pool,
            user,
            family,
            SaveReportRequest {
                period: "monthly".into(),
                year: 2026,
                month,
                content: "report".into(),
                model_name: None,
            },
        )
    };
    assert!(matches!(save(None).await, Err(AppError::Validation(_))));
    let (a, b) = tokio::try_join!(save(Some(12)), save(Some(12))).unwrap();
    assert_eq!(a.id, b.id);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn failed_family_creation_rolls_back_registration(pool: PgPool) {
    sqlx::query(
        "ALTER TABLE family_members ADD CONSTRAINT reject_test_owner CHECK (role <> 'owner')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let config = AppConfig {
        database_url: String::new(),
        jwt_secret: "unused".into(),
        jwt_expiry_hours: 1,
        server_host: String::new(),
        server_port: 0,
        frontend_url: String::new(),
    };
    let result = auth::register(
        &pool,
        &config,
        RegisterRequest {
            username: "test".into(),
            password: "test1234".into(),
        },
    )
    .await;
    assert!(matches!(result, Err(AppError::Internal(_))));
    let empty: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM users) AND NOT EXISTS(SELECT FROM families)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(empty);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn custom_subcategories_on_default_categories_stay_in_their_family(pool: PgPool) {
    let (user, family) = fixture(&pool).await;
    sqlx::query(
        "INSERT INTO subcategories(category_id, user_id, family_id, name)
         SELECT id, $1, $2, 'test-private-subcategory' FROM categories WHERE user_id IS NULL LIMIT 1",
    )
    .bind(user)
    .bind(family)
    .execute(&pool)
    .await
    .unwrap();
    let own = ai_tools::CategoryTree::load(&pool, family).await.unwrap();
    let other = ai_tools::CategoryTree::load(&pool, Uuid::new_v4())
        .await
        .unwrap();
    assert!(own.prompt_listing().contains("test-private-subcategory"));
    assert!(!other.prompt_listing().contains("test-private-subcategory"));
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn stale_and_unscoped_requests_cannot_clear_the_active_ledger(pool: PgPool) {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (user, previous) = fixture(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let active = family::create_default_family(&mut tx, user).await.unwrap();
    tx.commit().await.unwrap();
    let config = AppConfig {
        database_url: String::new(),
        jwt_secret: "disposable".into(),
        jwt_expiry_hours: 1,
        server_host: String::new(),
        server_port: 0,
        frontend_url: "http://localhost".into(),
    };
    let token = auth::generate_jwt(&config, user).unwrap();
    let app = crate::handlers::create_router(pool.clone(), std::sync::Arc::new(config));
    let request = |method: &str, path: &str, context: Option<Uuid>| {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {token}"));
        if let Some(id) = context {
            req = req.header("X-Family-Id", id.to_string());
        }
        req
    };
    let response = app
        .clone()
        .oneshot(
            request("POST", "/api/transactions/import", Some(active))
                .header("Content-Type", "text/csv; charset=utf-8")
                .body(Body::from("日期,收支,金额\n2026/01/02,支出,1\n"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_success());
    for (context, status) in [
        (Some(previous), StatusCode::CONFLICT),
        (None, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let response = app
            .clone()
            .oneshot(
                request("DELETE", "/api/transactions/clear", context)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if context.is_some() {
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["code"],
                "FAMILY_CHANGED"
            );
        }
    }
    let notes: Vec<Option<String>> =
        sqlx::query_scalar("SELECT note FROM transactions WHERE family_id = $1")
            .bind(active)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(notes, vec![None]);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn csv_replay_preserves_linked_gifts_and_commas_in_names(pool: PgPool) {
    use futures::TryStreamExt;
    let (user, source) = fixture(&pool).await;
    let (_, target) = super::social_gift::create_social_gift(
        &pool,
        user,
        source,
        serde_json::from_value(json!({
            "type":"give","person_name":"Last, First","relation":"同事","occasion":"生日",
            "amount":"100","currency":"CNY","date":"2026-01-02","kind":"红包"
        }))
        .unwrap(),
        chrono::NaiveTime::MIN,
    )
    .await
    .unwrap();
    assert!(target.is_some());
    let csv = transaction::export_stream(
        pool.clone(),
        source,
        serde_json::from_value(json!({})).unwrap(),
    )
    .try_collect::<Vec<_>>()
    .await
    .unwrap()
    .concat();
    let mut tx = pool.begin().await.unwrap();
    let destination = family::create_default_family(&mut tx, user).await.unwrap();
    tx.commit().await.unwrap();
    for (family, expected) in [(source, 0), (destination, 1), (destination, 0)] {
        let report = transaction::import_csv(&pool, user, family, &csv)
            .await
            .unwrap();
        assert_eq!(report.imported, expected, "{:?}", report.errors);
        assert_eq!(report.skipped, 1 - expected);
    }
    let records: Vec<(String, String, String, Decimal)> = sqlx::query_as(
        "SELECT g.person_name, g.relation, m.member_name, m.share_amount FROM social_gifts g
         JOIN transaction_members m ON g.transaction_id=m.transaction_id WHERE g.family_id=$1",
    )
    .bind(destination)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        records,
        vec![(
            "Last, First".into(),
            "同事".into(),
            "Last, First".into(),
            Decimal::from(100)
        )]
    );
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn social_filter_precedes_pagination_and_empty_pages_keep_total(pool: PgPool) {
    let (user, family) = fixture(&pool).await;
    let mut csv =
        "日期,收支,金额,分类,人员\n2026/01/01,支出,100,人情往来,\"Alice,Bob\"\n".to_owned();
    csv.push_str(&"2026/01/02,支出,1,餐饮美食,Alice\n".repeat(100));
    assert_eq!(
        transaction::import_csv(&pool, user, family, &csv)
            .await
            .unwrap()
            .imported,
        101
    );
    let filter = |social: bool, page: i64| {
        serde_json::from_value(
            json!({"social_only":social,"member_name":"Alice","page":page,"per_page":100}),
        )
        .unwrap()
    };
    let social = transaction::list_transactions(&pool, family, filter(true, 1))
        .await
        .unwrap();
    assert_eq!(social.total, 1);
    assert_eq!(social.data[0].amount, Decimal::from(100));
    let shares = transaction::get_transaction_members(&pool, family, social.data[0].id)
        .await
        .unwrap();
    assert_eq!(shares.len(), 2);
    assert!(shares.iter().all(|m| m.share_amount == Decimal::from(50)));
    for (page, count) in [(1, 100), (2, 1), (3, 0)] {
        let all = transaction::list_transactions(&pool, family, filter(false, page))
            .await
            .unwrap();
        assert_eq!(all.total, 101);
        assert_eq!(all.data.len(), count);
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn category_deletion_and_period_conflicts_leave_budgets_intact(pool: PgPool) {
    use super::{budget, category};
    use crate::models::{BudgetRequest, CreateCategoryRequest};
    let (user, family) = fixture(&pool).await;
    let cat = category::create_category(
        &pool,
        user,
        family,
        CreateCategoryRequest {
            name: "Test".into(),
            r#type: "expense".into(),
            icon: "🧾".into(),
        },
    )
    .await
    .unwrap();
    let limit = |period: &str| BudgetRequest {
        category_id: Some(cat.id),
        amount: Decimal::ZERO,
        period: period.into(),
    };
    budget::create_budget(&pool, user, family, limit("monthly"))
        .await
        .unwrap();
    let annual = budget::create_budget(&pool, user, family, limit("yearly"))
        .await
        .unwrap();
    assert!(matches!(
        budget::update_budget(&pool, family, annual.id, limit("monthly")).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        category::delete_category(&pool, family, cat.id).await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(budget::list_budgets(&pool, family).await.unwrap().len(), 2);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn future_transactions_are_preserved_but_do_not_count_as_activity(pool: PgPool) {
    let (user, family) = fixture(&pool).await;
    let tomorrow = chrono::Local::now().date_naive() + chrono::Duration::days(1);
    let csv = format!("日期,收支,金额\n{tomorrow},支出,10\n");
    assert_eq!(
        transaction::import_csv(&pool, user, family, &csv)
            .await
            .unwrap()
            .imported,
        1
    );
    let streak = super::streak::generate(&pool, family).await.unwrap();
    assert_eq!(streak.longest_streak, 0);
    let summary = super::insights::generate(&pool, family)
        .await
        .unwrap()
        .overview;
    assert_eq!(summary.days_since_last_txn, None);
    assert_eq!(summary.month_expense, Decimal::ZERO);
    assert_eq!(summary.projected_expense, Decimal::ZERO);
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL server"]
async fn settings_and_csv_distinguish_same_named_system_and_custom_categories(pool: PgPool) {
    use super::{category, settings};
    use futures::TryStreamExt;
    let (user, source) = fixture(&pool).await;
    let system:Uuid=sqlx::query_scalar("SELECT id FROM categories WHERE user_id IS NULL AND type = 'expense' AND name = '餐饮美食'")
        .fetch_one(&pool).await.unwrap();
    let custom = category::create_category(
        &pool,
        user,
        source,
        serde_json::from_value(json!({
            "name":"餐饮美食","type":"expense","icon":"X"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    for (id, label) in [(system, "system"), (custom.id, "custom")] {
        let req = serde_json::from_value(json!({
            "category_id":id,"amount":"10","type":"expense","currency":"CNY",
            "date":"2026-01-01","time":"12:00:00","note":label
        }))
        .unwrap();
        transaction::create_transaction(&pool, user, source, req)
            .await
            .unwrap();
    }
    let csv = transaction::export_stream(
        pool.clone(),
        source,
        serde_json::from_value(json!({})).unwrap(),
    )
    .try_collect::<Vec<_>>()
    .await
    .unwrap()
    .concat();
    let config = settings::export_settings(&pool, user, source)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let dest = family::create_default_family(&mut tx, user).await.unwrap();
    tx.commit().await.unwrap();
    // Until the destination has the custom category, only its system entry is safe.
    let result = transaction::import_csv(&pool, user, dest, &csv)
        .await
        .unwrap();
    assert_eq!((result.imported, result.skipped), (1, 1));
    settings::import_settings(&pool, user, dest, config)
        .await
        .unwrap();
    let replay = transaction::import_csv(&pool, user, dest, &csv)
        .await
        .unwrap();
    assert_eq!((replay.imported, replay.skipped), (1, 1));
    let restored:Vec<(String,bool)>=sqlx::query_as(
        "SELECT t.note,c.user_id IS NULL FROM transactions t JOIN categories c ON t.category_id = c.id
         WHERE t.family_id=$1 ORDER BY t.note"
    ).bind(dest).fetch_all(&pool).await.unwrap();
    assert_eq!(
        restored,
        vec![("custom".into(), false), ("system".into(), true)]
    );
}

mod ai_booking {
    use super::*;
    use crate::middleware::AuthUser;
    use crate::services::booking::{self, Action, Change, Item, State};

    async fn setup(pool: &PgPool) -> (AuthUser, ai_tools::ToolContext, ai_tools::CategoryTree) {
        let (user_id, family_id) = fixture(pool).await;
        let auth = AuthUser { user_id, family_id };
        let ctx = ai_tools::ToolContext {
            pool: pool.clone(),
            user_id,
            family_id,
            now: chrono::Utc::now().fixed_offset(),
        };
        (
            auth,
            ctx,
            ai_tools::CategoryTree::load(pool, family_id).await.unwrap(),
        )
    }

    async fn message(ctx: &ai_tools::ToolContext) -> Uuid {
        sqlx::query_scalar("INSERT INTO chat_messages(user_id,family_id,role,content) VALUES ($1,$2,'user','记账') RETURNING id")
            .bind(ctx.user_id).bind(ctx.family_id).fetch_one(&ctx.pool).await.unwrap()
    }

    async fn coffee(
        ctx: &ai_tools::ToolContext,
        tree: &ai_tools::CategoryTree,
        amount: u32,
    ) -> Item {
        ai_tools::prepare_entry(ctx,tree,"create_transaction",&json!({
            "type":"expense","amount":amount,"category_name":"餐饮美食","merchant":"咖啡店","members":["甲","乙"]
        }).to_string(),"咖啡店").await.unwrap()
    }

    async fn counts(pool: &PgPool) -> (i64, i64, i64) {
        sqlx::query_as("SELECT (SELECT count(*) FROM transactions),(SELECT count(*) FROM social_gifts),(SELECT count(*) FROM transaction_members)")
            .fetch_one(pool).await.unwrap()
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL server"]
    async fn mixed_batch_is_editable_before_commit_and_reversible_once(pool: PgPool) {
        let (auth, ctx, tree) = setup(&pool).await;
        let gift = ai_tools::prepare_entry(
            &ctx,
            &tree,
            "create_social_gift",
            r#"{"type":"give","person_name":"小林","occasion":"生日","amount":200}"#,
            "生日红包",
        )
        .await
        .unwrap();
        let id = message(&ctx).await;
        let items = vec![coffee(&ctx, &tree, 20).await, gift];
        let draft = booking::start(&pool, &auth, id, items).await.unwrap();
        assert_eq!(draft.state, State::Pending);
        assert_eq!(counts(&pool).await, (0, 0, 0));
        let history = ai::get_chat_history(&pool, ctx.family_id).await.unwrap();
        assert_eq!(history[0].booking.as_ref().unwrap()["state"], "pending");
        let edit = ai_tools::revise_draft(&ctx, &tree, &draft, r#"{"line":2,"amount":"188.80"}"#)
            .await
            .unwrap();
        let confirm = |version| Change {
            version,
            action: Action::Confirm {
                allow_duplicates: vec![],
            },
        };
        assert!(matches!(
            booking::change(&pool, &auth, id, confirm(draft.version)).await,
            Err(AppError::Conflict(_))
        ));
        let (first, second) = tokio::join!(
            booking::change(&pool, &auth, id, confirm(edit.version)),
            booking::change(&pool, &auth, id, confirm(edit.version))
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let batch = first.or(second).unwrap();
        assert_eq!(counts(&pool).await, (2, 1, 3));
        let amount: Decimal = sqlx::query_scalar("SELECT amount FROM social_gifts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(amount, Decimal::new(18880, 2));
        let undo = || Change {
            version: batch.version,
            action: Action::Undo { index: None },
        };
        let reversed = booking::change(&pool, &auth, id, undo()).await.unwrap();
        assert_eq!(reversed.state, State::Undone);
        assert!(booking::change(&pool, &auth, id, undo()).await.is_err());
        assert_eq!(counts(&pool).await, (0, 0, 0));
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL server"]
    async fn duplicate_candidates_require_review_even_when_created_after_preview(pool: PgPool) {
        let (auth, ctx, tree) = setup(&pool).await;
        let item = coffee(&ctx, &tree, 19).await;
        let id = message(&ctx).await;
        let batch = booking::start(
            &pool,
            &auth,
            id,
            vec![item.clone(), coffee(&ctx, &tree, 23).await],
        )
        .await
        .unwrap();
        let other = message(&ctx).await;
        let single = booking::start(&pool, &auth, other, vec![item.clone()])
            .await
            .unwrap();
        assert_eq!(single.state, State::Recorded);
        let confirm = |version| Change {
            version,
            action: Action::Confirm {
                allow_duplicates: vec![0],
            },
        };
        let reviewed = booking::change(&pool, &auth, id, confirm(batch.version))
            .await
            .unwrap();
        assert_eq!(reviewed.state, State::Pending);
        let candidate = reviewed.items[0].duplicate.as_ref().unwrap();
        assert_eq!(Some(candidate.id), single.items[0].transaction_id);
        assert_eq!(counts(&pool).await, (1, 0, 2));
        let repeated =
            transaction::create_checked(&pool, ctx.user_id, ctx.family_id, &item.entry, None)
                .await
                .unwrap()
                .unwrap_err();
        assert_eq!(repeated.id, candidate.id);
        let posted = booking::change(&pool, &auth, id, confirm(reviewed.version))
            .await
            .unwrap();
        assert_eq!(posted.state, State::Recorded);
        assert_eq!(counts(&pool).await, (3, 0, 6));
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL server"]
    async fn external_change_blocks_entire_undo_and_stale_draft_edits(pool: PgPool) {
        let (auth, ctx, tree) = setup(&pool).await;
        let id = message(&ctx).await;
        let draft = booking::start(
            &pool,
            &auth,
            id,
            vec![coffee(&ctx, &tree, 3).await, coffee(&ctx, &tree, 4).await],
        )
        .await
        .unwrap();
        let posted = booking::change(
            &pool,
            &auth,
            id,
            Change {
                version: 1,
                action: Action::Confirm {
                    allow_duplicates: vec![],
                },
            },
        )
        .await
        .unwrap();
        assert!(
            ai_tools::revise_draft(&ctx, &tree, &draft, r#"{"line":1,"amount":99}"#)
                .await
                .is_err()
        );
        let second = &posted.items[1];
        let mut edit = second.entry.clone();
        edit.amount = Decimal::from(24);
        transaction::update_transaction(
            &pool,
            ctx.user_id,
            ctx.family_id,
            second.transaction_id.unwrap(),
            edit,
        )
        .await
        .unwrap();
        let undo = Change {
            version: posted.version,
            action: Action::Undo { index: None },
        };
        assert!(matches!(
            booking::change(&pool, &auth, id, undo).await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(counts(&pool).await, (2, 0, 4));
        assert_eq!(
            transaction::get_transaction(&pool, ctx.family_id, second.transaction_id.unwrap())
                .await
                .unwrap()
                .amount,
            Decimal::from(24)
        );
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL server"]
    async fn repeated_categories_suggest_a_choice_without_saving_or_applying_it(pool: PgPool) {
        let (_, ctx, tree) = setup(&pool).await;
        let usual = Uuid::parse_str("a1000000-0000-4000-8000-000000000002").unwrap();
        for amount in [3, 4] {
            let mut item = coffee(&ctx, &tree, amount).await;
            assert!(!item.suggested);
            item.entry.category_id = usual;
            item.entry.note = Some(format!("咖啡店 · 订单 {amount}"));
            transaction::create_transaction(&pool, ctx.user_id, ctx.family_id, item.entry)
                .await
                .unwrap();
        }
        let suggestion = coffee(&ctx, &tree, 5).await;
        assert!(suggestion.suggested);
        assert!(!suggestion.rule_applied);
        assert_eq!(suggestion.previous_choice.unwrap().category_id, usual);
        assert_ne!(suggestion.entry.category_id, usual);
        assert!(booking::rules(&pool, ctx.family_id).await.unwrap().is_empty());

        // Same date and time, later insertion. A different choice ends the streak.
        transaction::create_transaction(&pool, ctx.user_id, ctx.family_id, suggestion.entry)
            .await
            .unwrap();
        assert!(!coffee(&ctx, &tree, 6).await.suggested);
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL server"]
    async fn merchant_rules_and_chat_writes_respect_family_and_explicit_choices(pool: PgPool) {
        let (auth, ctx, tree) = setup(&pool).await;
        let rule = booking::remember(
            &pool,
            ctx.family_id,
            serde_json::from_value(json!({
                "merchant":"咖啡店","category_id":"a1000000-0000-4000-8000-000000000002"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let inferred = coffee(&ctx, &tree, 10).await;
        assert!(inferred.rule_applied);
        assert_eq!(inferred.entry.category_id, rule.category_id);
        let specified = ai_tools::prepare_entry(
            &ctx,
            &tree,
            "create_transaction",
            r#"{"type":"expense","amount":20,"category_name":"餐饮美食","merchant":"咖啡店"}"#,
            "咖啡店算餐饮美食",
        )
        .await
        .unwrap();
        assert!(!specified.rule_applied);
        assert_ne!(specified.entry.category_id, rule.category_id);
        let id = message(&ctx).await;
        let mut tx = pool.begin().await.unwrap();
        let new_family = family::create_default_family(&mut tx, ctx.user_id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(booking::rules(&pool, new_family).await.unwrap().is_empty());
        assert!(matches!(
            booking::start(&pool, &auth, id, vec![inferred]).await,
            Err(AppError::FamilyChanged)
        ));
        assert_eq!(counts(&pool).await, (0, 0, 0));
    }

    #[sqlx::test]
    #[ignore = "requires a disposable PostgreSQL server"]
    async fn chat_lookup_uses_the_same_filters_and_amount_order_as_the_ledger(pool: PgPool) {
        let (_, ctx, _) = setup(&pool).await;
        transaction::import_csv(&pool,ctx.user_id,ctx.family_id,"日期,收支,金额,人员,备注\n2026/02/01,支出,10,甲,咖啡\n2026/01/02,支出,15,甲,咖啡\n2026/01/02,支出,28,乙,咖啡\n").await.unwrap();
        let result=ai_tools::execute(&ctx,"query_transactions",r#"{"start_date":"2026-01-01","end_date":"2026-02-28","member_name":"甲","keyword":"咖啡","sort_by":"amount_desc","limit":1}"#).await.unwrap();
        let link = result.link.unwrap();
        let filter = serde_json::from_value(link["filters"].clone()).unwrap();
        let page = transaction::list_transactions(&pool, ctx.family_id, filter)
            .await
            .unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.data[0].amount, Decimal::from(15));
        assert!(result.text.contains(&page.data[0].id.to_string()));
    }
}
