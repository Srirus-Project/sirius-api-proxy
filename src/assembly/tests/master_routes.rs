//! Master routes that the API and the registry must answer alike.

use crate::{
    assembly::{fixtures::api_region, prepare_registry},
    config::fixtures::{config, standalone_registry_config},
};
use hyper::Request;
use serde_json::Value;
use sirius_master::{
    fixtures::{
        import_directory, import_directory_with_resource_version, master_fixture, registry_fixture,
        registry_scope,
    },
    published::{self, PublishedManifest},
};
use sirius_testkit::{
    game_server::fixture,
    http::{body, unpack_master_bundle},
    locks::BUNDLE_TEST_LOCK,
};
use tower::ServiceExt;

#[tokio::test]
async fn master_history_reports_resource_version() {
    use axum::body::{to_bytes, Body};
    use sirius_master::history;
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second =
        import_directory_with_resource_version(&input, &output, &decoder, Some("asset-7")).unwrap();
    let page = history::history_page(&output, registry_scope(), 10, None).unwrap();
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
    let app = api_region(&f, cfg).router("api", "internal");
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
    let proxy = api_region(&game, cfg).router("owner-read", "admin");
    let standalone = prepare_registry(&standalone_registry_config(source.clone()))
        .unwrap()
        .router;
    let doc = published::manifest(&source, None, registry_scope()).unwrap();
    let manifest: PublishedManifest = serde_json::from_slice(&doc.bytes).unwrap();
    let (mut newer, decoder, _) = master_fixture();
    newer.version = "bundle-newer".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    import_directory(&input, &source, &decoder).unwrap();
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
