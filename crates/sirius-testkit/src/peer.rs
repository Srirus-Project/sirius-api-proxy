//! Another node of this service: its answers, and requests as it sends them.

use crate::http::peer_http_server;
use axum::{routing::post, Json, Router};
use hyper::Request;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::task::JoinHandle;
use tower::ServiceExt;

/// What another node sends to the node with this identity.
pub fn peer_request(identity: impl Serialize, operation: Value) -> Value {
    json!({"request_id":uuid::Uuid::new_v4().to_string(),"identity":identity,"operation":operation})
}
pub async fn peer_send(app: axum::Router, token: &str, payload: Value) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/internal/v1/peer/query")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&payload).unwrap(),
            ))
            .unwrap(),
    )
    .await
    .unwrap()
}

/// A node that answers every query and counts it in `seen`. `mode` can change while it runs: 1 to 3
/// and 5 name the failures below, 4 answers late, everything else answers at once.
pub async fn routing_mock(
    name: &'static str,
    mode: Arc<AtomicUsize>,
    seen: Arc<AtomicUsize>,
) -> (String, JoinHandle<()>) {
    let query = move |Json(request): Json<Value>| async move {
        seen.fetch_add(1, Ordering::Relaxed);
        let mode = mode.load(Ordering::Relaxed);
        if mode == 4 {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let outcome = match mode {
            1 => json!({"status":"failure","kind":{"type":"transport"}}),
            2 => json!({"status":"failure","kind":{"type":"game","grpc_status":14}}),
            3 => json!({"status":"failure","kind":{"type":"identity_mismatch"}}),
            5 => json!({"status":"failure","kind":{"type":"not_found"}}),
            _ => json!({"status":"success","data":{"node":name,"myRank":99,"myScore":88}}),
        };
        Json(json!({
            "request_id": request["request_id"],
            "identity": request["identity"],
            "observation": {
                "observed_at": null, "grpc_status": null, "application_code": null,
                "server_time": null, "maintenance": false, "master_version": null,
                "resource_version": null,
            },
            "outcome": outcome,
        }))
    };
    peer_http_server(Router::new().route("/internal/v1/peer/query", post(query))).await
}
