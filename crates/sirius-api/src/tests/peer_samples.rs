//! A running executor answers the recorded requests with the recorded bytes.

use super::support::{client, config};
use crate::peer;
use axum::{body::Body, http::Request as HttpRequest};
use sirius_internal::peer::{Outcome, Reply, Request};
use sirius_testkit::{
    contracts::{round_trip, samples},
    game_server::{fixture, Reply as GameReply},
};
use tower::ServiceExt;

/// Sends the exact bytes of a request to an executor of `client_version`.
async fn execute(client_version: &str, request: &str, game: Vec<GameReply>) -> String {
    let game = fixture(game).await;
    let mut cfg = config();
    cfg.game.client_version = client_version.into();
    let app = peer::router(client(&game, cfg), "/internal/v1/peer", "peer".into());
    let request = HttpRequest::post("/internal/v1/peer/query")
        .header("authorization", "Bearer peer")
        .header("content-type", "application/json")
        .body(Body::from(request.to_owned()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = axum::body::to_bytes(response.into_body(), 65_536)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}
/// The recorded request of an operation, under the id and identity of a recorded reply.
fn request_for(reply: &str, operation: &str) -> String {
    let reply: Reply = serde_json::from_str(reply).unwrap();
    let marker = format!(r#""type":"{operation}""#);
    let sample = samples("peer/requests.jsonl")
        .into_iter()
        .find(|sample| sample.contains(&marker))
        .unwrap();
    let mut request: Request = serde_json::from_str(&sample).unwrap();
    request.request_id = reply.request_id;
    request.identity = reply.identity;
    serde_json::to_string(&request).unwrap()
}
fn recorded_reply(outcome: &str) -> String {
    let marker = format!(r#""type":"{outcome}""#);
    samples("peer/replies.jsonl")
        .into_iter()
        .find(|sample| sample.contains(&marker))
        .unwrap()
}

/// The recorded identity is the one a default JP service has today: contract version 1 and the
/// fingerprint of the default bundle.
#[tokio::test]
async fn executor_answers_the_recorded_requests_with_the_recorded_bytes() {
    let mismatch = recorded_reply("identity_mismatch");
    let request = request_for(&mismatch, "version");
    assert_eq!(execute("9.9.9", &request, vec![]).await, mismatch);

    // JP has no server list, which is refused before any game contact.
    let unsupported = recorded_reply("unsupported_operation");
    let request = request_for(&unsupported, "servers");
    assert_eq!(execute("1.0.3", &request, vec![]).await, unsupported);

    let request = samples("peer/requests.jsonl").remove(0);
    let answer = execute("1.0.3", &request, vec![GameReply::version()]).await;
    let reply: Reply = round_trip(&answer);
    assert!(matches!(reply.outcome, Outcome::Success { .. }));
    assert_eq!(reply.observation.grpc_status, Some(0));
}
