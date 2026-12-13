use chrono::{Months, NaiveDate};
use rust_decimal::{prelude::ToPrimitive, Decimal};
use sqlx::PgPool;
use uuid::Uuid;

use crate::errors::AppError;
use crate::models::{
    CategoryBreakdown, DailyTrendItem, MemberBreakdown, MonthlyTrendItem, SocialSummary,
    Transaction, YearlyTrendItem,
};

pub(crate) fn date_range(
    year: i32,
    month: Option<u32>,
) -> Result<(NaiveDate, NaiveDate), AppError> {
    let start = NaiveDate::from_ymd_opt(year, month.unwrap_or(1), 1)
        .ok_or_else(|| AppError::Validation("年份或月份无效".into()))?;
    let end = start
        .checked_add_months(Months::new(if month.is_some() { 1 } else { 12 }))
        .ok_or_else(|| AppError::Validation("超出日期范围".into()))?;
    Ok((start, end))
}

pub async fn monthly_trend(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
) -> Result<Vec<MonthlyTrendItem>, AppError> {
    let (from, to) = date_range(year, None)?;
    tracing::debug!(family_id = %family_id, year = year, "svc::monthly_trend: querying");
    let rows = sqlx::query_as::<_, MonthlyTrendItem>(
        "SELECT
             EXTRACT(MONTH FROM date)::int4 AS month,
             COALESCE(SUM(CASE WHEN type = 'income'  THEN amount ELSE 0 END), 0) AS income,
             COALESCE(SUM(CASE WHEN type = 'expense' THEN amount ELSE 0 END), 0) AS expense
         FROM transactions
         WHERE family_id = $1 AND date >= $2 AND date < $3 AND currency = $4
         GROUP BY EXTRACT(MONTH FROM date)
         ORDER BY month",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .fetch_all(pool)
    .await?;
    tracing::debug!(rows = rows.len(), "svc::monthly_trend: done");

    Ok(rows)
}

pub async fn monthly_detail(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
    month: u32,
) -> Result<Vec<Transaction>, AppError> {
    let (from, to) = date_range(year, Some(month))?;
    tracing::debug!(family_id = %family_id, year = year, month = month, "svc::monthly_detail: querying");
    let transactions = sqlx::query_as::<_, Transaction>(
        "SELECT * FROM transactions
         WHERE family_id = $1 AND date >= $2 AND date < $3 AND currency = $4
         ORDER BY date DESC, time DESC",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .fetch_all(pool)
    .await?;
    tracing::debug!(count = transactions.len(), "svc::monthly_detail: done");

    Ok(transactions)
}

pub async fn category_breakdown(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
    month: Option<u32>,
    txn_type: Option<&str>,
) -> Result<Vec<CategoryBreakdown>, AppError> {
    let (from, to) = date_range(year, month)?;
    let effective_type = txn_type.unwrap_or("expense");
    tracing::debug!(
        family_id = %family_id,
        year = year,
        month = ?month,
        effective_type = effective_type,
        "svc::category_breakdown: querying"
    );

    let mut rows = sqlx::query_as::<_, CategoryBreakdown>(
        "SELECT
             c.id    AS category_id,
             c.name  AS category_name,
             c.icon  AS icon,
             COALESCE(SUM(t.amount), 0) AS total,
             0.0::float8 AS percentage
         FROM transactions t
         JOIN categories c ON t.category_id = c.id
         WHERE t.family_id = $1 AND t.date >= $2 AND t.date < $3 AND t.currency = $4
           AND t.type = $5
         GROUP BY c.id, c.name, c.icon
         ORDER BY total DESC",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .bind(effective_type)
    .fetch_all(pool)
    .await?;
    tracing::debug!(categories = rows.len(), "svc::category_breakdown: raw query done");

    let grand_total: Decimal = rows.iter().map(|r| r.total).sum();
    tracing::debug!(grand_total = %grand_total, "svc::category_breakdown: computing percentages");
    if !grand_total.is_zero() {
        for row in &mut rows {
            let ratio = (row.total / grand_total).to_f64().unwrap_or_default();
            row.percentage = (ratio * 10000.0).round() / 100.0;
        }
    }

    Ok(rows)
}

pub async fn subcategory_breakdown(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
    month: Option<u32>,
    txn_type: Option<&str>,
) -> Result<Vec<crate::models::SubcategoryBreakdown>, AppError> {
    let (from, to) = date_range(year, month)?;
    let effective_type = txn_type.unwrap_or("expense");
    let rows = sqlx::query_as::<_, crate::models::SubcategoryBreakdown>(
        "SELECT
             c.id    AS category_id,
             c.name  AS category_name,
             s.id    AS subcategory_id,
             s.name  AS subcategory_name,
             COALESCE(SUM(t.amount), 0) AS total
         FROM transactions t
         JOIN categories c ON t.category_id = c.id
         LEFT JOIN subcategories s ON t.subcategory_id = s.id
         WHERE t.family_id = $1 AND t.date >= $2 AND t.date < $3 AND t.currency = $4
           AND t.type = $5
         GROUP BY c.id, c.name, s.id, s.name
         ORDER BY total DESC",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .bind(effective_type)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn member_breakdown(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
    month: Option<u32>,
    txn_type: Option<&str>,
) -> Result<Vec<MemberBreakdown>, AppError> {
    let (from, to) = date_range(year, month)?;
    tracing::debug!(
        family_id = %family_id,
        year = year,
        month = ?month,
        r#type = ?txn_type,
        "svc::member_breakdown: querying"
    );
    let rows = sqlx::query_as::<_, MemberBreakdown>(
        "SELECT
             tm.member_name,
             COALESCE(SUM(tm.share_amount), 0) AS total
         FROM transaction_members tm
         JOIN transactions t ON tm.transaction_id = t.id
         WHERE t.family_id = $1 AND t.date >= $2 AND t.date < $3 AND t.currency = $4
           AND ($5::text IS NULL OR t.type = $5)
         GROUP BY tm.member_name
         ORDER BY total DESC",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .bind(txn_type)
    .fetch_all(pool)
    .await?;
    tracing::debug!(members = rows.len(), "svc::member_breakdown: done");

    Ok(rows)
}

pub async fn social_summary(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
) -> Result<Vec<SocialSummary>, AppError> {
    let (from, to) = date_range(year, None)?;
    tracing::debug!(family_id = %family_id, year = year, "svc::social_summary: querying from transactions");
    let rows = sqlx::query_as::<_, SocialSummary>(
        "SELECT
             tm.member_name AS person_name,
             COALESCE(SUM(CASE WHEN t.type = 'expense' THEN tm.share_amount ELSE 0 END), 0) AS given,
             COALESCE(SUM(CASE WHEN t.type = 'income'  THEN tm.share_amount ELSE 0 END), 0) AS received,
             COALESCE(
                 SUM(CASE WHEN t.type = 'income'  THEN tm.share_amount ELSE 0 END)
               - SUM(CASE WHEN t.type = 'expense' THEN tm.share_amount ELSE 0 END),
                 0
             ) AS net
         FROM transactions t
         JOIN categories c ON t.category_id = c.id
         JOIN transaction_members tm ON tm.transaction_id = t.id
         WHERE t.family_id = $1 AND t.date >= $2 AND t.date < $3 AND t.currency = $4
           AND c.name LIKE '%人情%'
         GROUP BY tm.member_name
         ORDER BY tm.member_name",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .fetch_all(pool)
    .await?;
    tracing::debug!(rows = rows.len(), "svc::social_summary: done");

    Ok(rows)
}

pub async fn daily_trend(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
    month: u32,
) -> Result<Vec<DailyTrendItem>, AppError> {
    let (from, to) = date_range(year, Some(month))?;
    tracing::debug!(family_id = %family_id, year = year, month = month, "svc::daily_trend: querying");
    let rows = sqlx::query_as::<_, DailyTrendItem>(
        "SELECT
             EXTRACT(DAY FROM date)::int4 AS day,
             COALESCE(SUM(CASE WHEN type = 'income'  THEN amount ELSE 0 END), 0) AS income,
             COALESCE(SUM(CASE WHEN type = 'expense' THEN amount ELSE 0 END), 0) AS expense
         FROM transactions
         WHERE family_id = $1 AND date >= $2 AND date < $3 AND currency = $4
         GROUP BY EXTRACT(DAY FROM date)
         ORDER BY day",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .fetch_all(pool)
    .await?;
    tracing::debug!(rows = rows.len(), "svc::daily_trend: done");

    Ok(rows)
}

pub async fn daily_heatmap(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
    year: i32,
) -> Result<Vec<crate::models::DailyHeatmapItem>, AppError> {
    let (from, to) = date_range(year, None)?;
    let rows = sqlx::query_as::<_, crate::models::DailyHeatmapItem>(
        "SELECT
             date,
             COALESCE(SUM(CASE WHEN type = 'income'  THEN amount ELSE 0 END), 0) AS income,
             COALESCE(SUM(CASE WHEN type = 'expense' THEN amount ELSE 0 END), 0) AS expense
         FROM transactions
         WHERE family_id = $1 AND date >= $2 AND date < $3 AND currency = $4
         GROUP BY date
         ORDER BY date",
    )
    .bind(family_id)
    .bind(from)
    .bind(to)
    .bind(currency)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn yearly_trend(
    pool: &PgPool,
    family_id: Uuid,
    currency: &str,
) -> Result<Vec<YearlyTrendItem>, AppError> {
    tracing::debug!(family_id = %family_id, "svc::yearly_trend: querying");
    let rows = sqlx::query_as::<_, YearlyTrendItem>(
        "SELECT
             EXTRACT(YEAR FROM date)::int4 AS year,
             COALESCE(SUM(CASE WHEN type = 'income'  THEN amount ELSE 0 END), 0) AS income,
             COALESCE(SUM(CASE WHEN type = 'expense' THEN amount ELSE 0 END), 0) AS expense
         FROM transactions
         WHERE family_id = $1 AND currency = $2
         GROUP BY EXTRACT(YEAR FROM date)
         ORDER BY year",
    )
    .bind(family_id)
    .bind(currency)
    .fetch_all(pool)
    .await?;
    tracing::debug!(rows = rows.len(), "svc::yearly_trend: done");

    Ok(rows)
}
