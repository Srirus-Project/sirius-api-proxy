//! The routes for operators and for the service that the owner reads from, behind the token of the
//! owner. A registry without an owner has none of them.
use crate::owner::Owner;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    middleware,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sirius_core::error::AppError;
use sirius_http::{bearer, error::ApiError};
use sirius_internal::hint::UpdateHint;
use sirius_master_pipeline::status::StatusDocument;
use std::sync::Arc;

/// `notices` is the status of the notifier, if there is one.
pub(crate) fn router(
    owner: Arc<Owner>,
    notices: Option<Arc<StatusDocument>>,
    token: String,
) -> Router {
    let notices = Router::new()
        .route("/master-data/notifications", get(notification_status))
        .with_state(notices);
    Router::new()
        .route("/master-data/updater", get(owner_status))
        .route("/master-data/refresh", post(owner_refresh))
        .route("/master-data/publish", post(owner_publish))
        .route(
            "/master-data/sync",
            post(owner_hint).layer(DefaultBodyLimit::max(4096)),
        )
        .with_state(owner)
        .merge(notices)
        .route_layer(middleware::from_fn_with_state(
            Arc::<str>::from(token),
            bearer::authorize,
        ))
}

type Accepted = (StatusCode, Json<Value>);
/// The owner does it later; its status tells how it went.
fn accepted() -> Accepted {
    (StatusCode::ACCEPTED, Json(json!({"status":"accepted"})))
}

async fn owner_status(State(owner): State<Arc<Owner>>) -> Json<Value> {
    Json(owner.status())
}
async fn owner_refresh(State(owner): State<Arc<Owner>>) -> Result<Accepted, ApiError> {
    if !owner.has_source() {
        return Err(AppError::NotFound.into());
    }
    owner.refresh();
    Ok(accepted())
}
async fn owner_hint(
    State(owner): State<Arc<Owner>>,
    Json(hint): Json<UpdateHint>,
) -> Result<Accepted, ApiError> {
    owner.hint(&hint)?;
    Ok(accepted())
}
async fn owner_publish(State(owner): State<Arc<Owner>>) -> Accepted {
    owner.publish_local();
    accepted()
}
async fn notification_status(
    State(notices): State<Option<Arc<StatusDocument>>>,
) -> Result<Json<Value>, ApiError> {
    let status = notices.ok_or(AppError::NotFound)?;
    Ok(Json(status.get()))
}
