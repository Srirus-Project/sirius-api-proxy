//! The protocol bundle that this node uses.
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use sirius_game::GameClient;
use sirius_http::error::ApiError;
use sirius_protocol::ProtocolStatus;
use std::sync::Arc;

pub(super) fn routes(client: Arc<GameClient>) -> Router {
    Router::new()
        .route("/protocol", get(status))
        .route("/protocol/reload", post(reload))
        .with_state(client)
}

async fn status(State(client): State<Arc<GameClient>>) -> Result<Json<ProtocolStatus>, ApiError> {
    Ok(Json(client.protocol_status()?))
}
async fn reload(State(client): State<Arc<GameClient>>) -> Result<Json<ProtocolStatus>, ApiError> {
    Ok(Json(client.reload_protocol().await?))
}
