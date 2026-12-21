use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    errors::AppError,
    middleware::AuthUser,
    models::{CreateMcpToken, IssuedMcpToken, McpTokenInfo},
};

const PREFIX: &str = "pc_mcp_";

#[derive(Clone, sqlx::FromRow)]
pub struct Access {
    pub id: Uuid,
    pub user_id: Uuid,
    pub family_id: Uuid,
    pub family_name: String,
    pub can_create: bool,
    pub can_manage: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    Read,
    Create,
    Manage,
}

impl Access {
    pub fn scope(&self) -> Scope {
        if self.can_manage {
            Scope::Manage
        } else if self.can_create {
            Scope::Create
        } else {
            Scope::Read
        }
    }
}

pub async fn issue(
    pool: &PgPool,
    auth: &AuthUser,
    req: CreateMcpToken,
) -> Result<IssuedMcpToken, AppError> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(AppError::Validation("令牌名称须为 1 至 60 个字符".into()));
    }
    let mut bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| AppError::Internal("无法生成令牌".into()))?;
    let token = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    let info = sqlx::query_as(
        "INSERT INTO mcp_tokens (user_id, family_id, name, token_hash, can_create, can_manage)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, name, can_create, can_manage, created_at, expires_at",
    )
    .bind(auth.user_id)
    .bind(auth.family_id)
    .bind(name)
    .bind(Sha256::digest(token.as_bytes()).as_slice())
    .bind(req.can_create || req.can_manage)
    .bind(req.can_manage)
    .fetch_one(pool)
    .await?;
    Ok(IssuedMcpToken { info, token })
}

pub async fn list(pool: &PgPool, auth: &AuthUser) -> Result<Vec<McpTokenInfo>, AppError> {
    Ok(sqlx::query_as(
        "SELECT id, name, can_create, can_manage, created_at, expires_at FROM mcp_tokens
         WHERE user_id=$1 AND family_id=$2 AND expires_at > now() ORDER BY created_at DESC",
    )
    .bind(auth.user_id)
    .bind(auth.family_id)
    .fetch_all(pool)
    .await?)
}

pub async fn revoke(pool: &PgPool, auth: &AuthUser, id: Uuid) -> Result<(), AppError> {
    let deleted = sqlx::query("DELETE FROM mcp_tokens WHERE id=$1 AND user_id=$2 AND family_id=$3")
        .bind(id)
        .bind(auth.user_id)
        .bind(auth.family_id)
        .execute(pool)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("未找到该令牌".into()));
    }
    Ok(())
}

// Intentionally independent of the web JWT and the user's current default family.
pub async fn authenticate(pool: &PgPool, token: &str) -> Result<Option<Access>, AppError> {
    if !token.starts_with(PREFIX) || token.len() != PREFIX.len() + 43 {
        return Ok(None);
    }
    Ok(sqlx::query_as(
        "SELECT t.id, t.user_id, t.family_id, f.name AS family_name, t.can_create, t.can_manage
         FROM mcp_tokens t JOIN families f ON f.id=t.family_id
         WHERE t.token_hash=$1 AND t.expires_at > now()",
    )
    .bind(Sha256::digest(token.as_bytes()).as_slice())
    .fetch_optional(pool)
    .await?)
}
