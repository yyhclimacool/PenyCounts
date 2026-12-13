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
    let exported = transaction::export_csv(&pool, family, filter())
        .await
        .unwrap();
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
