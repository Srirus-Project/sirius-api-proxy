//! How an owner of Master data announces a new snapshot to a region that synchronizes from it.
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::{post, MethodRouter},
    Json,
};
use serde_json::{json, Value};
use sirius_http::error::ApiError;
use sirius_internal::hint::UpdateHint;
use sirius_master_pipeline::hub::PublicationHub;
use std::sync::Arc;

pub(super) fn announced(hub: Arc<PublicationHub>) -> MethodRouter {
    post(accept)
        .layer(DefaultBodyLimit::max(4096))
        .with_state(hub)
}

async fn accept(
    State(hub): State<Arc<PublicationHub>>,
    Json(hint): Json<UpdateHint>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    hub.request_sync(&hint)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"status":"accepted"}))))
}
