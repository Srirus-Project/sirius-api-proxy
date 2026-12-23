//! A game service that synchronizes from the registry.

use crate::{
    client::GameClient,
    tests::support::{
        compression_on, decoded, large_registry_fixture, master_database_config, master_fixture,
        master_sync_config, negotiated, peer_http_server, registry_fixture, registry_owner_config,
        standalone_registry_config, varies_on_encoding, POSTGRES_TEST_LOCK,
    },
};
use hyper::Request;
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn standalone_registry_files_auth_integrity_scope_and_real_consumer() {
    use crate::{master_registry as registry, registry_service as service};
    use axum::body::{to_bytes, Body};
    let (_root, input, source, _) = registry_fixture();
    let cfg = standalone_registry_config(source.clone());
    let app = cfg.prepare().unwrap().router;
    let path = "/api/v1/master-data/manifest";
    for headers in [
        vec![],
        vec!["Bearer wrong"],
        vec!["Bearer owner-read", "Bearer owner-read"],
    ] {
        let mut request = Request::get(path);
        for header in headers {
            request = request.header("authorization", header);
        }
        assert_eq!(
            app.clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            401
        );
    }
    let request = || {
        Request::get(path)
            .header("authorization", "Bearer owner-read")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), 200);
    let manifest: registry::PublishedManifest =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    manifest.validate(&cfg.scope).unwrap();
    let table_path = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        manifest.snapshot, manifest.files[0].sha256
    );
    let reply = app
        .clone()
        .oneshot(
            Request::get(&table_path)
                .header("authorization", "Bearer owner-read")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let etag = reply.headers()["etag"].clone();
    assert_eq!(
        to_bytes(reply.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    let (origin, server) = peer_http_server(app.clone()).await;
    let consumer = tempfile::tempdir().unwrap();
    let consumer_config = master_sync_config(origin, consumer.path().join("master"));
    let sync = crate::master_sync::Syncer::new(
        &consumer_config,
        GameClient::new(consumer_config.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    let (mut next, decoder, _) = master_fixture();
    next.version = "standalone-v2".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    assert_eq!(
        sync.update_once().await.unwrap()["receipt"]["version"],
        "standalone-v2"
    );
    // Old pinned reads remain valid after a new CURRENT publication.
    let cached = app
        .clone()
        .oneshot(
            Request::get(&table_path)
                .header("authorization", "Bearer owner-read")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cached.status(), 304);
    std::fs::write(
        source.join(&manifest.snapshot).join("MasterFixture.json"),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        app.clone()
            .oneshot(
                Request::get(&table_path)
                    .header("authorization", "Bearer owner-read")
                    .header("if-none-match", &etag)
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        503
    );
    server.abort();
    let mut bad = cfg.clone();
    bad.scope.region = crate::region::Region::Cn;
    assert!(bad.prepare().is_err());
    // A Global registry is valid, but never serves this JP directory under its own scope.
    for region in [
        crate::region::Region::Hk,
        crate::region::Region::En,
        crate::region::Region::Kr,
    ] {
        let mut other = cfg.clone();
        other.scope.region = region;
        other.regional_paths = true;
        let app = other.prepare().unwrap().router;
        for (p, status) in [
            (
                format!("/api/v1/{}/master-data/manifest", region.name()),
                503,
            ),
            ("/api/v1/jp/master-data/manifest".to_string(), 404),
        ] {
            assert_eq!(
                app.clone()
                    .oneshot(
                        Request::get(&p)
                            .header("authorization", "Bearer owner-read")
                            .body(Body::empty())
                            .unwrap()
                    )
                    .await
                    .unwrap()
                    .status(),
                status,
                "{p}"
            );
        }
    }
    let mut regional = cfg.clone();
    regional.regional_paths = true;
    let app = regional.prepare().unwrap().router;
    for (p, status) in [
        ("/api/v1/master-data/manifest", 404),
        ("/api/v1/jp/master-data/manifest", 200),
        ("/api/v1/cn/master-data/manifest", 404),
        ("/internal/v1/protocol", 404),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::get(p)
                        .header("authorization", "Bearer owner-read")
                        .body(Body::empty())
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let health = |app: axum::Router| async move {
        let response = app
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 1024).await.unwrap())
            .unwrap()
    };
    let first = health(app.clone()).await;
    assert_eq!(first["service"], "sirius-master-registry");
    assert_eq!(first["version"], env!("CARGO_PKG_VERSION"));
    let second = health(app).await;
    assert!(second["uptime_secs"].as_u64().unwrap() >= first["uptime_secs"].as_u64().unwrap());
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("invalid.yaml");
    std::fs::write(&path, vec![b' '; 65537]).unwrap();
    assert!(service::Config::load(&path).is_err());
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn standalone_registry_postgres_pinned_contract_consumer_and_outage() {
    use axum::body::{to_bytes, Body};
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master_database as db, master_registry as registry, registry_service as service};
    use sqlx::Connection;
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = standalone_registry_config(source.clone());
    cfg.scope.environment = format!("registry-{}", uuid::Uuid::new_v4().simple());
    db::publish(&connection, &source, cfg.scope.clone())
        .await
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: connection.clone(),
    };
    // No local Master directory or proto path participates in serving the database.
    std::fs::remove_dir_all(&source).unwrap();
    let app = cfg.prepare().unwrap().router;
    let auth = |path: &str| {
        Request::get(path)
            .header("authorization", "Bearer owner-read")
            .body(Body::empty())
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(auth("/api/v1/master-data/manifest"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let manifest: registry::PublishedManifest =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(
        manifest.snapshot,
        format!("master-{}", manifest.content_sha256)
    );
    manifest.validate(&cfg.scope).unwrap();
    let table = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        manifest.snapshot, manifest.files[0].sha256
    );
    let response = app.clone().oneshot(auth(&table)).await.unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].clone();
    assert_eq!(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    for p in [
        format!(
            "/api/v1/master-data/by-hash/{}/manifest",
            manifest.content_sha256
        ),
        format!(
            "/api/v1/master-data/snapshots/{}/manifest",
            manifest.snapshot
        ),
    ] {
        let reply = app.clone().oneshot(auth(&p)).await.unwrap();
        assert_eq!(reply.status(), 200);
        let pinned: registry::PublishedManifest =
            serde_json::from_slice(&to_bytes(reply.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(pinned.snapshot, manifest.snapshot);
    }
    let (origin, server) = peer_http_server(app.clone()).await;
    let consumer = tempfile::tempdir().unwrap();
    let mut cc = master_sync_config(origin, consumer.path().join("master"));
    cc.environment = cfg.scope.environment.clone();
    let sync = crate::master_sync::Syncer::new(&cc, GameClient::new(cc.clone()).unwrap()).unwrap();
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    let key = serde_json::to_string(&cfg.scope).unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    sqlx::query("UPDATE public.sirius_master_documents SET bytes=$2 WHERE scope=$1")
        .bind(&key)
        .bind(b"{}".as_slice())
        .execute(&mut conn)
        .await
        .unwrap();
    let request = Request::get(&table)
        .header("authorization", "Bearer owner-read")
        .header("if-none-match", etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 503);
    assert!(sync.update_once().await.is_ok()); // Already verified local content needs no table redownload.
    let history = app
        .oneshot(auth("/api/v1/master-data/history"))
        .await
        .unwrap();
    assert_eq!(history.status(), 200);
    let body: Value =
        serde_json::from_slice(&to_bytes(history.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["backend"], "postgres");
    let entry = &body["history"]["entries"][0];
    assert_eq!(entry["content_sha256"], manifest.content_sha256);
    assert_eq!(entry["version"], manifest.version);
    assert!(entry["resource_version"].is_null());
    assert_eq!(entry["file_count"], manifest.files.len());
    assert_eq!(
        entry["total_size"],
        manifest.files.iter().map(|f| f.size).sum::<u64>()
    );
    assert!(entry["published_at"].is_string());
    server.abort();
    connection.port = 1;
    cfg.backend = service::Backend::Postgres { connection };
    let app = cfg.prepare().unwrap().router;
    assert_eq!(
        app.oneshot(auth("/api/v1/master-data/manifest"))
            .await
            .unwrap()
            .status(),
        503
    );
}

#[tokio::test]
async fn standalone_registry_compression_public_only() {
    let (_root, source, receipt, table) = large_registry_fixture();
    let sha = crate::master_registry::digest(&table);
    let mut cfg = standalone_registry_config(source.clone());
    cfg.http_compression = compression_on();
    let app = cfg.prepare().unwrap().router;
    let read = ("authorization", "Bearer owner-read");
    let zstd = ("accept-encoding", "zstd");
    let (status, headers, bytes) =
        negotiated(&app, "GET", "/api/v1/master-data/manifest", &[read, zstd]).await;
    assert_eq!(status, 200);
    assert!(varies_on_encoding(&headers));
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&decoded(&headers, &bytes)).unwrap();
    assert_eq!(manifest.snapshot, receipt.snapshot);
    let (status, headers, bytes) = negotiated(
        &app,
        "GET",
        &format!(
            "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{sha}",
            manifest.snapshot
        ),
        &[read, zstd],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-encoding"], "zstd");
    assert_eq!(headers["etag"], format!("W/\"{sha}\"").as_str());
    assert_eq!(decoded(&headers, &bytes), table);
    let (status, headers, bytes) =
        negotiated(&app, "GET", "/api/v1/master-data/bundle", &[read, zstd]).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers["content-length"], bytes.len().to_string().as_str());
    let (status, headers, _) = negotiated(&app, "GET", "/health", &[zstd]).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none() && headers.get("vary").is_none());
    // The real consumer sends no Accept-Encoding, receives identity and installs exactly.
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let consumer_config = master_sync_config(origin, consumer.path().join("master"));
    let sync = crate::master_sync::Syncer::new(
        &consumer_config,
        GameClient::new(consumer_config.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    assert_eq!(
        crate::master::read_current(&consumer.path().join("master"), Some("MasterFixture"))
            .unwrap()
            .bytes,
        table
    );
    server.abort();
    // Internal owner routes stay identity.
    let mut owner = registry_owner_config("http://127.0.0.1:1".into(), source);
    owner.http_compression = compression_on();
    let app = owner.prepare().unwrap().router;
    let (status, headers, _) = negotiated(
        &app,
        "GET",
        "/internal/v1/master-data/updater",
        &[("authorization", "Bearer registry-admin"), zstd],
    )
    .await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none() && headers.get("vary").is_none());
}
