//! Servers, announcements and players.
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_http::error::ApiError;
use sirius_internal::peer::Operation;
use sirius_routing::QueryService;
use std::sync::Arc;

pub(super) fn routes(queries: Arc<QueryService>) -> Router {
    Router::new()
        .route("/servers", get(servers))
        .route("/announcements", get(announcements))
        .route("/announcements/{id}", get(announcement))
        .route("/players/by-profile-id/{profile_id}", get(profile))
        .with_state(queries)
}

async fn servers(State(queries): State<Arc<QueryService>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(queries.call(Operation::Servers {}).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    #[serde(default)]
    tab: i32,
}
async fn announcements(
    State(queries): State<Arc<QueryService>>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(0..=2).contains(&q.tab) {
        return Err(AppError::InvalidRequest.into());
    }
    let operation = Operation::Announcements { tab: q.tab };
    Ok(Json(queries.call(operation).await?))
}
async fn announcement(
    State(queries): State<Arc<QueryService>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(queries.call(Operation::Announcement { id }).await?))
}
async fn profile(
    State(queries): State<Arc<QueryService>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    let operation = Operation::Profile { profile_id: id };
    Ok(Json(queries.call(operation).await?))
}
