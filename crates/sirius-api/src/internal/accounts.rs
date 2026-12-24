//! The configured accounts: their state, and what the game tells about them.
use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sirius_core::rpc::{PLAYER_DATA, WHOAMI};
use sirius_game::GameClient;
use sirius_http::error::ApiError;
use std::sync::Arc;

pub(super) fn routes(client: Arc<GameClient>) -> Router {
    Router::new()
        .route("/account", get(account))
        .route("/account/player-data", get(player_data))
        .route("/accounts", get(accounts))
        .route("/accounts/reload", post(reload_accounts))
        .route("/accounts/{name}/identity", get(named_account))
        .route("/accounts/{name}/player-data", get(named_player_data))
        .with_state(client)
}

async fn account(State(client): State<Arc<GameClient>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.call(WHOAMI, json!({})).await?))
}
async fn player_data(State(client): State<Arc<GameClient>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.call(PLAYER_DATA, json!({})).await?))
}
async fn accounts(State(client): State<Arc<GameClient>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.account_status()?))
}
async fn reload_accounts(State(client): State<Arc<GameClient>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.reload_accounts().await?))
}
async fn named_account(
    State(client): State<Arc<GameClient>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.call_account(&name, WHOAMI).await?))
}
async fn named_player_data(
    State(client): State<Arc<GameClient>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(client.call_account(&name, PLAYER_DATA).await?))
}
