//! Publication, history and retention in the database.

use crate::tests::support::{
    master_database_config, master_fixture, registry_fixture, registry_scope, POSTGRES_TEST_LOCK,
};
use serde_json::{json, Value};
use std::time::Duration;

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_postgres_atomic_history_retention_integrity_and_retry() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database as db, master_registry as registry};
    use sqlx::{Connection, Row};
    let mut cfg = master_database_config();
    cfg.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut scope = registry_scope();
    scope.environment = format!("fixture-{}", uuid::Uuid::new_v4().simple());
    let scope_key = serde_json::to_string(&scope).unwrap();
    let (_root, input, source, _) = registry_fixture();
    let local_before = std::fs::read(source.join("CURRENT")).unwrap();
    let first = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    assert!(first.changed);
    let repeated = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    assert!(!repeated.changed);
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    let rows = sqlx::query("SELECT name,bytes,document FROM public.sirius_master_documents WHERE scope=$1 ORDER BY name")
        .bind(&scope_key).fetch_all(&mut conn).await.unwrap();
    assert_eq!(rows.len(), first.tables);
    for row in rows {
        let name: String = row.get("name");
        let bytes: Vec<u8> = row.get("bytes");
        let value: Value = row.get("document");
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), value);
        assert_eq!(
            std::fs::read(
                source
                    .join(String::from_utf8(local_before.clone()).unwrap().trim())
                    .join(name)
            )
            .unwrap(),
            bytes
        );
    }
    // Unrelated scope is independently published and never pruned by this scope.
    let mut other = scope.clone();
    other.environment.push_str("-other");
    let other_key = serde_json::to_string(&other).unwrap();
    db::publish(&cfg, &source, other).await.unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "db-second".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    // Fail after snapshot insertion, during document insertion: neither new snapshot nor
    // history/current may become visible after rollback.
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_fixture_reject CHECK (name <> 'MasterFixture.json') NOT VALID")
        .execute(&mut conn).await.unwrap();
    assert!(matches!(
        db::publish(&cfg, &source, scope.clone()).await,
        Err(db::Error::Database)
    ));
    let retained: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(retained, 1);
    sqlx::query("ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_fixture_reject")
        .execute(&mut conn)
        .await
        .unwrap();
    // A blocked writer times out/cancels, preserving both the published database and local CURRENT.
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut short = cfg.clone();
    short.timeout_seconds = 1;
    assert!(db::publish(&short, &source, scope.clone()).await.is_err());
    assert!(tokio::time::timeout(
        Duration::from_millis(100),
        db::publish(&cfg, &source, scope.clone())
    )
    .await
    .is_err());
    lock.rollback().await.unwrap();
    let current: String =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(current, first.content_sha256);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    let (a, b) = tokio::join!(
        db::publish(&cfg, &source, scope.clone()),
        db::publish(&cfg, &source, scope.clone())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.changed, b.changed);
    assert_eq!(a.content_sha256, b.content_sha256);
    manifest.version = "db-third".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let third = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(count, 2);
    let history: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_history WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(history, 3);
    // Event metadata outlives payload retention.
    let page = db::Reader::new(&cfg)
        .unwrap()
        .history(&scope, 20, None)
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].version.as_deref(), Some("db-third"));
    assert_eq!(page.entries[0].file_count, Some(third.tables as u64));
    let oldest = &page.entries[2];
    assert!(!oldest.retained);
    assert_eq!(oldest.content_sha256, first.content_sha256);
    assert_eq!(oldest.version, Some(master_fixture().0.version));
    assert!(oldest.resource_version.is_none());
    assert_eq!(oldest.file_count, Some(first.tables as u64));
    assert_eq!(oldest.total_size, Some(first.bytes));
    assert!(page
        .entries
        .windows(2)
        .all(|pair| pair[0].published_at >= pair[1].published_at));
    let other_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(other_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(other_count, 1);
    let old_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.sirius_master_documents WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope_key)
    .bind(&first.content_sha256)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(old_count, 0);
    sqlx::query(
        "UPDATE public.sirius_master_documents SET bytes=$3 WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope_key)
    .bind(&third.content_sha256)
    .bind(b"corrupt".as_slice())
    .execute(&mut conn)
    .await
    .unwrap();
    assert!(matches!(
        db::publish(&cfg, &source, scope.clone()).await,
        Err(db::Error::Integrity)
    ));
    // Verified TLS is the default; this plaintext-only test server must be refused.
    let mut tls = cfg.clone();
    tls.plaintext_loopback = false;
    assert!(db::publish(&tls, &source, scope).await.is_err());
    assert!(registry::hash_valid(&third.content_sha256));
}

fn master_database_test_config() -> crate::master_database::Config {
    let mut cfg = master_database_config();
    cfg.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_postgres_steady_state_publish_takes_no_history_lock() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database as db};
    use sqlx::Connection;
    let cfg = master_database_test_config();
    let mut scope = registry_scope();
    scope.environment = format!("steady-{}", uuid::Uuid::new_v4().simple());
    let (_root, input, source, _) = registry_fixture();
    // Creates or upgrades the schema; later publications must find nothing to alter.
    db::publish(&cfg, &source, scope.clone()).await.unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "steady-second".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    // An open history read holds ACCESS SHARE, which any ALTER TABLE would wait behind.
    let mut reading = conn.begin().await.unwrap();
    sqlx::query("SELECT id FROM public.sirius_master_history LIMIT 1")
        .fetch_optional(&mut *reading)
        .await
        .unwrap();
    let mut short = cfg.clone();
    short.timeout_seconds = 5;
    let receipt = db::publish(&short, &source, scope.clone()).await.unwrap();
    assert!(receipt.changed);
    reading.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_history_reads_legacy_schema_and_upgrades() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::master_database as db;
    use sqlx::Connection;
    let cfg = master_database_test_config();
    let mut scope = registry_scope();
    scope.environment = format!("legacy-{}", uuid::Uuid::new_v4().simple());
    let (_root, _input, source, _) = registry_fixture();
    let mut schema = scope.clone();
    schema.environment.push_str("-schema");
    db::publish(&cfg, &source, schema).await.unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    // Set the shared table aside (instead of dropping columns, which would leave dropped
    // attributes behind) and recreate the exact 1.2 table for the duration of the test.
    sqlx::raw_sql(
        "ALTER TABLE public.sirius_master_history RENAME TO sirius_master_history_c3_saved;
ALTER INDEX public.sirius_master_history_scope RENAME TO sirius_master_history_scope_c3_saved;
CREATE TABLE public.sirius_master_history (
 id BIGSERIAL PRIMARY KEY, scope TEXT NOT NULL, content_hash TEXT NOT NULL,
 published_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX sirius_master_history_scope ON public.sirius_master_history(scope,id DESC);",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    let outcome = tokio::spawn({
        let (cfg, source) = (cfg.clone(), source.clone());
        async move {
            let key = serde_json::to_string(&scope).unwrap();
            let legacy = "a".repeat(64);
            let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
                .await
                .unwrap();
            sqlx::query("INSERT INTO public.sirius_master_history(scope,content_hash) VALUES($1,$2)")
                .bind(&key)
                .bind(&legacy)
                .execute(&mut conn)
                .await
                .unwrap();
            let reader = db::Reader::new(&cfg).unwrap();
            let page = reader.history(&scope, 10, None).await.unwrap();
            assert_eq!(page.entries.len(), 1);
            let event = serde_json::to_value(&page.entries[0]).unwrap();
            assert!(event["published_at"].is_string());
            for field in ["version", "resource_version", "file_count", "total_size"] {
                assert!(event[field].is_null(), "{field}");
            }
            let receipt = db::publish(&cfg, &source, scope.clone()).await.unwrap();
            assert!(receipt.changed);
            // A 1.2.x writer lists its columns; its events read back without metadata.
            sqlx::query("INSERT INTO public.sirius_master_history(scope,content_hash,published_at) VALUES($1,$2,CURRENT_TIMESTAMP)")
                .bind(&key)
                .bind(&receipt.content_sha256)
                .execute(&mut conn)
                .await
                .unwrap();
            let page = reader.history(&scope, 10, None).await.unwrap();
            assert_eq!(page.entries.len(), 3);
            assert!(page.entries[0].version.is_none() && page.entries[0].retained);
            let published = &page.entries[1];
            assert_eq!(published.version, Some(master_fixture().0.version));
            assert!(published.resource_version.is_none());
            assert_eq!(published.file_count, Some(receipt.tables as u64));
            assert_eq!(published.total_size, Some(receipt.bytes));
            assert_eq!(page.entries[2].content_sha256, legacy);
            assert!(page.entries[2].version.is_none() && page.entries[2].file_count.is_none());
        }
    })
    .await;
    sqlx::raw_sql(
        "DROP TABLE public.sirius_master_history;
ALTER TABLE public.sirius_master_history_c3_saved RENAME TO sirius_master_history;
ALTER INDEX public.sirius_master_history_scope_c3_saved RENAME TO sirius_master_history_scope;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    outcome.unwrap();
}

#[test]
fn master_database_history_rows_validate_metadata() {
    use crate::master_database::{self as db, Error, HistoryRow};
    let hash = "ab".repeat(32);
    let row = || HistoryRow {
        id: 7,
        content_hash: hash.clone(),
        retained: false,
        published_at: Some("2026-10-01T02:03:04.123456Z".into()),
        version: Some("1.2.3/0123456789abcdef0123456789abcdef".into()),
        resource_version: Some("asset-7".into()),
        file_count: Some(2),
        total_size: Some(4096),
    };
    let entry = serde_json::to_value(db::history_entry(row()).ok().unwrap()).unwrap();
    assert_eq!(
        entry,
        json!({
            "sequence": "7",
            "content_sha256": hash,
            "retained": false,
            "published_at": "2026-10-01T02:03:04.123456Z",
            "version": "1.2.3/0123456789abcdef0123456789abcdef",
            "resource_version": "asset-7",
            "file_count": 2,
            "total_size": 4096,
        })
    );
    // Offsets are normalized to UTC.
    let mut offset = row();
    offset.published_at = Some("2026-10-01T11:03:04+09:00".into());
    let entry = serde_json::to_value(db::history_entry(offset).ok().unwrap()).unwrap();
    assert_eq!(entry["published_at"], "2026-10-01T02:03:04Z");
    // Events written before 1.3.0 (or by a 1.2.x writer) carry no metadata.
    let mut legacy = row();
    legacy.version = None;
    legacy.resource_version = None;
    legacy.file_count = None;
    legacy.total_size = None;
    let entry = serde_json::to_value(db::history_entry(legacy).ok().unwrap()).unwrap();
    for field in ["version", "resource_version", "file_count", "total_size"] {
        assert!(entry[field].is_null(), "{field}");
    }
    assert!(entry["published_at"].is_string());
    let mut unrecorded = row();
    unrecorded.resource_version = None;
    let entry = serde_json::to_value(db::history_entry(unrecorded).ok().unwrap()).unwrap();
    assert!(entry["resource_version"].is_null() && entry["version"].is_string());
    let max_total = crate::master_registry::MAX_TOTAL as i64;
    type Mutation = fn(&mut HistoryRow);
    let invalid: [(&str, Mutation); 15] = [
        ("version without totals", |r| r.file_count = None),
        ("totals without version", |r| {
            r.version = None;
            r.resource_version = None;
        }),
        ("asset without version", |r| {
            r.version = None;
            r.file_count = None;
            r.total_size = None;
        }),
        ("path version", |r| {
            r.version = Some("../secret-version".into())
        }),
        ("path asset", |r| {
            r.resource_version = Some("../secret-asset".into())
        }),
        ("long version", |r| r.version = Some("v".repeat(257))),
        ("no files", |r| r.file_count = Some(0)),
        ("negative files", |r| r.file_count = Some(-1)),
        ("negative size", |r| r.total_size = Some(-4096)),
        ("size below count", |r| r.total_size = Some(1)),
        ("size over bound", |r| {
            r.total_size = Some(crate::master_registry::MAX_TOTAL as i64 + 1)
        }),
        ("no time", |r| r.published_at = None),
        ("bad time", |r| {
            r.published_at = Some("not-a-time-4455".into())
        }),
        ("sequence", |r| r.id = 0),
        ("hash", |r| r.content_hash = "secret-hash".into()),
    ];
    for (name, mutate) in invalid {
        let mut bad = row();
        mutate(&mut bad);
        match db::history_entry(bad) {
            Err(error @ Error::Integrity) => {
                let text = error.to_string();
                for value in ["secret", "4455", "vvvv", "4096"] {
                    assert!(!text.contains(value), "{name}");
                }
            }
            _ => panic!("{name} accepted"),
        }
    }
    let mut bound = row();
    bound.total_size = Some(max_total);
    assert!(db::history_entry(bound).is_ok());
}
