//! The Master routes over a database that holds the recorded store.

use super::{
    assert_recorded, contract_scope,
    master_routes::{services, Services, CONTENT_SHA256, OTHER_SHA256, TABLE_SHA256},
    master_store,
};
use crate::{
    master_database as db,
    tests::support::{master_database_config, POSTGRES_TEST_LOCK},
};
use serde_json::{json, Map, Value};

const RECORD: &str = "master-routes-postgres.json";

pub(super) fn test_database() -> db::Config {
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    connection
}
/// Migrates the store into its own scope. The plan never changes, so a second run against the
/// same database finds its receipt and the same rows.
async fn migrated() -> Services {
    let connection = test_database();
    let store = master_store();
    let receipt = db::migrate_history(&connection, store.path(), contract_scope())
        .await
        .unwrap();
    assert_eq!(receipt.publications, 3);
    assert!(receipt.legacy_boundary);
    services(connection).await
}
/// Row numbers depend on what else ran in this database, and the time of the oldest
/// publication, which has none in the store, is the time of the migration.
fn stable(answer: &Value, sequences: &[String]) -> Value {
    match answer {
        Value::String(text) => match sequences.iter().position(|s| s == text) {
            Some(at) => format!("<sequence {}>", sequences.len() - at).into(),
            None => answer.clone(),
        },
        Value::Array(items) => items.iter().map(|v| stable(v, sequences)).collect(),
        Value::Object(fields) => {
            let mut fields: Map<_, _> = fields
                .iter()
                .map(|(name, value)| (name.clone(), stable(value, sequences)))
                .collect();
            if fields.get("version").is_some_and(|v| v == "1.0.0.10")
                && fields.contains_key("published_at")
            {
                fields["published_at"] = "<migration>".into();
            }
            fields.into()
        }
        _ => answer.clone(),
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn database_history_keeps_its_envelope_pages_and_cursors() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let s = migrated().await;
    let page = s.api_database.answer("/history").await;
    let sequences: Vec<String> = page["body"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["sequence"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(sequences.len(), 3);
    let mut row = Map::new();
    for routes in [&s.api_database, &s.registry_postgres] {
        let mut answers = Map::new();
        for (name, path) in [
            ("first_page", "/history".to_owned()),
            ("one_entry", "/history?limit=1".to_owned()),
            ("cursor", format!("/history?before={}", sequences[1])),
        ] {
            answers.insert(name.into(), stable(&routes.answer(&path).await, &sequences));
        }
        // The bounds that differ, now with a database that answers.
        for limit in [100, 101, 200, 201] {
            let answer = routes.answer(&format!("/history?limit={limit}")).await;
            answers.insert(format!("limit_{limit}"), answer["status"].clone());
        }
        row.insert(routes.name.into(), answers.into());
    }
    assert_recorded(RECORD, "history", &row.into());
}

/// The registry names a snapshot after its content and tags the changed body.
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn database_manifests_keep_or_rewrite_the_snapshot_name() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let s = migrated().await;
    let by_hash = format!("/by-hash/{CONTENT_SHA256}/manifest");
    let unknown = format!("/by-hash/{OTHER_SHA256}/manifest");
    let mut row = Map::new();
    row.insert(
        s.api_database.name.into(),
        s.api_database
            .answers(&["/manifest", &by_hash, &unknown])
            .await,
    );
    let snapshot = format!("/snapshots/master-{CONTENT_SHA256}/manifest");
    row.insert(
        s.registry_postgres.name.into(),
        s.registry_postgres
            .answers(&["/manifest", &by_hash, &unknown, &snapshot])
            .await,
    );
    assert_recorded(RECORD, "manifests", &row.into());
}

/// A wrong table hash is unknown content here, not a damaged file.
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn database_tables_keep_their_answer_and_the_hash_mismatch() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let s = migrated().await;
    let table = |hash| format!("/snapshots/master-{CONTENT_SHA256}/tables/MasterSkill/{hash}");
    let row = json!({
        s.api_database.name: s
            .api_database
            .answers(&[format!("/by-hash/{CONTENT_SHA256}/tables/MasterSkill")])
            .await,
        s.registry_postgres.name: s
            .registry_postgres
            .answers(&[table(TABLE_SHA256), table(OTHER_SHA256)])
            .await,
    });
    assert_recorded(RECORD, "tables", &row);
}
