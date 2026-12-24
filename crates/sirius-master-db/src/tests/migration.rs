//! Migration of the file history into the database.

use super::{master_database_config, test_database};
use crate::{
    migrate::migration_plan_digest, migrate_history, publish, Error, MigrationReceipt, Reader,
};
use serde_json::{json, Value};
use sirius_core::{digest::digest, scope::Scope};
use sirius_master::{
    fixtures::{
        history_snapshots, master_fixture, registry_fixture, registry_scope, retention_chain,
        retention_imports, retention_prune,
    },
    history::{committed_history, History},
    import::{import_directory, import_directory_with_resource_version},
    published::PublishedManifest,
    retention_boundary,
    store::current_snapshot,
};
use sirius_testkit::{
    contracts::{directory, vector},
    locks::POSTGRES_TEST_LOCK,
};
use std::time::Duration;

#[tokio::test]
async fn master_database_migration_verifies_committed_chain_before_connection() {
    let cfg = master_database_config();
    let (_root, input, source, _) = registry_fixture();
    let first = current_snapshot(&source).unwrap();
    let (_, decoder, _) = master_fixture();
    import_directory(&input, &source, &decoder).unwrap();
    let head = current_snapshot(&source).unwrap();
    // A valid but uncommitted directory must not be discovered by scanning.
    import_directory(&input, &source, &decoder).unwrap();
    std::fs::write(source.join("CURRENT"), &head).unwrap();
    let chain = committed_history(&source, registry_scope()).unwrap();
    assert_eq!(chain.entries.len(), 2);
    assert_eq!(chain.entries[0].snapshot, head);
    assert_eq!(chain.entries[1].snapshot, first);
    // A corrupt historical table is rejected even though CURRENT itself is valid.
    std::fs::write(source.join(&first).join("MasterFixture.json"), b"{}").unwrap();
    assert!(matches!(
        migrate_history(&cfg, &source, registry_scope()).await,
        Err(Error::Snapshot)
    ));
    // Cycles fail closed rather than silently truncating the migration.
    let publication = source.join(&head).join("publication.json");
    let mut record: Value = serde_json::from_slice(&std::fs::read(&publication).unwrap()).unwrap();
    record["previous_snapshot"] = json!(head);
    std::fs::write(&publication, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(committed_history(&source, registry_scope()).is_err());
    // A legacy head remains an explicit boundary, not a guessed directory chronology.
    std::fs::remove_file(&publication).unwrap();
    let chain = committed_history(&source, registry_scope()).unwrap();
    assert!(chain.legacy_boundary);
    assert_eq!(chain.entries.len(), 1);
}

/// The migration source-plan hash exactly as 1.2.x computed it: the History serialization of
/// that release, which had no `resource_version` in its entries.
fn legacy_migration_plan_digest(history: &History) -> String {
    fn text<T: serde::Serialize + ?Sized>(value: &T) -> String {
        serde_json::to_string(value).unwrap()
    }
    let entries = history
        .entries
        .iter()
        .map(|e| {
            format!(
                r#"{{"snapshot":{},"version":{},"content_sha256":{},"published_at":{},"file_count":{},"total_size":{}}}"#,
                text(&e.snapshot),
                text(&e.version),
                text(&e.content_sha256),
                text(&e.published_at),
                e.file_count,
                e.total_size
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    digest(
        format!(
            r#"{{"schema_version":{},"scope":{},"head":{},"entries":[{entries}],"has_more":{},"next_before":{},"legacy_boundary":{}}}"#,
            history.schema_version,
            text(&history.scope),
            text(&history.head),
            history.has_more,
            text(&history.next_before),
            history.legacy_boundary
        )
        .as_bytes(),
    )
}

#[test]
fn master_database_migration_plan_digest_is_frozen() {
    let (_root, input, source, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    import_directory_with_resource_version(&input, &source, &decoder, Some("asset-7")).unwrap();
    let history = committed_history(&source, registry_scope()).unwrap();
    assert_eq!(history.entries.len(), 2);
    assert_eq!(
        history.entries[0].resource_version.as_deref(),
        Some("asset-7")
    );
    assert!(history.entries[1].resource_version.is_none());
    let plan = migration_plan_digest(&history).unwrap();
    assert_eq!(plan, legacy_migration_plan_digest(&history));
    // The public History shape moved on; the durable receipt format did not.
    assert_ne!(plan, digest(&serde_json::to_vec(&history).unwrap()));
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_migration_atomic_order_retention_replay_and_conflict() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use sqlx::{Connection, Row};
    let cfg = test_database();
    let mut scope = registry_scope();
    scope.environment = format!("migration-{}", uuid::Uuid::new_v4().simple());
    let key = serde_json::to_string(&scope).unwrap();
    let (_root, input, source, _) = registry_fixture();
    let (mut manifest, decoder, _) = master_fixture();
    for version in ["second", "second", "third"] {
        manifest.version = version.into();
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let asset = (version == "third").then_some("migration-asset-3");
        import_directory_with_resource_version(&input, &source, &decoder, asset).unwrap();
    }
    let chain = committed_history(&source, scope.clone()).unwrap();
    assert_eq!(chain.entries.len(), 4);
    assert_eq!(
        chain.entries[0].resource_version.as_deref(),
        Some("migration-asset-3")
    );
    let head = chain.head.clone();
    // Establish schema and a populated unrelated scope; migration must not overwrite it.
    let mut other = scope.clone();
    other.environment.push_str("-other");
    let other_receipt = publish(&cfg, &source, other.clone()).await.unwrap();
    assert!(matches!(
        migrate_history(&cfg, &source, other.clone()).await,
        Err(Error::Integrity)
    ));
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    // The refused migration rolled back its DDL. Create the receipt table via a valid
    // independent migration before injecting a failure in the final transaction write.
    let mut schema_scope = scope.clone();
    schema_scope.environment.push_str("-schema");
    migrate_history(&cfg, &source, schema_scope).await.unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_migrations ADD CONSTRAINT sirius_migration_fixture_reject CHECK (publications < 0) NOT VALID")
        .execute(&mut conn).await.unwrap();
    assert!(matches!(
        migrate_history(&cfg, &source, scope.clone()).await,
        Err(Error::Database)
    ));
    sqlx::query("ALTER TABLE public.sirius_master_migrations DROP CONSTRAINT sirius_migration_fixture_reject")
        .execute(&mut conn).await.unwrap();
    for query in [
        "SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_documents WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_current WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_history WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_migrations WHERE scope=$1",
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(count, 0, "partial migration: {query}");
    }
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    assert!(tokio::time::timeout(
        Duration::from_millis(100),
        migrate_history(&cfg, &source, scope.clone())
    )
    .await
    .is_err());
    lock.rollback().await.unwrap();
    let (a, b) = tokio::join!(
        migrate_history(&cfg, &source, scope.clone()),
        migrate_history(&cfg, &source, scope.clone())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.changed, b.changed);
    assert_eq!(a.source_sha256, b.source_sha256);
    assert_eq!(a.publications, 4);
    // The durable receipt keeps the 1.2 plan format, so scopes migrated by 1.2.x replay.
    let stored: String = sqlx::query_scalar(
        "SELECT source_hash FROM public.sirius_master_migrations WHERE scope=$1",
    )
    .bind(&key)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(stored, legacy_migration_plan_digest(&chain));
    assert_eq!(a.source_sha256, stored);
    let rows = sqlx::query("SELECT content_hash,published_at::text AS at,version,resource_version,file_count,total_size FROM public.sirius_master_history WHERE scope=$1 ORDER BY id DESC")
        .bind(&key).fetch_all(&mut conn).await.unwrap();
    assert_eq!(rows.len(), 4);
    for (row, entry) in rows.iter().zip(&chain.entries) {
        assert_eq!(row.get::<String, _>("content_hash"), entry.content_sha256);
        assert_eq!(
            row.get::<Option<String>, _>("version"),
            Some(entry.version.clone())
        );
        assert_eq!(
            row.get::<Option<String>, _>("resource_version"),
            entry.resource_version
        );
        assert_eq!(
            row.get::<Option<i64>, _>("file_count"),
            Some(entry.file_count as i64)
        );
        assert_eq!(
            row.get::<Option<i64>, _>("total_size"),
            Some(entry.total_size as i64)
        );
        let at: String = row.get("at");
        let parsed = chrono::DateTime::parse_from_str(&at, "%Y-%m-%d %H:%M:%S%.f%#z").unwrap();
        assert_eq!(
            parsed.timestamp_micros(),
            entry.published_at.unwrap().timestamp_micros()
        );
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(count, 2);
    let reader = Reader::new(&cfg).unwrap();
    let page = reader.history(&scope, 20, None).await.unwrap();
    assert_eq!(page.entries.iter().filter(|e| e.retained).count(), 3);
    for (event, entry) in page.entries.iter().zip(&chain.entries) {
        assert_eq!(event.version.as_ref(), Some(&entry.version));
        assert_eq!(event.resource_version, entry.resource_version);
        assert_eq!(
            event.published_at.timestamp_micros(),
            entry.published_at.unwrap().timestamp_micros()
        );
    }
    assert_eq!(current_snapshot(&source).unwrap(), head);
    // A later normal publication advances CURRENT. Replaying the old migration receipt
    // must acknowledge it without rewinding that newer database state.
    manifest.version = "after-migration".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    import_directory(&input, &source, &decoder).unwrap();
    let later = publish(&cfg, &source, scope.clone()).await.unwrap();
    assert!(matches!(
        migrate_history(&cfg, &source, scope.clone()).await,
        Err(Error::Integrity)
    ));
    std::fs::write(source.join("CURRENT"), &head).unwrap();
    assert!(
        !migrate_history(&cfg, &source, scope.clone())
            .await
            .unwrap()
            .changed
    );
    let current: String =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(current, later.content_sha256);
    let other_doc = reader.document(&other, None, None).await.unwrap();
    let other_manifest: PublishedManifest = serde_json::from_slice(&other_doc.bytes).unwrap();
    assert_eq!(other_manifest.content_sha256, other_receipt.content_sha256);
    assert_eq!(
        reader
            .history(&scope, 20, None)
            .await
            .unwrap()
            .entries
            .len(),
        5
    );
}

#[test]
fn retention_is_idempotent_and_off_by_default() {
    let (_root, _input, output, _) = retention_chain(4);
    // Never pruned: no record, no field, and the migration plan digest of 1.2.x.
    assert!(retention_boundary(&output).unwrap().is_none());
    let history = committed_history(&output, registry_scope()).unwrap();
    assert!(!history.retention_boundary);
    assert!(serde_json::to_value(&history)
        .unwrap()
        .get("retention_boundary")
        .is_none());
    assert_eq!(
        migration_plan_digest(&history).unwrap(),
        legacy_migration_plan_digest(&history)
    );
    let receipt = MigrationReceipt {
        head: history.head.clone(),
        source_sha256: "0".repeat(64),
        publications: 4,
        legacy_boundary: false,
        retention_boundary: false,
        changed: true,
    };
    let encoded = serde_json::to_value(&receipt).unwrap();
    assert!(encoded.get("retention_boundary").is_none());
    let decoded: MigrationReceipt = serde_json::from_value(encoded).unwrap();
    assert!(!decoded.retention_boundary);
    assert_eq!(retention_prune(&output, 2), 2);
    let record = output.join("retention.json");
    let (bytes, modified) = (
        std::fs::read(&record).unwrap(),
        std::fs::metadata(&record).unwrap().modified().unwrap(),
    );
    assert_eq!(retention_prune(&output, 2), 0);
    assert_eq!(std::fs::read(&record).unwrap(), bytes);
    assert_eq!(
        std::fs::metadata(&record).unwrap().modified().unwrap(),
        modified
    );
    // A pruned plan differs from any 1.2 plan and records the boundary.
    let pruned = committed_history(&output, registry_scope()).unwrap();
    assert!(pruned.retention_boundary);
    assert_ne!(
        migration_plan_digest(&pruned).unwrap(),
        legacy_migration_plan_digest(&pruned)
    );
    let receipt = MigrationReceipt {
        retention_boundary: true,
        ..receipt
    };
    assert_eq!(
        serde_json::to_value(&receipt).unwrap()["retention_boundary"],
        true
    );
}

#[tokio::test]
async fn retention_migration_uses_retained_window() {
    let (_root, _input, output, chain) = retention_chain(4);
    assert_eq!(retention_prune(&output, 2), 2);
    let history = committed_history(&output, registry_scope()).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[3], &chain[2]]);
    assert!(history.retention_boundary && !history.has_more && !history.legacy_boundary);
    // Source verification passes before any connection is attempted: the failure that
    // follows is the unreachable database, never the source snapshot.
    let mut cfg = master_database_config();
    cfg.port = 9;
    cfg.timeout_seconds = 2;
    let result = migrate_history(&cfg, &output, registry_scope()).await;
    assert!(result.is_err());
    assert!(!matches!(result, Err(Error::Snapshot)));
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_migration_imports_retained_window() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use sqlx::{Connection, Row};
    let mut cfg = test_database();
    cfg.keep_snapshots = 10;
    let mut scope = registry_scope();
    scope.environment = format!("retention-{}", uuid::Uuid::new_v4().simple());
    let key = serde_json::to_string(&scope).unwrap();
    let (_root, input, source, _) = retention_chain(5);
    assert_eq!(retention_prune(&source, 3), 2);
    let chain = committed_history(&source, scope.clone()).unwrap();
    assert_eq!(chain.entries.len(), 3);
    let receipt = migrate_history(&cfg, &source, scope.clone()).await.unwrap();
    assert!(receipt.changed && receipt.retention_boundary && !receipt.legacy_boundary);
    assert_eq!(receipt.publications, 3);
    assert_eq!(
        receipt.source_sha256,
        migration_plan_digest(&chain).unwrap()
    );
    let replay = migrate_history(&cfg, &source, scope.clone()).await.unwrap();
    assert!(!replay.changed && replay.retention_boundary);
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    let rows = sqlx::query("SELECT content_hash,published_at::text AS at FROM public.sirius_master_history WHERE scope=$1 ORDER BY id DESC")
        .bind(&key).fetch_all(&mut conn).await.unwrap();
    assert_eq!(rows.len(), 3);
    for (row, entry) in rows.iter().zip(&chain.entries) {
        assert_eq!(row.get::<String, _>("content_hash"), entry.content_sha256);
        let at: String = row.get("at");
        let parsed = chrono::DateTime::parse_from_str(&at, "%Y-%m-%d %H:%M:%S%.f%#z").unwrap();
        assert_eq!(
            parsed.timestamp_micros(),
            entry.published_at.unwrap().timestamp_micros()
        );
    }
    // Pruning locally after migration changes the plan: a rerun is refused.
    retention_imports(&input, &source, 1);
    assert_eq!(retention_prune(&source, 3), 1);
    assert!(matches!(
        migrate_history(&cfg, &source, scope.clone()).await,
        Err(Error::Integrity)
    ));
}

/// Stored with a migrated scope; replaying `master-db-migrate` compares it.
#[test]
fn migration_plan_digest_matches_the_independent_vector() {
    let vector = vector("migration_plan");
    let scope: Scope = serde_json::from_value(vector["scope"].clone()).unwrap();
    let store = directory().join("master-store");
    let mut history = committed_history(&store, scope).unwrap();
    assert_eq!(history.entries.len(), 3);
    let digest = |history: &History| migration_plan_digest(history).unwrap();
    assert_eq!(digest(&history), vector["sha256"]);
    history.retention_boundary = true;
    assert_eq!(digest(&history), vector["sha256_with_retention_boundary"]);
}
