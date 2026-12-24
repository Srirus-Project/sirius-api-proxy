//! Peer requests, executors and routing targets.

use crate::{
    client::GameClient,
    config::Config,
    node_routing::QueryService,
    tests::support::{access_log_config, config},
};
use serde_json::{json, Value};
use sirius_internal::executor::LocalExecutor;
use sirius_testkit::env::TempEnv;
use std::sync::Arc;

pub(crate) fn peer_request(identity: crate::peer::Identity, operation: Value) -> Value {
    json!({"request_id":uuid::Uuid::new_v4().to_string(),"identity":identity,"operation":operation})
}

/// The peer executor as `server::serve` exposes it: access log inside, `json_client_errors`
/// outside.
pub(crate) fn peer_executor_app(c: Arc<GameClient>, directory: &std::path::Path) -> axum::Router {
    let log =
        crate::access_log::AccessLog::new(access_log_config(directory.join("access.log"))).unwrap();
    crate::error::json_client_errors(log.wrap(crate::peer::router(
        c,
        "/internal/v1/peer",
        "peer".into(),
    )))
}

/// The public reads of a region with this routing. Its own client contacts no game.
pub(crate) fn queries(cfg: Config) -> Arc<QueryService> {
    let local = GameClient::new(cfg.game_settings()).unwrap();
    Arc::new(QueryService::new(local, cfg.runtime_settings().unwrap().routing).unwrap())
}

pub(crate) fn outgoing_peer_request() -> crate::peer::Request {
    serde_json::from_value(peer_request(
        GameClient::new(config().game_settings())
            .unwrap()
            .identity()
            .unwrap(),
        json!({"type":"version"}),
    ))
    .unwrap()
}

pub(crate) fn routing_target(
    name: &str,
    origin: String,
    priority: i32,
) -> crate::node_routing::TargetConfig {
    crate::node_routing::TargetConfig {
        name: name.into(),
        origin,
        priority,
        token_env: TempEnv::new("SIRIUS_ROUTING_TEST", "node-secret").keep(),
        regional_paths: false,
        allow_http: true,
    }
}
