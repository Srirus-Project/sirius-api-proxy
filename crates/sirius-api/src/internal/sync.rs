//! How an owner of Master data announces a new snapshot to a region that synchronizes from it.
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use sirius_http::error::ApiError;
use sirius_internal::hint::UpdateHint;
use sirius_master_pipeline::hub::PublicationHub;
use std::sync::Arc;

pub(super) fn routes(hub: Arc<PublicationHub>) -> Router {
    Router::new()
        .route(
            "/master-data/sync",
            post(announced).layer(DefaultBodyLimit::max(4096)),
        )
        .with_state(hub)
}

async fn announced(
    State(hub): State<Arc<PublicationHub>>,
    Json(hint): Json<UpdateHint>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    hub.request_sync(&hint)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"status":"accepted"}))))
}
