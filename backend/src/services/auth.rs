use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use chrono::Utc;
use jsonwebtoken::{encode, EncodingKey, Header};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::errors::AppError;
use crate::middleware::Claims;
use crate::models::{
    AuthResponse, LoginRequest, RegisterRequest, UpdateProfileRequest, User, UserResponse,
};

pub async fn register(
    pool: &PgPool,
    config: &AppConfig,
    req: RegisterRequest,
) -> Result<AuthResponse, AppError> {
    let username = req.username.trim().to_string();
    if username.is_empty() || username.len() > 100 {
        return Err(AppError::Validation("用户名不能为空且不超过100字符".to_string()));
    }
    if req.password.len() < 4 {
        return Err(AppError::Validation("密码至少4个字符".to_string()));
    }

    let existing = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1")
        .bind(&username)
        .fetch_optional(pool)
        .await?;

    if existing.is_some() {
        return Err(AppError::BadRequest("该用户名已被注册".to_string()));
    }

    let password_hash = password_task(move || hash_password(&req.password)).await?;
    let mut tx = pool.begin().await?;
    let user_id = Uuid::new_v4();
    let now = Utc::now();

    sqlx::query(
        "INSERT INTO users (id, email, password_hash, nickname, email_verified, verification_token, created_at, updated_at)
         VALUES ($1, $2, $3, $4, true, NULL, $5, $6)",
    )
    .bind(user_id)
    .bind(&username)
    .bind(&password_hash)
    .bind(&username)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;

    crate::services::family::create_default_family(&mut tx, user_id).await?;

    let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;

    let token = generate_jwt(config, user.id)?;

    tx.commit().await?;
    Ok(AuthResponse {
        token,
        user: UserResponse::from_user(&user),
    })
}

pub async fn login(
    pool: &PgPool,
    config: &AppConfig,
    req: LoginRequest,
) -> Result<AuthResponse, AppError> {
    let username = req.username.trim().to_string();

    let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1")
        .bind(&username)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::Unauthorized("用户名或密码错误".to_string()))?;

    let hash = user.password_hash.clone();
    password_task(move || verify_password(&req.password, &hash)).await?;

    let token = generate_jwt(config, user.id)?;

    Ok(AuthResponse {
        token,
        user: UserResponse::from_user(&user),
    })
}

pub async fn get_me(pool: &PgPool, user_id: Uuid) -> Result<UserResponse, AppError> {
    let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await?;
    Ok(UserResponse::from_user(&user))
}

pub async fn update_profile(
    pool: &PgPool,
    config: &AppConfig,
    user_id: Uuid,
    req: UpdateProfileRequest,
) -> Result<AuthResponse, AppError> {
    let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await?;

    // If changing password, verify current password
    let new_hash = if let Some(new_pw) = req.new_password {
        if new_pw.len() < 4 {
            return Err(AppError::Validation("新密码至少4个字符".to_string()));
        }
        let hash = user.password_hash.clone();
        Some(
            password_task(move || {
                verify_password(req.current_password.as_deref().unwrap_or_default(), &hash)?;
                hash_password(&new_pw)
            })
            .await?,
        )
    } else {
        None
    };

    // If changing username, check uniqueness
    let new_username = if let Some(uname) = &req.username {
        let trimmed = uname.trim().to_string();
        if trimmed.is_empty() || trimmed.len() > 100 {
            return Err(AppError::Validation("用户名不能为空且不超过100字符".to_string()));
        }
        if trimmed != user.email {
            let existing = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1 AND id != $2")
                .bind(&trimmed)
                .bind(user_id)
                .fetch_optional(pool)
                .await?;
            if existing.is_some() {
                return Err(AppError::BadRequest("该用户名已被使用".to_string()));
            }
            Some(trimmed)
        } else {
            None
        }
    } else {
        None
    };

    let has_changes = new_username.is_some() || new_hash.is_some() || req.avatar_url.is_some();

    let now = Utc::now();
    let updated_user = if !has_changes {
        user
    } else {
        let mut sets = Vec::new();
        let mut param_idx = 1u32;

        if new_username.is_some() {
            sets.push(format!("email = ${}, nickname = ${}", param_idx, param_idx + 1));
            param_idx += 2;
        }
        if new_hash.is_some() {
            sets.push(format!("password_hash = ${param_idx}"));
            param_idx += 1;
        }
        if req.avatar_url.is_some() {
            sets.push(format!("avatar_url = ${param_idx}"));
            param_idx += 1;
        }
        sets.push(format!("updated_at = ${param_idx}"));
        param_idx += 1;

        let sql = format!(
            "UPDATE users SET {} WHERE id = ${} RETURNING *",
            sets.join(", "),
            param_idx
        );

        let mut query = sqlx::query_as::<_, User>(&sql);
        if let Some(uname) = &new_username {
            query = query.bind(uname).bind(uname);
        }
        if let Some(hash) = &new_hash {
            query = query.bind(hash);
        }
        if let Some(avatar) = &req.avatar_url {
            query = query.bind(avatar);
        }
        query = query.bind(now).bind(user_id);

        query.fetch_one(pool).await?
    };

    let token = generate_jwt(config, updated_user.id)?;

    Ok(AuthResponse {
        token,
        user: UserResponse::from_user(&updated_user),
    })
}

// Bound Argon2 memory use as well as time spent off the async workers.
async fn password_task<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = SLOTS
        .acquire()
        .await
        .map_err(|_| AppError::Internal("密码服务不可用".into()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        task()
    })
    .await
    .map_err(|_| AppError::Internal("密码处理失败".into()))?
}

fn hash_password(password: &str) -> Result<String, AppError> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(format!("Password hashing failed: {}", e)))
}

fn verify_password(password: &str, hash: &str) -> Result<(), AppError> {
    if hash.is_empty() {
        return Err(AppError::Unauthorized("用户名或密码错误".to_string()));
    }
    let parsed_hash = PasswordHash::new(hash)
        .map_err(|_| AppError::Unauthorized("用户名或密码错误".to_string()))?;
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed_hash)
        .map_err(|_| AppError::Unauthorized("用户名或密码错误".to_string()))
}

pub fn generate_jwt(config: &AppConfig, user_id: Uuid) -> Result<String, AppError> {
    let expiration = Utc::now()
        .checked_add_signed(chrono::Duration::hours(config.jwt_expiry_hours))
        .ok_or_else(|| AppError::Internal("Token expiration overflow".to_string()))?
        .timestamp() as usize;

    let claims = Claims {
        sub: user_id,
        exp: expiration,
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(config.jwt_secret.as_bytes()),
    )
    .map_err(|e| AppError::Internal(format!("JWT creation error: {}", e)))
}
