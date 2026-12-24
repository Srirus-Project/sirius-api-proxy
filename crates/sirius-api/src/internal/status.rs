//! What the other nodes and the Master workers of the region last reported. Nothing here waits.
use axum::{extract::State, routing::get, Json, Router};
use serde_json::Value;
use sirius_master_pipeline::hub::PublicationHub;
use sirius_routing::QueryService;
use std::sync::Arc;

pub(super) fn routes(queries: Arc<QueryService>, hub: Arc<PublicationHub>) -> Router {
    let nodes = Router::new()
        .route("/nodes", get(nodes))
        .with_state(queries);
    Router::new()
        .route("/master-data/updater", get(updater))
        .route("/master-data/database", get(database))
        .route("/master-data/git", get(git))
        .with_state(hub)
        .merge(nodes)
}

async fn nodes(State(queries): State<Arc<QueryService>>) -> Json<Value> {
    Json(queries.status())
}
async fn updater(State(hub): State<Arc<PublicationHub>>) -> Json<Value> {
    Json(hub.update_status())
}
async fn database(State(hub): State<Arc<PublicationHub>>) -> Json<Value> {
    Json(hub.database_status())
}
async fn git(State(hub): State<Arc<PublicationHub>>) -> Json<Value> {
    Json(hub.git_status())
}
