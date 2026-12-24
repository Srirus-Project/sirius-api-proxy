//! The protocol bundle that this node uses.
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use sirius_game::GameClient;
use sirius_http::error::ApiError;
use sirius_protocol::{ProtocolStatus, Unknowns};
use std::sync::Arc;

pub(super) fn routes(client: Arc<GameClient>) -> Router {
    Router::new()
        .route("/protocol", get(status))
        .route("/protocol/reload", post(reload))
        .with_state(client)
}

/// The bundle, and what the game has sent since it is active that it does not define.
#[derive(Serialize)]
struct Document {
    #[serde(flatten)]
    status: ProtocolStatus,
    unknown_definitions: Unknowns,
}
async fn document(client: &GameClient, status: ProtocolStatus) -> Json<Document> {
    Json(Document {
        status,
        unknown_definitions: client.unknown_definitions().await,
    })
}
async fn status(State(client): State<Arc<GameClient>>) -> Result<Json<Document>, ApiError> {
    let status = client.protocol_status()?;
    Ok(document(&client, status).await)
}
async fn reload(State(client): State<Arc<GameClient>>) -> Result<Json<Document>, ApiError> {
    let status = client.reload_protocol().await?;
    Ok(document(&client, status).await)
}
