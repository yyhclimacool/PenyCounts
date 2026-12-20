use crate::models::CreateTransactionRequest;
use crate::{config::AppState, errors::AppError, middleware::AuthUser, services::booking};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use uuid::Uuid;

pub async fn change(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<booking::Change>,
) -> Result<Json<booking::Booking>, AppError> {
    booking::change(&state.pool, &auth, id, req).await.map(Json)
}
pub async fn duplicate(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<CreateTransactionRequest>,
) -> Result<Json<Option<booking::Candidate>>, AppError> {
    let mut conn = state.pool.acquire().await?;
    booking::duplicate(&mut conn, auth.family_id, &req)
        .await
        .map(Json)
}
pub async fn rules(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<booking::Rule>>, AppError> {
    booking::rules(&state.pool, auth.family_id).await.map(Json)
}
pub async fn remember(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<booking::RuleRequest>,
) -> Result<Json<booking::Rule>, AppError> {
    booking::remember(&state.pool, auth.family_id, req)
        .await
        .map(Json)
}
pub async fn forget(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    booking::forget(&state.pool, auth.family_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
