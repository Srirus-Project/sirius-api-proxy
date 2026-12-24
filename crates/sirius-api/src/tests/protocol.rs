//! The document of the protocol bundle.

use super::support::{api_region, body, config, copy_protocol_bundle, fixture, framed, Reply};
use axum::{body::Body, http::Request, Router};
use serde_json::{json, Value};
use sirius_core::rpc::VERSION;
use sirius_testkit::protocol::edit_version_proto;
use tower::ServiceExt;

async fn document(app: &Router, method: &str, path: &str) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", "Bearer internal")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    body(response).await
}

#[tokio::test]
async fn the_protocol_document_names_what_the_active_bundle_lacks() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.game.protocol_directory = directory.path().into();
    let mut newer = Reply::version();
    // Field 2 holds the text SECRET, and there is no other field.
    newer.bytes = framed(b"\x12\x06SECRET\x0a\x01v".to_vec());
    let game = fixture(vec![newer]).await;
    let region = api_region(&game, cfg);
    let app = region.router("api", "internal");
    let before = document(&app, "GET", "/internal/v1/protocol").await;
    assert_eq!(before["unknown_definitions"], json!([]));
    region.state.client.call(VERSION, json!({})).await.unwrap();
    let mut expected = before.clone();
    expected["unknown_definitions"] = json!([{
        "kind": "field",
        "definition": "app.masterdata.VersionResponse",
        "number": 2,
        "wire_type": "length_delimited",
    }]);
    for (method, path) in [
        ("GET", "/internal/v1/protocol"),
        // Nothing has changed on disk.
        ("POST", "/internal/v1/protocol/reload"),
    ] {
        assert_eq!(document(&app, method, path).await, expected);
    }
    let more = "string version = 1;\n  string extra = 2;";
    edit_version_proto(directory.path(), "string version = 1;", more);
    let reloaded = document(&app, "POST", "/internal/v1/protocol/reload").await;
    assert_eq!(reloaded["generation"], 2);
    assert_eq!(reloaded["unknown_definitions"], json!([]));
}
