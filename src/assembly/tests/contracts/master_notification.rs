//! What each service announces to its consumers, and the request that carries it.

use super::master_routes::unreachable_database;
use crate::{
    assembly::{fixtures::region_notifier, prepare_registry},
    config::fixtures::{
        notification_policy, publication_hub, regional_config, registry_owner_config,
        standalone_registry_config, test_database,
    },
};
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_master::fixtures::contract_scope;
use sirius_master_pipeline::database_stage;
use sirius_registry::Backend;
use sirius_testkit::{
    contracts::{assert_recorded, master_store},
    locks::POSTGRES_TEST_LOCK,
    recorder::Recorder,
};
use std::path::Path;

const RECORD: &str = "master-notifications.json";

async fn consumer() -> Recorder {
    Recorder::start(202, r#"{"status":"accepted"}"#).await
}

/// The announcement of a registry with this backend, made once.
async fn registry_announcement(backend: Backend) -> (Result<usize, &'static str>, Value) {
    let consumer = consumer().await;
    let mut cfg = standalone_registry_config("unused".into());
    cfg.scope = contract_scope();
    cfg.backend = backend;
    cfg.notify = Some(notification_policy(consumer.origin.clone()));
    let mut notifier = prepare_registry(&cfg).unwrap().notifier.unwrap();
    let result = notifier.reconcile().await;
    (result, consumer.received())
}
fn files(directory: &Path) -> Backend {
    Backend::Files {
        directory: directory.to_owned(),
    }
}

/// The API reads the installed snapshot, whatever its database holds.
#[tokio::test]
async fn api_announces_the_installed_snapshot() {
    let store = master_store();
    let consumer = consumer().await;
    let mut cfg = regional_config(Region::Jp);
    cfg.environment = contract_scope().environment;
    cfg.master_directory = Some(store.path().to_owned());
    cfg.master_database = Some(database_stage::Config {
        connection: unreachable_database(),
        interval_seconds: 3600,
    });
    cfg.master_notify = Some(notification_policy(consumer.origin.clone()));
    let mut worker = region_notifier(&cfg, publication_hub(&cfg));
    assert_eq!(worker.reconcile().await.unwrap(), 1);
    assert_recorded(RECORD, "api", &consumer.received());
}

/// The registry announces what it serves: here the directory, and nothing at all while its
/// database does not answer.
#[tokio::test]
async fn registry_announces_only_what_it_serves() {
    let store = master_store();
    let (result, received) = registry_announcement(files(store.path())).await;
    assert_eq!(result, Ok(1));
    assert_recorded(RECORD, "registry_files", &received);
    let (result, received) = registry_announcement(Backend::Postgres {
        connection: unreachable_database(),
    })
    .await;
    assert_eq!(result, Err("served_state_unavailable"));
    assert_eq!(received, json!([]));
}

/// The database holds an older publication than the local store of the same registry.
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn registry_announces_the_content_of_its_database() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let store = master_store();
    let pointer = store.path().join("CURRENT");
    let newest = std::fs::read(&pointer).unwrap();
    std::fs::write(&pointer, "master-00000000000000000000000000000002").unwrap();
    let mut scope = contract_scope();
    scope.environment = "contract-notify".into();
    let connection = test_database();
    sirius_master_db::publish(&connection, store.path(), scope.clone())
        .await
        .unwrap();
    std::fs::write(&pointer, newest).unwrap();
    let consumer = consumer().await;
    let mut cfg = registry_owner_config("https://owner.example".into(), "unused".into());
    cfg.scope = scope;
    cfg.owner.as_mut().unwrap().staging_directory = Some(store.path().to_owned());
    cfg.backend = Backend::Postgres { connection };
    cfg.notify = Some(notification_policy(consumer.origin.clone()));
    let mut notifier = prepare_registry(&cfg).unwrap().notifier.unwrap();
    assert_eq!(notifier.reconcile().await, Ok(1));
    assert_recorded(RECORD, "registry_postgres", &consumer.received());
}
