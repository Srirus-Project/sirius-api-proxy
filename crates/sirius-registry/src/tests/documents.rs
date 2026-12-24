//! What the internal routes of the registry report about its owner and its notifications.

use super::support::{
    notification_policy, prepare_registry, registry_owner_config, standalone_registry_config,
};
use serde_json::{Map, Value};
use sirius_master::fixtures::contract_scope;
use sirius_testkit::{
    contracts::{assert_recorded, master_store, stable},
    http::{get_json, peer_http_server},
    recorder::Recorder,
};
use std::time::Duration;

const RECORD: &str = "status-registry.json";

async fn document(app: &axum::Router, route: &str) -> Value {
    let path = format!("/internal/v1/master-data/{route}");
    let (status, document) = get_json(app, &path, "registry-admin").await;
    assert_eq!(status, 200);
    stable(document)
}
async fn owner_document(app: &axum::Router, status: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let document = document(app, "updater").await;
            if document["status"] == status {
                return document;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

/// An owner that pulls from another registry: pending, ready, failed and stopped.
#[tokio::test]
async fn owner_status_documents_are_recorded() {
    let source = master_store();
    let mut upstream = standalone_registry_config(source.path().to_owned());
    upstream.scope = contract_scope();
    let (origin, server) = peer_http_server(prepare_registry(&upstream).unwrap().router).await;
    let output = tempfile::tempdir().unwrap();
    let mut cfg = registry_owner_config(origin, output.path().join("master"));
    cfg.scope = contract_scope();
    let prepared = prepare_registry(&cfg).unwrap();
    let (app, owner) = (prepared.router, prepared.owner.unwrap());
    let mut documents = Map::new();
    documents.insert("pending".into(), document(&app, "updater").await);
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(owner.clone().run(receiver));
    documents.insert("ready".into(), owner_document(&app, "ready").await);
    server.abort();
    std::fs::remove_file(source.path().join("CURRENT")).unwrap();
    owner.refresh();
    documents.insert("failed".into(), owner_document(&app, "failed").await);
    stop.send(true).unwrap();
    task.await.unwrap();
    documents.insert("stopped".into(), document(&app, "updater").await);
    assert_recorded(RECORD, "owner", &documents.into());
}

/// An owner without a source only verifies and announces what an external writer installed.
#[tokio::test]
async fn local_owner_status_document_is_recorded() {
    let store = master_store();
    let mut cfg = registry_owner_config("https://unused.example".into(), store.path().to_owned());
    cfg.scope = contract_scope();
    cfg.owner.as_mut().unwrap().source = None;
    let prepared = prepare_registry(&cfg).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(prepared.owner.unwrap().run(receiver));
    let ready = owner_document(&prepared.router, "ready").await;
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_recorded(RECORD, "local_owner", &ready);
}

#[tokio::test]
async fn notification_status_documents_are_recorded() {
    let accepting = Recorder::start(202, r#"{"status":"accepted"}"#).await;
    let refusing = Recorder::start(503, "busy").await;
    let store = master_store();
    let mut cfg = registry_owner_config("https://unused.example".into(), store.path().to_owned());
    cfg.scope = contract_scope();
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(accepting.origin.clone()));
    let prepared = prepare_registry(&cfg).unwrap();
    let (app, mut notifier) = (prepared.router, prepared.notifier.unwrap());
    let mut documents = Map::new();
    documents.insert("pending".into(), document(&app, "notifications").await);
    let pointer = store.path().join("CURRENT");
    let snapshot = std::fs::read(&pointer).unwrap();
    std::fs::remove_file(&pointer).unwrap();
    notifier.reconcile().await.unwrap_err();
    documents.insert("unavailable".into(), document(&app, "notifications").await);
    std::fs::write(&pointer, snapshot).unwrap();
    notifier.reconcile().await.unwrap();
    documents.insert("ready".into(), document(&app, "notifications").await);
    notifier.run(tokio::sync::watch::channel(true).1).await;
    documents.insert("stopped".into(), document(&app, "notifications").await);

    let mut target = notification_policy(refusing.origin.clone())
        .targets
        .remove(0);
    target.name = "refusing".into();
    cfg.notify.as_mut().unwrap().targets.push(target);
    let prepared = prepare_registry(&cfg).unwrap();
    let mut notifier = prepared.notifier.unwrap();
    notifier.reconcile().await.unwrap_err();
    documents.insert(
        "retrying".into(),
        document(&prepared.router, "notifications").await,
    );
    assert_recorded(RECORD, "notifications", &documents.into());
}
