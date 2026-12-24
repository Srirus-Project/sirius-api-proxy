//! Master routes that the API and the registry must answer alike.

use crate::{
    api,
    tests::support::{
        api_region, body, config, fixture, master_fixture, prepare_registry, registry_fixture,
        registry_scope, standalone_registry_config, unpack_master_bundle, BUNDLE_TEST_LOCK,
    },
};
use hyper::Request;
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn master_history_reports_resource_version() {
    use crate::{master, master_registry as registry};
    use axum::body::{to_bytes, Body};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second =
        master::import_directory_with_resource_version(&input, &output, &decoder, Some("asset-7"))
            .unwrap();
    let page = registry::history_page(&output, registry_scope(), 10, None).unwrap();
    assert_eq!(page.entries[0].snapshot, second.snapshot);
    assert_eq!(page.entries[0].resource_version.as_deref(), Some("asset-7"));
    assert_eq!(page.entries[1].snapshot, first.snapshot);
    assert!(page.entries[1].resource_version.is_none());
    let check = |body: &Value| {
        let entries = body["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["resource_version"], "asset-7");
        // Serialized as an explicit null, like `published_at`.
        assert!(entries[1]
            .as_object()
            .unwrap()
            .get("resource_version")
            .unwrap()
            .is_null());
    };
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(api_region(&f, cfg), "api".into(), "internal".into());
    let response = app
        .oneshot(
            Request::get("/api/v1/master-data/history")
                .header("authorization", "Bearer api")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    check(&body(response).await);
    let registry = prepare_registry(&standalone_registry_config(output.clone()))
        .unwrap()
        .router;
    let response = registry
        .oneshot(
            Request::get("/api/v1/master-data/history")
                .header("authorization", "Bearer owner-read")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(body["backend"], "files");
    check(&body["history"]);
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_bundle_file_http_auth_pinned_hash_conditional_and_corruption() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    use axum::body::{to_bytes, Body};
    let (_root, input, source, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(source.clone());
    let proxy = api::router(api_region(&game, cfg), "owner-read".into(), "admin".into());
    let standalone = prepare_registry(&standalone_registry_config(source.clone()))
        .unwrap()
        .router;
    let doc = crate::master_registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&doc.bytes).unwrap();
    let (mut newer, decoder, _) = master_fixture();
    newer.version = "bundle-newer".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let path = format!(
        "/api/v1/master-data/by-hash/{}/bundle",
        manifest.content_sha256
    );
    for app in [proxy, standalone] {
        assert_eq!(
            app.clone()
                .oneshot(Request::get(&path).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            401
        );
        let request = || {
            Request::get(&path)
                .header("authorization", "Bearer owner-read")
                .body(Body::empty())
                .unwrap()
        };
        let response = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "application/x-tar");
        let etag = response.headers()["etag"].clone();
        let files =
            unpack_master_bundle(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap());
        let packed: Value = serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
        assert_eq!(packed["snapshot"], manifest.snapshot);
        let cached = || {
            Request::get(&path)
                .header("authorization", "Bearer owner-read")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(app.clone().oneshot(cached()).await.unwrap().status(), 304);
        let table = source.join(&manifest.snapshot).join("MasterFixture.json");
        let before = std::fs::read(&table).unwrap();
        std::fs::write(&table, b"{}").unwrap();
        let rejected = app.oneshot(cached()).await.unwrap();
        assert_eq!(rejected.status(), 503);
        assert_eq!(rejected.headers()["content-type"], "application/json");
        std::fs::write(table, before).unwrap();
    }
}
