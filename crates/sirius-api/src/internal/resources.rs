//! The resources that the game has now, for the services that fetch them.
use axum::{
    extract::State,
    routing::{get, MethodRouter},
    Json,
};
use serde_json::Value;
use sirius_game::GameClient;
use sirius_http::error::ApiError;
use std::sync::Arc;

pub(super) fn snapshot(client: Arc<GameClient>) -> MethodRouter {
    get(current).with_state(client)
}

async fn current(State(client): State<Arc<GameClient>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.snapshot().await?))
}
