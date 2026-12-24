//! What the internal routes of the API report about its Master workers.

#[cfg(unix)]
use crate::assembly::fixtures::region_git_worker;
use crate::{
    assembly::{
        fixtures::{
            api_region, idle_region, master_updater, region_database_worker, region_syncer,
        },
        prepare_registry,
    },
    config::{
        fixtures::{
            master_sync_settings, regional_config, remote_master_config,
            standalone_registry_config, test_database,
        },
        Config,
    },
};
use axum::Router;
use serde_json::{Map, Value};
use sirius_api::fixtures::ServedRegion;
use sirius_core::region::Region;
use sirius_master::fixtures::{contract_scope, master_fixture, remote_master_manifest};
use sirius_master_pipeline::database_stage;
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    contracts::{assert_recorded, master_store, stable},
    game_server::{fixture, Reply},
    http::peer_http_server,
    locks::POSTGRES_TEST_LOCK,
    replies::{grpc_reply, maintenance_reply},
};
use std::sync::Arc;

use super::master_routes::unreachable_database;

const RECORD: &str = "status-workers.json";

/// The documents of one route, in the order in which a worker reports them.
struct Reports {
    routes: Router,
    route: &'static str,
    documents: Map<String, Value>,
}
impl Reports {
    fn new(region: &ServedRegion, route: &'static str) -> Self {
        Self {
            routes: region.router("api", "internal"),
            route,
            documents: Map::new(),
        }
    }
    async fn keep(&mut self, name: &str) {
        let path = format!("/internal/v1/master-data/{}", self.route);
        let (status, document) =
            sirius_testkit::http::get_json(&self.routes, &path, "internal").await;
        assert_eq!(status, 200);
        self.documents.insert(name.into(), stable(document));
    }
    fn check(self, section: &str) {
        assert_recorded(RECORD, section, &self.documents.into());
    }
}
/// Polls an update exactly once and drops it: it has reported its start and waits for the first
/// answer. A timeout of zero would poll it again until the timer fires, so it could end first.
async fn begin(update: impl std::future::Future) {
    let mut update = std::pin::pin!(update);
    assert!(futures::poll!(update.as_mut()).is_pending());
}
/// A receiver that already asks a worker to stop.
fn stopped() -> tokio::sync::watch::Receiver<bool> {
    tokio::sync::watch::channel(true).1
}
fn store_config(store: &std::path::Path) -> Config {
    let mut cfg = regional_config(Region::Jp);
    cfg.environment = contract_scope().environment;
    cfg.master_directory = Some(store.to_owned());
    cfg
}

#[tokio::test]
async fn updater_status_documents_are_recorded() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let version = || Reply::version().header("x-asset-version", r#"{"version":"1.3.1","iOS":"h"}"#);
    // The last update is dropped while it waits, but its request may still arrive.
    let unanswered = Reply {
        gate: Some(Arc::new(tokio::sync::Semaphore::new(0))),
        ..version()
    };
    let game = fixture(vec![
        version(),
        version(),
        version(),
        grpc_reply("13"),
        maintenance_reply("2"),
        unanswered,
    ])
    .await;
    let cfg = remote_master_config(&cdn, root.path());
    let region = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &region).unwrap();
    let mut reports = Reports::new(&region, "updater");
    reports.keep("pending").await;
    updater.update_once().await.unwrap();
    reports.keep("updated").await;
    updater.update_once().await.unwrap();
    reports.keep("unchanged").await;
    updater.update_once().await.unwrap_err();
    reports.keep("failed").await;
    updater.update_once().await.unwrap_err();
    reports.keep("maintenance").await;
    begin(updater.update_once()).await;
    reports.keep("running").await;
    reports.check("updater");
}

#[tokio::test]
async fn sync_status_documents_are_recorded() {
    let owner = master_store();
    let mut registry = standalone_registry_config(owner.path().to_owned());
    registry.scope = contract_scope();
    let (origin, server) = peer_http_server(prepare_registry(&registry).unwrap().router).await;
    let consumer = tempfile::tempdir().unwrap();
    let mut cfg = store_config(consumer.path());
    cfg.master_sync = Some(master_sync_settings(origin));
    let region = idle_region(&cfg);
    let syncer = region_syncer(&cfg, region.hub.clone());
    let mut reports = Reports::new(&region, "updater");
    reports.keep("pending").await;
    begin(syncer.update_once()).await;
    reports.keep("running").await;
    syncer.update_once().await.unwrap();
    reports.keep("updated").await;
    syncer.update_once().await.unwrap();
    reports.keep("unchanged").await;
    server.abort();
    std::fs::remove_file(owner.path().join("CURRENT")).unwrap();
    syncer.update_once().await.unwrap_err();
    reports.keep("failed").await;
    reports.check("sync");
}

/// The Git tests of this repository run where the service runs Git itself.
#[cfg(unix)]
#[tokio::test]
async fn git_status_documents_are_recorded() {
    let store = master_store();
    let state = tempfile::tempdir().unwrap();
    let mut cfg = store_config(store.path());
    cfg.master_git = Some(
        yaml_serde::from_str(&format!(
            "state_directory: {}",
            state.path().join("git").display()
        ))
        .unwrap(),
    );
    let region = idle_region(&cfg);
    let mut worker = region_git_worker(&cfg, region.hub.clone());
    let mut reports = Reports::new(&region, "git");
    reports.keep("pending").await;
    let pointer = store.path().join("CURRENT");
    let snapshot = std::fs::read(&pointer).unwrap();
    std::fs::remove_file(&pointer).unwrap();
    assert!(worker.update_once().await.is_err());
    reports.keep("failed_first").await;
    std::fs::write(&pointer, snapshot).unwrap();
    worker.update_once().await.unwrap();
    reports.keep("ready").await;
    begin(worker.update_once()).await;
    reports.keep("running").await;
    worker.run(stopped()).await;
    reports.keep("stopped").await;
    reports.check("git");
}

fn database_worker(
    cfg: &mut Config,
    connection: sirius_master_db::Config,
) -> (ServedRegion, database_stage::Worker) {
    cfg.master_database = Some(database_stage::Config {
        connection,
        interval_seconds: 3600,
    });
    let region = idle_region(cfg);
    let hub = region.hub.clone();
    let worker = region_database_worker(cfg, hub);
    (region, worker)
}

#[tokio::test]
async fn database_status_documents_without_a_database_are_recorded() {
    let store = master_store();
    let mut cfg = store_config(store.path());
    let (region, mut worker) = database_worker(&mut cfg, unreachable_database());
    let mut reports = Reports::new(&region, "database");
    reports.keep("pending").await;
    begin(worker.update_once()).await;
    reports.keep("running").await;
    std::fs::remove_file(store.path().join("CURRENT")).unwrap();
    assert!(worker.update_once().await.is_err());
    reports.keep("failed_first").await;
    worker.run(stopped()).await;
    reports.keep("stopped").await;
    reports.check("database");
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn database_status_documents_after_a_publication_are_recorded() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let store = master_store();
    let mut cfg = store_config(store.path());
    cfg.environment = format!("contract-{}", uuid::Uuid::new_v4().simple());
    let (region, mut worker) = database_worker(&mut cfg, test_database());
    let mut reports = Reports::new(&region, "database");
    worker.update_once().await.unwrap();
    reports.keep("changed").await;
    worker.update_once().await.unwrap();
    reports.keep("unchanged").await;
    std::fs::remove_file(store.path().join("CURRENT")).unwrap();
    assert!(worker.update_once().await.is_err());
    reports.keep("failed").await;
    worker.run(stopped()).await;
    reports.keep("stopped").await;
    // The scope of this run is part of the content hash.
    for document in reports.documents.values_mut() {
        let hash = document["last_success"]["content_sha256"].take();
        assert!(sirius_core::digest::hash_valid(hash.as_str().unwrap()));
    }
    reports.check("database_published");
}
