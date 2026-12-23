//! Peer requests, executors and routing targets.

use crate::{
    client::GameClient,
    tests::support::{access_log_config, config, peer_http_server},
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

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

pub(crate) fn outgoing_peer_request() -> crate::peer::Request {
    serde_json::from_value(peer_request(
        GameClient::new(config()).unwrap().peer_identity().unwrap(),
        json!({"type":"version"}),
    ))
    .unwrap()
}

pub(crate) fn routing_target(
    name: &str,
    origin: String,
    priority: i32,
) -> crate::node_routing::TargetConfig {
    let token_env = format!("SIRIUS_ROUTING_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "node-secret");
    crate::node_routing::TargetConfig {
        name: name.into(),
        origin,
        priority,
        token_env,
        regional_paths: false,
        allow_http: true,
    }
}

pub(crate) async fn routing_mock(
    name: &'static str,
    mode: Arc<std::sync::atomic::AtomicUsize>,
    seen: Arc<std::sync::atomic::AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::sync::atomic::Ordering;
    peer_http_server(axum::Router::new().route("/internal/v1/peer/query",axum::routing::post(move |axum::Json(request):axum::Json<Value>| {
        let mode=mode.clone();let seen=seen.clone();async move {
            seen.fetch_add(1,Ordering::Relaxed);let mode=mode.load(Ordering::Relaxed);
            if mode==4 {tokio::time::sleep(Duration::from_millis(150)).await;}
            let outcome=match mode {
                1=>json!({"status":"failure","kind":{"type":"transport"}}),
                2=>json!({"status":"failure","kind":{"type":"game","grpc_status":14}}),
                3=>json!({"status":"failure","kind":{"type":"identity_mismatch"}}),
                5=>json!({"status":"failure","kind":{"type":"not_found"}}),
                _=>json!({"status":"success","data":{"node":name,"myRank":99,"myScore":88}}),
            };
            axum::Json(json!({"request_id":request["request_id"],"identity":request["identity"],"observation":crate::client::Observation::default(),"outcome":outcome}))
        }
    }))).await
}
