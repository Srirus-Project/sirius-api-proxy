//! Master routes backed by PostgreSQL and the database worker.

use crate::{
    api,
    client::GameClient,
    tests::support::{
        config, master_database_config, master_fixture, regional_config, registry_fixture,
        registry_scope, table_admission_get, POSTGRES_TEST_LOCK,
    },
};
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

async fn wait_database_status(game: &GameClient, status: &str, old_hash: Option<&str>) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let state = game.master_database_status().await;
            if state["status"] == status
                && old_hash
                    .is_none_or(|old| state["last_success"]["content_sha256"].as_str() != Some(old))
            {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_worker_start_wake_retry_auth_and_shutdown() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database_worker as worker};
    use sqlx::Connection;
    let (root, input, source, _) = registry_fixture();
    let version_suffix = uuid::Uuid::new_v4().simple().to_string();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(source.clone());
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.master_database = Some(worker::Config {
        connection: connection.clone(),
        interval_seconds: 10,
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker::Worker::new(&cfg, game.clone()).unwrap().run(rx));
    let first = wait_database_status(&game, "ready", None).await;
    let (mut manifest, decoder, _) = master_fixture();
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    sqlx::query(
        "ALTER TABLE public.sirius_master_documents DROP CONSTRAINT IF EXISTS sirius_worker_reject",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_worker_reject CHECK(name <> 'MasterFixture.json') NOT VALID").execute(&mut conn).await.unwrap();
    manifest.version = format!("db-worker-update-{version_suffix}");
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    tokio::time::timeout(Duration::from_secs(1), game.master_publication_notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), game.master_git_notified())
        .await
        .unwrap();
    let failed = wait_database_status(&game, "failed", None).await;
    assert_eq!(failed["last_success"], first["last_success"]);
    assert_eq!(failed["error_code"], "database_operation");
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    sqlx::query("ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_worker_reject")
        .execute(&mut conn)
        .await
        .unwrap();
    // No notification here: actual periodic retry must recover.
    let next = wait_database_status(
        &game,
        "ready",
        first["last_success"]["content_sha256"].as_str(),
    )
    .await;
    let router = api::router(game.clone(), "read".into(), "admin".into());
    for (token, status) in [(None, 401), (Some("read"), 401), (Some("admin"), 200)] {
        let mut req = Request::builder().uri("/internal/v1/master-data/database");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let response = router
            .clone()
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 200 {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(!text.contains(root.path().to_str().unwrap()));
            assert!(!text.contains(&std::env::var(&connection.password_env).unwrap()));
            assert!(!text.contains("postgres"));
        }
    }
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    manifest.version = format!("db-worker-cancel-{version_suffix}");
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    wait_database_status(&game, "running", None).await;
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    lock.rollback().await.unwrap();
    assert_eq!(game.master_database_status().await["status"], "stopped");
    let scope_key = serde_json::to_string(&registry_scope()).unwrap();
    let current: String =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(current, next["last_success"]["content_sha256"]);
    let restarted = GameClient::new(cfg.clone()).unwrap();
    let restored = worker::Worker::new(&cfg, restarted.clone())
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert!(restored.changed); // catches the local snapshot that was cancelled before commit
    let again = worker::Worker::new(&cfg, GameClient::new(cfg.clone()).unwrap())
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert!(!again.changed);
    assert_eq!(restored.content_sha256, again.content_sha256);

    assert_eq!(
        GameClient::new(config())
            .unwrap()
            .master_database_status()
            .await["status"],
        "disabled"
    );
}

#[tokio::test]
async fn database_read_routes_require_public_auth_and_never_fallback_when_disabled() {
    let app = api::router(
        GameClient::new(config()).unwrap(),
        "read".into(),
        "admin".into(),
    );
    for (path, token, expected) in [
        ("/api/v1/master-data/database/manifest", None, 401),
        ("/api/v1/master-data/database/manifest", Some("admin"), 401),
        ("/api/v1/master-data/database/manifest", Some("read"), 503),
        (
            "/api/v1/master-data/database/by-hash/bad/manifest",
            Some("read"),
            400,
        ),
        (
            "/api/v1/master-data/database/history?limit=201",
            Some("read"),
            400,
        ),
        (
            "/api/v1/master-data/database/history?before=0",
            Some("read"),
            400,
        ),
        (
            "/api/v1/master-data/database/history?other=1",
            Some("read"),
            400,
        ),
    ] {
        let mut req = Request::builder().uri(path);
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        assert_eq!(
            app.clone()
                .oneshot(req.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
                .as_u16(),
            expected
        );
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_read_http_integrity_retention_history_and_scope() {
    use crate::{master, master_database as db, master_registry as registry};
    use sqlx::Connection;
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let (_root, input, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.environment = format!("reader-{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source.clone());
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.master_database = Some(crate::master_database_worker::Config {
        connection: connection.clone(),
        interval_seconds: 86400,
    });
    let scope = registry::Scope {
        region: cfg.region,
        environment: cfg.environment.clone(),
        platform: cfg.platform(),
    };
    let scope_key = serde_json::to_string(&scope).unwrap();
    let reader = db::Reader::new(&connection).unwrap();
    let mut hashes = Vec::new();
    let (mut manifest, decoder, _) = master_fixture();
    for n in 0..3 {
        manifest.version = format!("reader-v{n}");
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        master::import_directory(&input, &source, &decoder).unwrap();
        hashes.push(
            db::publish(&connection, &source, scope.clone())
                .await
                .unwrap()
                .content_sha256,
        );
    }
    let table_gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let mut client = GameClient::new(cfg.clone()).unwrap();
    GameClient::set_test_table_gate(&mut client, table_gate.clone());
    let app = api::router(client, "read".into(), "admin".into());
    let request = |path: String, etag: Option<String>| {
        let app = app.clone();
        async move {
            let mut req = Request::builder()
                .uri(path)
                .header("authorization", "Bearer read");
            if let Some(etag) = etag {
                req = req.header("if-none-match", etag);
            }
            let response = app
                .oneshot(req.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (status, headers, bytes)
        }
    };
    let (status, headers, bytes) =
        request("/api/v1/master-data/database/manifest".into(), None).await;
    assert_eq!(status, 200);
    assert_eq!(headers["x-master-version"], "reader-v2");
    let published: registry::PublishedManifest = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(published.content_sha256, hashes[2]);
    let etag = headers["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        request(
            "/api/v1/master-data/database/manifest".into(),
            Some(format!("W/{etag}"))
        )
        .await
        .0,
        304
    );
    let table_path = format!(
        "/api/v1/master-data/database/by-hash/{}/tables/MasterFixture",
        hashes[1]
    );
    // Database reads do not need the corresponding local files or CURRENT.
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    std::fs::remove_file(source.join("CURRENT")).unwrap();
    let (status, headers, bytes) = request(table_path.clone(), None).await;
    assert_eq!(status, 200);
    assert_eq!(
        bytes.as_ref(),
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(headers["x-master-version"], "reader-v1");
    assert!(headers["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    std::fs::write(source.join("CURRENT"), current).unwrap();
    let table_etag = headers["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        request(table_path.clone(), Some(table_etag.clone()))
            .await
            .0,
        304
    );
    assert_eq!(table_gate.available(), 1);
    // A 200 keeps the table permit until its body is taken; meanwhile table reads are refused.
    let held = app
        .clone()
        .oneshot(table_admission_get(&table_path, "read", None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    assert_eq!(table_gate.available(), 0);
    assert_eq!(request(table_path.clone(), None).await.0, 503);
    drop(held);
    assert_eq!(table_gate.available(), 1);
    assert_eq!(
        request(
            format!(
                "/api/v1/master-data/database/by-hash/{}/manifest",
                hashes[0]
            ),
            None
        )
        .await
        .0,
        404
    );
    assert_eq!(
        request(
            format!(
                "/api/v1/master-data/database/by-hash/{}/tables/Missing",
                hashes[2]
            ),
            None
        )
        .await
        .0,
        404
    );
    let page = reader.history(&scope, 1, None).await.unwrap();
    assert_eq!(page.entries[0].content_sha256, hashes[2]);
    let cursor = page.next_before.unwrap().parse().unwrap();
    manifest.version = "reader-v3".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let fourth = db::publish(&connection, &source, scope.clone())
        .await
        .unwrap();
    let remaining = reader.history(&scope, 200, Some(cursor)).await.unwrap();
    assert_eq!(
        remaining
            .entries
            .iter()
            .map(|e| &e.content_sha256)
            .collect::<Vec<_>>(),
        [&hashes[1], &hashes[0]]
    );
    assert!(remaining.entries.iter().all(|e| !e.retained));
    assert!(remaining.next_before.is_none());
    // A read queued behind a lock ends at the read deadline (client and server side), not at
    // the writer budget; reads that avoid the locked table and later writes are unaffected.
    let mut short = connection.clone();
    short.timeout_seconds = 600;
    short.read_timeout_seconds = Some(1);
    let short_reader = db::Reader::new(&short).unwrap();
    let mut locker = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    let mut lock = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE public.sirius_master_history IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    assert!(short_reader.history(&scope, 20, None).await.is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(
        short_reader
            .document(&scope, None, None)
            .await
            .unwrap()
            .version,
        "reader-v3"
    );
    lock.rollback().await.unwrap();
    assert!(!short_reader
        .history(&scope, 20, None)
        .await
        .unwrap()
        .entries
        .is_empty());
    assert!(
        !db::publish(&connection, &source, scope.clone())
            .await
            .unwrap()
            .changed
    );
    let (status, _, history) =
        request("/api/v1/master-data/database/history?limit=1".into(), None).await;
    assert_eq!(status, 200);
    let newest = &serde_json::from_slice::<Value>(&history).unwrap()["entries"][0];
    assert_eq!(newest["content_sha256"], fourth.content_sha256);
    assert_eq!(newest["version"], "reader-v3");
    assert!(newest["resource_version"].is_null());
    assert_eq!(newest["file_count"], fourth.tables);
    assert_eq!(newest["total_size"], fourth.bytes);
    assert!(chrono::DateTime::parse_from_rfc3339(newest["published_at"].as_str().unwrap()).is_ok());
    let mut other = scope.clone();
    other.environment.push_str("-missing");
    assert!(matches!(
        reader
            .document(&other, Some(&fourth.content_sha256), None)
            .await,
        Err(db::Error::NotFound)
    ));
    assert!(reader
        .history(&other, 200, None)
        .await
        .unwrap()
        .entries
        .is_empty());
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    let current_table = format!(
        "/api/v1/master-data/database/by-hash/{}/tables/MasterFixture",
        fourth.content_sha256
    );
    let (_, headers, _) = request(current_table.clone(), None).await;
    sqlx::query(
        "UPDATE public.sirius_master_documents SET bytes=$3 WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope_key)
    .bind(&fourth.content_sha256)
    .bind(b"corrupt".as_slice())
    .execute(&mut conn)
    .await
    .unwrap();
    assert_eq!(
        request(
            current_table,
            Some(headers["etag"].to_str().unwrap().into())
        )
        .await
        .0,
        503
    );
    sqlx::query("UPDATE public.sirius_master_snapshots SET manifest=repeat('x',1048577)::bytea WHERE scope=$1 AND content_hash=$2")
        .bind(&scope_key).bind(&fourth.content_sha256).execute(&mut conn).await.unwrap();
    assert_eq!(
        request(
            "/api/v1/master-data/database/manifest".into(),
            Some("*".into())
        )
        .await
        .0,
        503
    );
    // A disconnected database never falls back to the still-valid local snapshot.
    let mut down = cfg;
    down.master_database.as_mut().unwrap().connection.port = 1;
    down.master_database
        .as_mut()
        .unwrap()
        .connection
        .timeout_seconds = 1;
    let unavailable = api::router(
        GameClient::new(down).unwrap(),
        "read".into(),
        "admin".into(),
    );
    let response = unavailable
        .oneshot(
            Request::builder()
                .uri("/api/v1/master-data/database/manifest")
                .header("authorization", "Bearer read")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
}
