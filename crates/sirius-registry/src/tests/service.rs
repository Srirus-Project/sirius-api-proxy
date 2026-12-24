//! Routes, admission and bundles of both backends.

use super::support::{
    prepare_registry, prepare_registry_with, standalone_registry_config, test_database,
};
use crate::Backend;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::Value;
use sirius_core::digest::digest;
use sirius_master::{
    fixtures::{master_fixture, registry_fixture, registry_scope},
    import::import_directory,
    published::{self, PublishedManifest},
};
use sirius_master_db as db;
use sirius_testkit::{
    http::{conditional_get, get_json, table_admission_get, unpack_master_bundle},
    locks::{BUNDLE_TEST_LOCK, POSTGRES_TEST_LOCK},
};
use std::time::Duration;
use tower::ServiceExt;

#[tokio::test]
async fn registry_service_table_admission() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    let (_root, _input, source, _) = registry_fixture();
    let gate = sirius_master::admission::Gate::new(1, Duration::from_millis(50));
    let cfg = standalone_registry_config(source.clone());
    let app = prepare_registry_with(&cfg, gate.clone()).unwrap().router;
    let manifest: PublishedManifest = serde_json::from_slice(
        &published::manifest(&source, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let table = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        manifest.snapshot, manifest.files[0].sha256
    );
    let token = "owner-read";
    let held = app
        .clone()
        .oneshot(table_admission_get(&table, token, None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    let etag = held.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(gate.available(), 0);
    let (status, _, bytes) = conditional_get(&app, &table, token, None).await;
    assert_eq!(status, 503);
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["code"], "master_unavailable");
    // Malformed requests are rejected before they could queue.
    let malformed = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/zz",
        manifest.snapshot
    );
    let started = std::time::Instant::now();
    assert_eq!(conditional_get(&app, &malformed, token, None).await.0, 400);
    assert!(started.elapsed() < Duration::from_millis(50));
    let by_hash = format!(
        "/api/v1/master-data/by-hash/{}/manifest",
        manifest.content_sha256
    );
    let snapshot = format!(
        "/api/v1/master-data/snapshots/{}/manifest",
        manifest.snapshot
    );
    for path in [
        "/api/v1/master-data/manifest",
        "/api/v1/master-data/history",
        by_hash.as_str(),
        snapshot.as_str(),
        // Bundle table loads stay under the bundle gate only.
        "/api/v1/master-data/bundle",
    ] {
        assert_eq!(
            conditional_get(&app, path, token, None).await.0,
            200,
            "{path}"
        );
    }
    let bytes = held.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        bytes.as_ref(),
        include_bytes!("../../../../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(gate.available(), 1);
    let unchanged = app
        .clone()
        .oneshot(table_admission_get(&table, token, Some(&etag)))
        .await
        .unwrap();
    assert_eq!(unchanged.status(), 304);
    assert_eq!(gate.available(), 1);
    assert_eq!(conditional_get(&app, &table, token, None).await.0, 200);
    assert_eq!(gate.available(), 1);
}

#[tokio::test]
async fn a_page_of_the_history_names_its_backend_and_has_at_most_100_entries() {
    let (_root, _input, source, receipt) = registry_fixture();
    let cfg = standalone_registry_config(source);
    let app = prepare_registry(&cfg).unwrap().router;
    for (query, expected) in [
        ("", 200),
        ("?limit=1", 200),
        ("?limit=100", 200),
        ("?limit=0", 400),
        ("?limit=101", 400),
        ("?before=other-1", 400),
        ("?after=1", 400),
    ] {
        let path = format!("/api/v1/master-data/history{query}");
        let (status, page) = get_json(&app, &path, "owner-read").await;
        assert_eq!(status, expected, "{query}");
        if status == 200 {
            assert_eq!(page["backend"], "files");
            let entries = page["history"]["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["snapshot"], receipt.snapshot);
        }
    }
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_bundle_postgres_http_integrity_and_retention() {
    let _database = POSTGRES_TEST_LOCK.lock().await;
    let _bundle = BUNDLE_TEST_LOCK.lock().await;
    use axum::body::{to_bytes, Body};
    use sqlx::Connection;
    let mut connection = test_database();
    connection.keep_snapshots = 1;
    let (_root, input, source, _) = registry_fixture();
    let mut cfg = standalone_registry_config(source.clone());
    cfg.scope.environment = format!("bundle-{}", uuid::Uuid::new_v4().simple());
    let receipt = db::publish(&connection, &source, cfg.scope.clone())
        .await
        .unwrap();
    cfg.backend = Backend::Postgres {
        connection: connection.clone(),
    };
    let app = prepare_registry(&cfg).unwrap().router;
    let path = format!(
        "/api/v1/master-data/by-hash/{}/bundle",
        receipt.content_sha256
    );
    let request = |path: &str| {
        Request::get(path)
            .header("authorization", "Bearer owner-read")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request(&path)).await.unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].clone();
    let files = unpack_master_bundle(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap());
    let packed: PublishedManifest =
        serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
    assert_eq!(
        packed.snapshot,
        format!("master-{}", receipt.content_sha256)
    );
    packed.validate(&cfg.scope).unwrap();
    assert_eq!(
        digest(&files["tables/MasterFixture.json"]),
        packed.files[0].sha256
    );
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    let key = serde_json::to_string(&cfg.scope).unwrap();
    sqlx::query("UPDATE public.sirius_master_documents SET bytes=$2 WHERE scope=$1")
        .bind(&key)
        .bind(b"{}".as_slice())
        .execute(&mut conn)
        .await
        .unwrap();
    let cached = Request::get(&path)
        .header("authorization", "Bearer owner-read")
        .header("if-none-match", etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(cached).await.unwrap().status(), 503);
    let (mut next, decoder, _) = master_fixture();
    next.version = "after-bundle".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    import_directory(&input, &source, &decoder).unwrap();
    db::publish(&connection, &source, cfg.scope.clone())
        .await
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request(&path)).await.unwrap().status(),
        404
    );
    let current = app
        .oneshot(request("/api/v1/master-data/bundle"))
        .await
        .unwrap();
    assert_eq!(current.status(), 200);
    let files = unpack_master_bundle(&to_bytes(current.into_body(), 1024 * 1024).await.unwrap());
    let packed: PublishedManifest =
        serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
    assert_eq!(packed.version, "after-bundle");
}
