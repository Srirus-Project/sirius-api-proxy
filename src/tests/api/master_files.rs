//! Master routes backed by the local snapshot store.

use crate::{
    api,
    client::GameClient,
    tests::support::{
        body, client, conditional_get, config, fixture, master_fixture, registry_fixture,
        registry_scope,
    },
};
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Value};
use tower::ServiceExt;

#[tokio::test]
async fn master_http_serves_imported_raw_json_with_version_without_game_calls() {
    let (manifest, decoder, data) = master_fixture();
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    let output = root.path().join("output");
    std::fs::create_dir(&input).unwrap();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.join("MasterFixture.bin"), data).unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let f = fixture(vec![]).await;
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    for (path, token, status) in [
        ("/api/v1/master-data", "internal", 401),
        ("/api/other/master", "api", 404),
        ("/api/v1/master-data/tables/MasterMissing", "api", 404),
        ("/api/v1/master-data", "api", 200),
        ("/api/v1/master-data/tables/MasterFixture", "api", 200),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 200 {
            assert_eq!(response.headers()["x-master-version"], "fixture-v1");
            assert_eq!(response.headers()["cache-control"], "private, no-cache");
            let etag = response.headers()["etag"].to_str().unwrap().to_owned();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                etag,
                format!("\"{}\"", crate::master_registry::digest(&bytes))
            );
            if path.ends_with("MasterFixture") {
                assert_eq!(
                    bytes.as_ref(),
                    include_bytes!("../../../tests/fixtures/master-synthetic.json")
                );
            } else {
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap()["tables"],
                    json!(["MasterFixture"])
                );
            }
        }
    }
    std::fs::write(output.join("CURRENT"), "../escape").unwrap();
    assert!(crate::master::read_current(&output, None).is_err());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/master-data")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_registry_http_auth_conditional_reads_and_pinned_bytes_work_without_game_calls() {
    let (_root, _input, output, receipt) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let get = |path: &str, token: &str, etag: Option<&str>| {
        let mut request = Request::get(path).header("authorization", format!("Bearer {token}"));
        if let Some(etag) = etag {
            request = request.header("if-none-match", etag);
        }
        request.body(axum::body::Body::empty()).unwrap()
    };
    let path = "/api/v1/master-data/manifest";
    assert_eq!(
        app.clone()
            .oneshot(get(path, "internal", None))
            .await
            .unwrap()
            .status(),
        401
    );
    let response = app.clone().oneshot(get(path, "api", None)).await.unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let manifest = body(response).await;
    assert_eq!(manifest["scope"]["region"], "jp");
    let response = app
        .clone()
        .oneshot(get(path, "api", Some(&etag)))
        .await
        .unwrap();
    assert_eq!(response.status(), 304);
    assert!(response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    let blob = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        receipt.snapshot,
        manifest["files"][0]["sha256"].as_str().unwrap()
    );
    let response = app.clone().oneshot(get(&blob, "api", None)).await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    std::fs::write(
        output.join(&receipt.snapshot).join("MasterFixture.json"),
        b"[]",
    )
    .unwrap();
    assert_eq!(
        app.oneshot(get(&blob, "api", None)).await.unwrap().status(),
        503
    );
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_current_reads_revalidate_with_content_etag() {
    let (_root, _input, output, _) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let (status, _, manifest) =
        conditional_get(&app, "/api/v1/master-data/manifest", "api", None).await;
    assert_eq!(status, 200);
    let manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let table = "/api/v1/master-data/tables/MasterFixture";
    let (status, headers, bytes) = conditional_get(&app, table, "api", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        bytes,
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    // The current table ETag equals the pinned table ETag for the same content.
    assert_eq!(
        headers["etag"],
        format!("\"{}\"", manifest["files"][0]["sha256"].as_str().unwrap())
    );
    for path in [table, "/api/v1/master-data"] {
        let (status, headers, bytes) = conditional_get(&app, path, "api", None).await;
        assert_eq!(status, 200);
        let etag = headers["etag"].to_str().unwrap().to_owned();
        assert_eq!(
            etag,
            format!("\"{}\"", crate::master_registry::digest(&bytes))
        );
        for condition in [
            etag.clone(),
            format!("W/{etag}"),
            format!("\"x\", W/{etag}"),
            "*".into(),
        ] {
            let (status, headers, bytes) =
                conditional_get(&app, path, "api", Some(&condition)).await;
            assert_eq!(status, 304, "{path} {condition}");
            assert!(bytes.is_empty());
            assert_eq!(headers["etag"], etag.as_str());
            assert_eq!(headers["x-master-version"], "fixture-v1");
            assert_eq!(headers["cache-control"], "private, no-cache");
            assert_eq!(headers["content-type"], "application/json");
        }
        let (status, _, full) = conditional_get(&app, path, "api", Some("\"0000\"")).await;
        assert_eq!(status, 200);
        assert_eq!(full, bytes);
    }
    // Table lookup and authorization run before any conditional evaluation.
    let missing = "/api/v1/master-data/tables/MasterMissing";
    assert_eq!(
        conditional_get(&app, missing, "api", Some("*")).await.0,
        404
    );
    assert_eq!(
        conditional_get(&app, table, "internal", Some("*")).await.0,
        401
    );
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_current_conditional_read_never_hides_corruption() {
    use crate::master;
    let (_root, _input, output, receipt) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let table = "/api/v1/master-data/tables/MasterFixture";
    let status_path = "/api/v1/master-data";
    let (_, headers, _) = conditional_get(&app, table, "api", None).await;
    let etag = headers["etag"].to_str().unwrap().to_owned();
    let (_, headers, _) = conditional_get(&app, status_path, "api", None).await;
    let status_etag = headers["etag"].to_str().unwrap().to_owned();
    std::fs::write(
        output.join(&receipt.snapshot).join("MasterFixture.json"),
        b"[]",
    )
    .unwrap();
    assert!(matches!(
        master::read_current(&output, Some("MasterFixture")),
        Err(master::MasterError::Integrity)
    ));
    for condition in [etag.as_str(), "*"] {
        let (status, headers, bytes) = conditional_get(&app, table, "api", Some(condition)).await;
        assert_eq!(status, 503, "{condition}");
        assert!(headers.get("etag").is_none());
        let error: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(error["code"], "master_unavailable");
    }
    // The status document reads no table and still revalidates normally.
    assert_eq!(
        conditional_get(&app, status_path, "api", Some(&status_etag))
            .await
            .0,
        304
    );
    assert_eq!(conditional_get(&app, status_path, "api", None).await.0, 200);
}

#[tokio::test]
async fn master_current_etag_on_legacy_snapshot() {
    let (_root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let table = "/api/v1/master-data/tables/MasterFixture";
    let (status, headers, bytes) = conditional_get(&app, table, "api", None).await;
    assert_eq!(status, 200);
    let etag = headers["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        etag,
        format!("\"{}\"", crate::master_registry::digest(&bytes))
    );
    assert_eq!(
        conditional_get(&app, table, "api", Some(&etag)).await.0,
        304
    );
    // Without an index the ETag follows whatever bytes are read.
    std::fs::write(snapshot.join("MasterFixture.json"), b"[{\"id\":2}]").unwrap();
    let (status, headers, bytes) = conditional_get(&app, table, "api", Some(&etag)).await;
    assert_eq!(status, 200);
    assert_eq!(bytes, b"[{\"id\":2}]");
    assert_eq!(
        headers["etag"],
        format!("\"{}\"", crate::master_registry::digest(b"[{\"id\":2}]"))
    );
    assert_ne!(headers["etag"], etag.as_str());
    assert!(!snapshot.join("tables.json").exists());
}

#[tokio::test]
async fn master_current_etag_follows_current_switch() {
    let (_root, input, output, first) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let table = "/api/v1/master-data/tables/MasterFixture";
    let status_path = "/api/v1/master-data";
    let (_, headers, _) = conditional_get(&app, table, "api", None).await;
    let table_etag = headers["etag"].to_str().unwrap().to_owned();
    let (_, headers, _) = conditional_get(&app, status_path, "api", None).await;
    let status_etag = headers["etag"].to_str().unwrap().to_owned();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "fixture-v2".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let second = crate::master::import_directory(&input, &output, &decoder).unwrap();
    assert_ne!(first.snapshot, second.snapshot);
    // Identical table bytes stay valid, and the 304 carries the new version.
    let (status, headers, _) = conditional_get(&app, table, "api", Some(&table_etag)).await;
    assert_eq!(status, 304);
    assert_eq!(headers["x-master-version"], "fixture-v2");
    assert_eq!(headers["etag"], table_etag.as_str());
    // The status document names the snapshot, so its validator changes.
    let (status, headers, bytes) =
        conditional_get(&app, status_path, "api", Some(&status_etag)).await;
    assert_eq!(status, 200);
    assert_ne!(headers["etag"], status_etag.as_str());
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["version"],
        "fixture-v2"
    );
    // A cross-region snapshot or an invalid pointer is unavailable, never unchanged.
    let receipt_path = output.join(&second.snapshot).join("receipt.json");
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    receipt["region"] = json!("hk");
    std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    for path in [table, status_path] {
        for condition in [table_etag.as_str(), status_etag.as_str(), "*"] {
            assert_eq!(
                conditional_get(&app, path, "api", Some(condition)).await.0,
                503,
                "{path} {condition}"
            );
        }
    }
    std::fs::write(output.join("CURRENT"), "../escape").unwrap();
    for path in [table, status_path] {
        assert_eq!(
            conditional_get(&app, path, "api", Some("*")).await.0,
            503,
            "{path}"
        );
    }
}

#[tokio::test]
async fn master_content_hash_lookup_is_committed_scoped_and_conditionally_cached() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let initial = registry::manifest(&output, None, registry_scope()).unwrap();
    let initial_value: registry::PublishedManifest =
        serde_json::from_slice(&initial.bytes).unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "second-content".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &output, &decoder).unwrap();
    let latest = master::import_directory(&input, &output, &decoder).unwrap();
    let latest_doc = registry::manifest(&output, None, registry_scope()).unwrap();
    let latest_value: registry::PublishedManifest =
        serde_json::from_slice(&latest_doc.bytes).unwrap();
    let old = registry::manifest_by_hash(&output, registry_scope(), &initial_value.content_sha256)
        .unwrap();
    let old_value: registry::PublishedManifest = serde_json::from_slice(&old.bytes).unwrap();
    assert_eq!(old_value.snapshot, first.snapshot);
    let found = registry::manifest_by_hash(&output, registry_scope(), &latest_value.content_sha256)
        .unwrap();
    assert_eq!(found.bytes, latest_doc.bytes);
    // A fully staged snapshot not in CURRENT's predecessor chain is not published.
    manifest.version = "orphan-content".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &output, &decoder).unwrap();
    let orphan: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    std::fs::write(output.join("CURRENT"), &latest.snapshot).unwrap();
    assert!(matches!(
        registry::manifest_by_hash(&output, registry_scope(), &orphan.content_sha256),
        Err(master::MasterError::NotFound)
    ));
    let mut other_scope = registry_scope();
    other_scope.environment = "review".into();
    assert!(matches!(
        registry::manifest_by_hash(&output, other_scope, &initial_value.content_sha256),
        Err(master::MasterError::NotFound)
    ));
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(
        GameClient::new(cfg).unwrap(),
        "api".into(),
        "internal".into(),
    );
    let get = |hash: &str, token: &str, etag: Option<&str>| {
        let mut request = Request::get(format!("/api/v1/master-data/by-hash/{hash}/manifest"))
            .header("authorization", format!("Bearer {token}"));
        if let Some(etag) = etag {
            request = request.header("if-none-match", etag);
        }
        request.body(axum::body::Body::empty()).unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get(&initial_value.content_sha256, "internal", None))
            .await
            .unwrap()
            .status(),
        401
    );
    for bad in ["bad".to_owned(), "A".repeat(64), "g".repeat(64)] {
        assert_eq!(
            app.clone()
                .oneshot(get(&bad, "api", None))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        app.clone()
            .oneshot(get(&orphan.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        404
    );
    let response = app
        .clone()
        .oneshot(get(&initial_value.content_sha256, "api", None))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "private, no-cache");
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), initial.bytes);
    let response = app
        .clone()
        .oneshot(get(&initial_value.content_sha256, "api", Some(&etag)))
        .await
        .unwrap();
    assert_eq!(response.status(), 304);
    assert!(response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    // Legacy boundaries are explicit: do not discover older directories by scanning disk.
    std::fs::remove_file(output.join(&latest.snapshot).join("publication.json")).unwrap();
    assert_eq!(
        app.clone()
            .oneshot(get(&initial_value.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        app.clone()
            .oneshot(get(&latest_value.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        200
    );
    // Corrupt existing history fails rather than bypassing the history boundary.
    std::fs::write(
        output.join(&latest.snapshot).join("publication.json"),
        b"invalid",
    )
    .unwrap();
    assert_eq!(
        app.oneshot(get(&latest_value.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        503
    );
}
