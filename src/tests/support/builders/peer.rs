//! Peer executors and routing targets.

use crate::{client::GameClient, tests::support::access_log_config};
use sirius_testkit::env::TempEnv;
use std::sync::Arc;

/// The peer executor as `server::serve` exposes it: access log inside, `json_client_errors`
/// outside.
pub(crate) fn peer_executor_app(c: Arc<GameClient>, directory: &std::path::Path) -> axum::Router {
    let log =
        crate::access_log::AccessLog::new(access_log_config(directory.join("access.log"))).unwrap();
    crate::error::json_client_errors(log.wrap(sirius_api::peer::router(
        c,
        "/internal/v1/peer",
        "peer".into(),
    )))
}

pub(crate) fn routing_target(
    name: &str,
    origin: String,
    priority: i32,
) -> crate::node_routing::TargetConfig {
    let token_env = TempEnv::new("SIRIUS_ROUTING_TEST", "node-secret").keep();
    sirius_routing::fixtures::target(name, origin, priority, token_env)
}
