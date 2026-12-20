use sqlx::PgPool;
use uuid::Uuid;

use crate::errors::AppError;
use crate::models::{Category, CategoryWithSubs, CreateCategoryRequest, CreateSubcategoryRequest, Subcategory};

pub async fn get_all_categories_with_subs(pool: &PgPool, family_id: Uuid) -> Result<Vec<CategoryWithSubs>, AppError> {
    let categories = sqlx::query_as::<_, Category>(
        "SELECT * FROM categories WHERE user_id IS NULL OR family_id = $1 ORDER BY type, sort_order, name",
    )
    .bind(family_id)
    .fetch_all(pool)
    .await?;

    let subcategories = sqlx::query_as::<_, Subcategory>(
        "SELECT s.* FROM subcategories s
         INNER JOIN categories c ON s.category_id = c.id
         WHERE (c.user_id IS NULL OR c.family_id = $1)
           AND (s.user_id IS NULL OR s.family_id = $1)
         ORDER BY s.sort_order, s.name",
    )
    .bind(family_id)
    .fetch_all(pool)
    .await?;

    let mut subs_map: std::collections::HashMap<Uuid, Vec<Subcategory>> = std::collections::HashMap::new();
    for sub in subcategories {
        subs_map.entry(sub.category_id).or_default().push(sub);
    }

    let result = categories
        .into_iter()
        .map(|cat| CategoryWithSubs {
            subcategories: subs_map.remove(&cat.id).unwrap_or_default(),
            id: cat.id,
            user_id: cat.user_id,
            family_id: cat.family_id,
            name: cat.name,
            r#type: cat.r#type,
            icon: cat.icon,
            sort_order: cat.sort_order,
        })
        .collect();

    Ok(result)
}

pub async fn get_category(
    pool: &PgPool,
    family_id: Uuid,
    category_id: Uuid,
) -> Result<Category, AppError> {
    let cat = sqlx::query_as::<_, Category>(
        "SELECT * FROM categories WHERE id = $1 AND (user_id IS NULL OR family_id = $2)",
    )
    .bind(category_id)
    .bind(family_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Category not found".to_string()))?;
    Ok(cat)
}

pub async fn create_category(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    req: CreateCategoryRequest,
) -> Result<Category, AppError> {
    if req.name.is_empty() {
        return Err(AppError::Validation(
            "Category name cannot be empty".to_string(),
        ));
    }

    let max_sort: Option<i32> = sqlx::query_scalar(
        "SELECT MAX(sort_order) FROM categories WHERE (user_id IS NULL OR family_id = $1) AND type = $2",
    )
    .bind(family_id)
    .bind(&req.r#type)
    .fetch_one(pool)
    .await?;

    let category = sqlx::query_as::<_, Category>(
        "INSERT INTO categories (id, user_id, family_id, name, type, icon, sort_order)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING *",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(family_id)
    .bind(&req.name)
    .bind(&req.r#type)
    .bind(&req.icon)
    .bind(max_sort.unwrap_or(0) + 1)
    .fetch_one(pool)
    .await?;

    Ok(category)
}

pub async fn update_category(
    pool: &PgPool,
    family_id: Uuid,
    category_id: Uuid,
    req: CreateCategoryRequest,
) -> Result<Category, AppError> {
    let existing = sqlx::query_as::<_, Category>("SELECT * FROM categories WHERE id = $1")
        .bind(category_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Category not found".to_string()))?;

    if existing.user_id.is_none() {
        return Err(AppError::Forbidden(
            "Cannot modify system default categories".to_string(),
        ));
    }

    if existing.family_id != Some(family_id) {
        return Err(AppError::Forbidden(
            "You can only edit your own categories".to_string(),
        ));
    }

    if existing.r#type != req.r#type {
        return Err(AppError::Validation("不能更改分类的收支方向".into()));
    }
    let category = sqlx::query_as::<_, Category>(
        "UPDATE categories SET name = $1, type = $2, icon = $3 WHERE id = $4 RETURNING *",
    )
    .bind(&req.name)
    .bind(&req.r#type)
    .bind(&req.icon)
    .bind(category_id)
    .fetch_one(pool)
    .await?;

    Ok(category)
}

pub async fn delete_category(
    pool: &PgPool,
    family_id: Uuid,
    category_id: Uuid,
) -> Result<(), AppError> {
    let mut tx = pool.begin().await?;
    // Block new FK references while checking for budgets (ON DELETE CASCADE)
    // and ledger entries. A concurrent writer must finish before this check.
    let existing = sqlx::query_as::<_, Category>(
        "SELECT * FROM categories WHERE id = $1 AND family_id = $2 FOR UPDATE",
    )
    .bind(category_id)
    .bind(family_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("未找到可删除的自定义分类".into()))?;
    if existing.user_id.is_none() {
        return Err(AppError::Forbidden("不能删除系统分类".into()));
    }

    let (budgets, entries): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM budgets WHERE category_id = $1),
                (SELECT count(*) FROM transactions WHERE category_id = $1)",
    )
    .bind(category_id)
    .fetch_one(&mut *tx)
    .await?;
    if budgets > 0 || entries > 0 {
        return Err(AppError::Conflict(format!(
            "该分类关联 {budgets} 项预算和 {entries} 笔交易，请先调整关联"
        )));
    }
    sqlx::query("DELETE FROM categories WHERE id = $1")
        .bind(category_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

// ── Subcategories ────────────────────────────────────────────────────

pub async fn get_subcategories(
    pool: &PgPool,
    family_id: Uuid,
    category_id: Uuid,
) -> Result<Vec<Subcategory>, AppError> {
    let subs = sqlx::query_as::<_, Subcategory>(
        "SELECT * FROM subcategories
         WHERE category_id = $1 AND (user_id IS NULL OR family_id = $2)
         ORDER BY sort_order, name",
    )
    .bind(category_id)
    .bind(family_id)
    .fetch_all(pool)
    .await?;

    Ok(subs)
}

pub async fn create_subcategory(
    pool: &PgPool,
    user_id: Uuid,
    family_id: Uuid,
    category_id: Uuid,
    req: CreateSubcategoryRequest,
) -> Result<Subcategory, AppError> {
    if req.name.is_empty() {
        return Err(AppError::Validation(
            "Subcategory name cannot be empty".to_string(),
        ));
    }

    get_category(pool, family_id, category_id).await?;
    let max_sort: Option<i32> = sqlx::query_scalar(
        "SELECT MAX(sort_order) FROM subcategories WHERE category_id = $1 AND (user_id IS NULL OR family_id = $2)",
    )
    .bind(category_id)
    .bind(family_id)
    .fetch_one(pool)
    .await?;

    let sub = sqlx::query_as::<_, Subcategory>(
        "INSERT INTO subcategories (id, category_id, user_id, family_id, name, icon, sort_order)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING *",
    )
    .bind(Uuid::new_v4())
    .bind(category_id)
    .bind(user_id)
    .bind(family_id)
    .bind(&req.name)
    .bind(&req.icon)
    .bind(max_sort.unwrap_or(0) + 1)
    .fetch_one(pool)
    .await?;

    Ok(sub)
}

pub async fn update_subcategory(
    pool: &PgPool,
    family_id: Uuid,
    subcategory_id: Uuid,
    req: CreateSubcategoryRequest,
) -> Result<Subcategory, AppError> {
    let existing =
        sqlx::query_as::<_, Subcategory>("SELECT * FROM subcategories WHERE id = $1")
            .bind(subcategory_id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| AppError::NotFound("Subcategory not found".to_string()))?;

    if existing.user_id.is_none() {
        return Err(AppError::Forbidden(
            "Cannot modify system default subcategories".to_string(),
        ));
    }

    if existing.family_id != Some(family_id) {
        return Err(AppError::Forbidden(
            "You can only edit your own subcategories".to_string(),
        ));
    }

    let sub = sqlx::query_as::<_, Subcategory>(
        "UPDATE subcategories SET name = $1, icon = $2 WHERE id = $3 RETURNING *",
    )
    .bind(&req.name)
    .bind(&req.icon)
    .bind(subcategory_id)
    .fetch_one(pool)
    .await?;

    Ok(sub)
}

pub async fn delete_subcategory(
    pool: &PgPool,
    family_id: Uuid,
    subcategory_id: Uuid,
) -> Result<(), AppError> {
    let existing =
        sqlx::query_as::<_, Subcategory>("SELECT * FROM subcategories WHERE id = $1")
            .bind(subcategory_id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| AppError::NotFound("Subcategory not found".to_string()))?;

    if existing.user_id.is_none() {
        return Err(AppError::Forbidden(
            "Cannot delete system default subcategories".to_string(),
        ));
    }

    if existing.family_id != Some(family_id) {
        return Err(AppError::Forbidden(
            "You can only delete your own subcategories".to_string(),
        ));
    }

    sqlx::query("DELETE FROM subcategories WHERE id = $1")
        .bind(subcategory_id)
        .execute(pool)
        .await
        .map_err(|err| match err {
            sqlx::Error::Database(ref e) if e.is_foreign_key_violation() =>
                AppError::Conflict("该子分类仍有关联交易，请先调整关联".into()),
            _ => err.into(),
        })?;

    Ok(())
}
