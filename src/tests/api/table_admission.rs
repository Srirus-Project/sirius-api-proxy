//! The table read gate behind the API routes.

use crate::{
    api,
    region_runtime::RegionRuntime,
    tests::support::{
        api_region, conditional_get, config, fixture, idle_region, master_database_config,
        regional_config, registry_fixture, registry_scope, table_admission_get, Fixture,
    },
};
use http_body_util::BodyExt;
use serde_json::Value;
use std::time::Duration;
use tower::ServiceExt;

/// A proxy router over `registry_fixture()` whose table reads use `gate`.
async fn table_admission_proxy(
    gate: sirius_master::admission::Gate,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    String,
    axum::Router,
    Fixture,
) {
    let (root, _input, output, receipt) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let mut c = api_region(&f, cfg);
    RegionRuntime::set_test_table_gate(&mut c, gate);
    let app = api::router(c, "api".into(), "internal".into());
    let manifest = crate::master_registry::manifest(&output, None, registry_scope()).unwrap();
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&manifest.bytes).unwrap();
    let pinned = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        receipt.snapshot, manifest.files[0].sha256
    );
    (root, output.join(receipt.snapshot), pinned, app, f)
}

const TABLE_ADMISSION_CURRENT: &str = "/api/v1/master-data/tables/MasterFixture";

#[tokio::test]
async fn master_table_admission_saturation_rejects_tables_but_serves_manifests() {
    let gate = sirius_master::admission::Gate::new(1, Duration::from_millis(50));
    let (_root, snapshot, pinned, app, f) = table_admission_proxy(gate.clone()).await;
    let held = app
        .clone()
        .oneshot(table_admission_get(TABLE_ADMISSION_CURRENT, "api", None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    assert_eq!(gate.available(), 0);
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let started = std::time::Instant::now();
        let (status, headers, bytes) = conditional_get(&app, path, "api", None).await;
        assert_eq!(status, 503, "{path}");
        assert!(started.elapsed() >= Duration::from_millis(50), "{path}");
        assert!(headers.get("etag").is_none());
        let error: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(error["code"], "master_unavailable");
    }
    let snapshot_manifest = format!(
        "/api/v1/master-data/snapshots/{}/manifest",
        snapshot.file_name().unwrap().to_str().unwrap()
    );
    for path in [
        "/api/v1/master-data/manifest",
        "/api/v1/master-data",
        "/api/v1/master-data/history",
        snapshot_manifest.as_str(),
    ] {
        assert_eq!(
            conditional_get(&app, path, "api", None).await.0,
            200,
            "{path}"
        );
    }
    let bytes = held.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        bytes.as_ref(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(gate.available(), 1);
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        assert_eq!(conditional_get(&app, path, "api", None).await.0, 200);
        assert_eq!(gate.available(), 1);
    }
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_table_admission_releases_on_304_error_and_disconnect() {
    let gate = sirius_master::admission::Gate::new(1, Duration::from_millis(50));
    let (_root, snapshot, pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let (status, headers, _) = conditional_get(&app, path, "api", None).await;
        assert_eq!(status, 200);
        let etag = headers["etag"].to_str().unwrap().to_owned();
        let unchanged = app
            .clone()
            .oneshot(table_admission_get(path, "api", Some(&etag)))
            .await
            .unwrap();
        assert_eq!(unchanged.status(), 304, "{path}");
        assert_eq!(gate.available(), 1, "{path}");
        // A dropped 200 (client disconnect or HEAD) releases with its body.
        let full = app
            .clone()
            .oneshot(table_admission_get(path, "api", None))
            .await
            .unwrap();
        assert_eq!(full.status(), 200);
        assert_eq!(gate.available(), 0);
        drop(full);
        assert_eq!(gate.available(), 1);
    }
    let missing = app
        .clone()
        .oneshot(table_admission_get(
            "/api/v1/master-data/tables/MasterMissing",
            "api",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    assert_eq!(gate.available(), 1);
    std::fs::write(snapshot.join("MasterFixture.json"), b"[]").unwrap();
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let corrupt = app
            .clone()
            .oneshot(table_admission_get(path, "api", None))
            .await
            .unwrap();
        assert_eq!(corrupt.status(), 503, "{path}");
        assert_eq!(gate.available(), 1, "{path}");
    }
}

#[tokio::test]
async fn master_table_admission_keeps_content_length() {
    use axum::body::HttpBody;
    let gate = sirius_master::admission::Gate::new(1, Duration::from_millis(50));
    let (_root, _snapshot, pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    let fixture = include_bytes!("../../../tests/fixtures/master-synthetic.json");
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let response = app
            .clone()
            .oneshot(table_admission_get(path, "api", None))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.body().size_hint().exact(),
            Some(fixture.len() as u64),
            "{path}"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), fixture);
        assert_eq!(gate.available(), 1);
    }
}

#[tokio::test]
async fn master_table_admission_waits_fifo_before_rejecting() {
    let gate = sirius_master::admission::Gate::new(1, Duration::from_secs(2));
    let (_root, _snapshot, _pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    let held = app
        .clone()
        .oneshot(table_admission_get(TABLE_ADMISSION_CURRENT, "api", None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    let waiting = tokio::spawn(app.clone().oneshot(table_admission_get(
        TABLE_ADMISSION_CURRENT,
        "api",
        None,
    )));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished());
    drop(held);
    let response = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(gate.available(), 0);
    drop(response);
    assert_eq!(gate.available(), 1);
}

#[tokio::test]
async fn master_table_admission_cancelled_request_releases_permit() {
    let gate = sirius_master::admission::Gate::new(1, Duration::from_secs(2));
    let (_root, _snapshot, pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    let released = |gate: sirius_master::admission::Gate| async move {
        tokio::time::timeout(Duration::from_secs(2), async {
            while gate.available() != 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    };
    // Cancelled during the read: a still-running blocking read may hold the permit briefly.
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let task = tokio::spawn(app.clone().oneshot(table_admission_get(path, "api", None)));
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        released(gate.clone()).await;
    }
    // Cancelled while queued: the abandoned waiter never takes a permit.
    let held = app
        .clone()
        .oneshot(table_admission_get(TABLE_ADMISSION_CURRENT, "api", None))
        .await
        .unwrap();
    let task = tokio::spawn(app.clone().oneshot(table_admission_get(
        TABLE_ADMISSION_CURRENT,
        "api",
        None,
    )));
    tokio::time::sleep(Duration::from_millis(20)).await;
    task.abort();
    let _ = task.await;
    drop(held);
    released(gate.clone()).await;
    assert_eq!(
        conditional_get(&app, TABLE_ADMISSION_CURRENT, "api", None)
            .await
            .0,
        200
    );
    assert_eq!(gate.available(), 1);
}

/// The database table route admits before it contacts PostgreSQL: a listener that drops every
/// connection stands in for the database, and records the free permits at each attempt.
#[tokio::test]
async fn master_database_table_admission_precedes_the_read() {
    let gate = sirius_master::admission::Gate::new(1, Duration::from_millis(200));
    let database = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut connection = master_database_config();
    connection.port = database.local_addr().unwrap().port();
    connection.password_env = format!("SIRIUS_TEST_ADMISSION_DB_{}", uuid::Uuid::new_v4().simple());
    connection.read_timeout_seconds = Some(2);
    std::env::set_var(&connection.password_env, "unused-password");
    let (attempts, mut attempted) = tokio::sync::mpsc::unbounded_channel();
    let observed = gate.clone();
    let acceptor = tokio::spawn(async move {
        loop {
            let (socket, _) = database.accept().await.unwrap();
            attempts.send(observed.available()).unwrap();
            drop(socket);
        }
    });
    let directory = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(directory.path().to_path_buf());
    cfg.master_database = Some(crate::master_database_worker::Config {
        connection,
        interval_seconds: 86400,
    });
    let mut region = idle_region(&cfg);
    RegionRuntime::set_test_table_gate(&mut region, gate.clone());
    let app = api::router(region, "read".into(), "admin".into());
    let hash = "a".repeat(64);
    let table = format!("/api/v1/master-data/database/by-hash/{hash}/tables/MasterFixture");
    let manifest = format!("/api/v1/master-data/database/by-hash/{hash}/manifest");
    // Saturated: the table read waits out the gate and never reaches the database.
    let held = gate.admit().await.unwrap();
    let started = std::time::Instant::now();
    let (status, headers, bytes) = conditional_get(&app, &table, "read", None).await;
    assert_eq!(status, 503);
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(headers.get("etag").is_none());
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["code"], "master_unavailable");
    assert!(attempted.try_recv().is_err());
    // Malformed requests are rejected before they could queue.
    let started = std::time::Instant::now();
    let malformed = format!("/api/v1/master-data/database/by-hash/{hash}/tables/..");
    assert_eq!(conditional_get(&app, &malformed, "read", None).await.0, 400);
    assert!(started.elapsed() < Duration::from_millis(200));
    // Manifests are not admitted: they reach the database with the gate still saturated.
    assert_eq!(conditional_get(&app, &manifest, "read", None).await.0, 503);
    assert_eq!(attempted.recv().await, Some(0));
    drop(held);
    while attempted.try_recv().is_ok() {}
    // Admitted: the permit is held while the database is contacted, and the error releases it.
    assert_eq!(conditional_get(&app, &table, "read", None).await.0, 503);
    assert_eq!(gate.available(), 1);
    let mut seen = Vec::new();
    while let Ok(available) = attempted.try_recv() {
        seen.push(available);
    }
    assert!(!seen.is_empty() && seen.iter().all(|a| *a == 0), "{seen:?}");
    acceptor.abort();
}
