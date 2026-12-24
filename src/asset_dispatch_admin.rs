//! The administrative routes of the asset dispatcher, over the control of its worker.
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
#[cfg(test)]
pub(crate) use sirius_dispatch::control::{
    channel, handle, DispatchStatus, ObservationStatus, ReconcileStatus,
};
use sirius_dispatch::control::{Control, Error};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    limit: Option<usize>,
    after: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Adoption {
    job_id: String,
}
type Answer = Result<Json<Value>, StatusCode>;

pub fn router(control: Control, prefix: &str, token: String) -> Router {
    Router::new().nest(
        prefix,
        Router::new()
            .route("/status", get(status))
            .route("/entries", get(list))
            .route("/entries/{key}", get(detail))
            .route(
                "/entries/{key}/archive",
                post(archive).layer(axum::extract::DefaultBodyLimit::max(4096)),
            )
            .route(
                "/entries/{key}/adopt",
                post(adopt).layer(axum::extract::DefaultBodyLimit::max(4096)),
            )
            .route_layer(axum::middleware::from_fn_with_state(
                Arc::<str>::from(token),
                crate::api::authorize,
            ))
            .with_state(control),
    )
}
fn refusal(error: Error) -> StatusCode {
    match error {
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Conflict => StatusCode::CONFLICT,
        Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}
/// Always 200 and never queued, see [`Control::status`].
async fn status(State(control): State<Control>) -> impl IntoResponse {
    Json(control.status())
}
async fn list(State(control): State<Control>, Query(page): Query<Page>) -> Answer {
    let page = control.page(page.limit.unwrap_or(50), page.after).await;
    let page = page.map_err(refusal)?;
    let entries = page.entries.iter();
    let entries: Vec<_> = entries
        .map(|(key, entry)| json!({"key":key,"entry":entry}))
        .collect();
    Ok(Json(
        json!({"status":"ready","total":page.total,"entries":entries,"next_after":page.next_after}),
    ))
}
async fn detail(State(control): State<Control>, Path(key): Path<String>) -> Answer {
    let found = control.entry(key.clone()).await.map_err(refusal)?;
    Ok(Json(
        json!({"key":key,"archived":found.archived,"entry":found.entry}),
    ))
}
async fn archive(
    State(control): State<Control>,
    Path(key): Path<String>,
    Json(body): Json<Adoption>,
) -> Answer {
    let entry = control.archive(key.clone(), body.job_id).await;
    let entry = entry.map_err(refusal)?;
    Ok(Json(json!({"key":key,"archived":true,"entry":entry})))
}
async fn adopt(
    State(control): State<Control>,
    Path(key): Path<String>,
    Json(body): Json<Adoption>,
) -> Answer {
    let entry = control.adopt(key.clone(), body.job_id).await;
    let entry = entry.map_err(refusal)?;
    Ok(Json(json!({"key":key,"entry":entry})))
}
