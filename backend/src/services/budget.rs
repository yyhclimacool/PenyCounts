use chrono::{Datelike, Local};
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

use crate::errors::AppError;
use crate::models::{
    Budget, BudgetRequest, BudgetWithSpent, SavingsGoal, SavingsGoalRequest,
};

// ── Budgets ──────────────────────────────────────────────────────────

/// List budgets with the actual amount spent in the current period
/// (this month for `monthly`, this year for `yearly`).
pub async fn list_budgets(
    pool: &PgPool,
    family_id: Uuid,
) -> Result<Vec<BudgetWithSpent>, AppError> {
    let today = Local::now().date_naive();
    let start = chrono::NaiveDate::from_ymd_opt(today.year(), 1, 1)
        .ok_or_else(|| AppError::Internal("无效年份".into()))?;
    let month = today
        .with_day(1)
        .ok_or_else(|| AppError::Internal("无效月份".into()))?;
    let rows = sqlx::query_as::<_, BudgetWithSpent>(
        "WITH spent AS (
            SELECT category_id, SUM(amount) AS yearly,
                SUM(amount) FILTER (WHERE date >= $3 AND date < $3::date + interval '1 month') AS monthly
            FROM transactions
            WHERE family_id = $1 AND type = 'expense' AND currency = 'CNY' AND date <= $4
              AND date >= $2 AND date < $2::date + interval '1 year'
            GROUP BY GROUPING SETS ((category_id), ())
         )
         SELECT b.id, b.category_id, c.name AS category_name, c.icon AS category_icon,
                b.amount, b.period, b.created_at, 'CNY'::text AS currency,
                COALESCE(CASE WHEN b.period = 'monthly' THEN s.monthly ELSE s.yearly END, 0) AS spent
         FROM budgets b
         LEFT JOIN categories c ON b.category_id = c.id
         LEFT JOIN spent s ON s.category_id IS NOT DISTINCT FROM b.category_id
         WHERE b.family_id = $1
         ORDER BY b.category_id NULLS FIRST, b.created_at",
    ).bind(family_id).bind(start).bind(month).bind(today).fetch_all(pool).await?;
    Ok(rows)
}

async fn validate_budget_category(
    pool: &PgPool,
    family_id: Uuid,
    category: Option<Uuid>,
) -> Result<(), AppError> {
    if let Some(id) = category {
        let cat = super::category::get_category(pool, family_id, id).await?;
        if cat.r#type != "expense" {
            return Err(AppError::Validation("请选择支出分类".into()));
        }
    }
    Ok(())
}

fn validate_period(period: &str) -> Result<(), AppError> {
    if period != "monthly" && period != "yearly" {
        return Err(AppError::Validation(
            "period must be 'monthly' or 'yearly'".to_string(),
        ));
    }
    Ok(())
}

pub async fn create_budget(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    req: BudgetRequest,
) -> Result<Budget, AppError> {
    validate_period(&req.period)?;
    validate_budget_category(pool, family_id, req.category_id).await?;
    if !req.amount.is_zero() {
        super::transaction::validate_amount(req.amount)?;
    }

    let budget = sqlx::query_as::<_, Budget>(
        "INSERT INTO budgets (id, family_id, user_id, category_id, amount, period)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT DO NOTHING
         RETURNING *",
    )
    .bind(Uuid::new_v4())
    .bind(family_id)
    .bind(user_id)
    .bind(req.category_id)
    .bind(req.amount)
    .bind(&req.period)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Validation("该分类的预算已存在".to_string()))?;

    Ok(budget)
}

pub async fn update_budget(
    pool: &PgPool,
    family_id: Uuid,
    budget_id: Uuid,
    req: BudgetRequest,
) -> Result<Budget, AppError> {
    validate_period(&req.period)?;
    validate_budget_category(pool, family_id, req.category_id).await?;
    if !req.amount.is_zero() {
        super::transaction::validate_amount(req.amount)?;
    }

    let budget = sqlx::query_as::<_, Budget>(
        "UPDATE budgets SET amount = $1, period = $2, category_id = $3
         WHERE id = $4 AND family_id = $5
         RETURNING *",
    )
    .bind(req.amount)
    .bind(&req.period)
    .bind(req.category_id)
    .bind(budget_id)
    .bind(family_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| match err {
        sqlx::Error::Database(ref e) if e.is_unique_violation() =>
            AppError::Conflict("该分类在所选周期已有预算".into()),
        _ => err.into(),
    })?
    .ok_or_else(|| AppError::NotFound("Budget not found".to_string()))?;

    Ok(budget)
}

pub async fn delete_budget(
    pool: &PgPool,
    family_id: Uuid,
    budget_id: Uuid,
) -> Result<(), AppError> {
    let result = sqlx::query("DELETE FROM budgets WHERE id = $1 AND family_id = $2")
        .bind(budget_id)
        .bind(family_id)
        .execute(pool)
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("Budget not found".to_string()));
    }
    Ok(())
}

// ── Savings goals ────────────────────────────────────────────────────

pub async fn list_goals(
    pool: &PgPool,
    family_id: Uuid,
) -> Result<Vec<SavingsGoal>, AppError> {
    let goals = sqlx::query_as::<_, SavingsGoal>(
        "SELECT * FROM savings_goals WHERE family_id = $1 ORDER BY created_at",
    )
    .bind(family_id)
    .fetch_all(pool)
    .await?;
    Ok(goals)
}

fn validate_goal(req: &SavingsGoalRequest) -> Result<(), AppError> {
    if req.name.trim().is_empty() {
        return Err(AppError::Validation("目标名称不能为空".to_string()));
    }
    if req.target_amount <= Decimal::ZERO {
        return Err(AppError::Validation("目标金额必须大于 0".to_string()));
    }
    if req.current_amount < Decimal::ZERO {
        return Err(AppError::Validation("已存金额不能为负".to_string()));
    }
    Ok(())
}

pub async fn create_goal(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    req: SavingsGoalRequest,
) -> Result<SavingsGoal, AppError> {
    validate_goal(&req)?;
    let icon = req.icon.filter(|s| !s.is_empty()).unwrap_or_else(|| "🎯".to_string());

    let goal = sqlx::query_as::<_, SavingsGoal>(
        "INSERT INTO savings_goals
            (id, family_id, user_id, name, target_amount, current_amount, deadline, icon)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING *",
    )
    .bind(Uuid::new_v4())
    .bind(family_id)
    .bind(user_id)
    .bind(req.name.trim())
    .bind(req.target_amount)
    .bind(req.current_amount)
    .bind(req.deadline)
    .bind(&icon)
    .fetch_one(pool)
    .await?;
    Ok(goal)
}

pub async fn update_goal(
    pool: &PgPool,
    family_id: Uuid,
    goal_id: Uuid,
    req: SavingsGoalRequest,
) -> Result<SavingsGoal, AppError> {
    validate_goal(&req)?;
    let icon = req.icon.filter(|s| !s.is_empty()).unwrap_or_else(|| "🎯".to_string());

    let goal = sqlx::query_as::<_, SavingsGoal>(
        "UPDATE savings_goals
         SET name = $1, target_amount = $2, current_amount = $3, deadline = $4, icon = $5
         WHERE id = $6 AND family_id = $7
         RETURNING *",
    )
    .bind(req.name.trim())
    .bind(req.target_amount)
    .bind(req.current_amount)
    .bind(req.deadline)
    .bind(&icon)
    .bind(goal_id)
    .bind(family_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Savings goal not found".to_string()))?;
    Ok(goal)
}

pub async fn delete_goal(
    pool: &PgPool,
    family_id: Uuid,
    goal_id: Uuid,
) -> Result<(), AppError> {
    let result = sqlx::query("DELETE FROM savings_goals WHERE id = $1 AND family_id = $2")
        .bind(goal_id)
        .bind(family_id)
        .execute(pool)
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("Savings goal not found".to_string()));
    }
    Ok(())
}
