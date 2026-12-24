//! The resources that the game has now, for the services that fetch them.
use axum::{extract::State, routing::get, Json, Router};
use serde_json::Value;
use sirius_game::GameClient;
use sirius_http::error::ApiError;
use std::sync::Arc;

pub(super) fn routes(client: Arc<GameClient>) -> Router {
    Router::new()
        .route("/resources/snapshot", get(snapshot))
        .with_state(client)
}

async fn snapshot(State(client): State<Arc<GameClient>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.snapshot().await?))
}
