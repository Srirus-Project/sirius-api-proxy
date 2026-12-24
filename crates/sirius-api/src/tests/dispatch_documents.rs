//! The administrative documents of the asset dispatcher over the recorded ledger.

use crate::dispatch::router;
use serde_json::{Map, Value};
use sirius_dispatch::{
    control::{channel, handle, DispatchStatus, ObservationStatus, ReconcileStatus},
    outbox::Outbox,
};
use sirius_testkit::{
    contracts::{self, assert_recorded, stable},
    files::copy_tree,
    http::get_json,
};

const RECORD: &str = "status-dispatch.json";
const SUBMITTED: &str = "sirius-07822ca43aba10c37201622069f6772520e8a9cb1b8bf441968a22d099fbe5f3";
const ARCHIVED: &str = "sirius-fbc8a768a36b3c8faf5ed92cf998b291ab0ca24323ca1c426b23b356d247d4fa";
const CAPACITY: usize = 16;

fn ledger(directory: &std::path::Path) -> Outbox {
    copy_tree(
        &contracts::directory().join("asset-updater/ledger"),
        directory,
    );
    Outbox::open(directory, CAPACITY).unwrap()
}
async fn document(app: &axum::Router, path: &str) -> Value {
    let path = format!("/internal/v1/asset-dispatch{path}");
    let (status, document) = get_json(app, &path, "admin").await;
    assert_eq!(status, 200, "{path}");
    document
}

/// `failed_by_code` counts the code `job_failed` and never shows an unknown one.
#[tokio::test]
async fn dispatch_status_documents_are_recorded() {
    let directory = tempfile::tempdir().unwrap();
    let pending = DispatchStatus::pending(&ledger(directory.path()), CAPACITY);
    let at = |second| {
        format!("2026-01-02T03:04:{second:02}Z")
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    };
    let idle = DispatchStatus {
        status: "idle",
        updated_at: at(9),
        last_cycle_at: Some(at(8)),
        next_cycle_at: Some(at(38)),
        last_observation: Some(ObservationStatus {
            at: at(6),
            result: "recorded",
            resource_version: Some("1.3.1".into()),
        }),
        last_reconcile: Some(ReconcileStatus {
            at: at(8),
            result: "completed",
            batch: 3,
            transport_errors: 1,
        }),
        ..pending.clone()
    };
    let mut documents = Map::new();
    for (name, status) in [("pending", pending), ("idle", idle)] {
        let (control, _commands, _publisher) = channel(status);
        let app = router(control, "/internal/v1/asset-dispatch", "admin".into());
        documents.insert(name.into(), stable(document(&app, "/status").await));
    }
    assert_recorded(RECORD, "status", &documents.into());
}

/// The identities and times come from the fixture, so nothing is replaced here.
#[tokio::test]
async fn dispatch_entry_documents_are_recorded() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = ledger(directory.path());
    let (control, mut commands, _publisher) = channel(DispatchStatus::pending(&store, CAPACITY));
    let worker = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            handle(command, &mut store);
        }
    });
    let app = router(control, "/internal/v1/asset-dispatch", "admin".into());
    let mut documents = Map::new();
    for path in [
        "/entries".to_owned(),
        "/entries?limit=1".to_owned(),
        format!("/entries/{SUBMITTED}"),
        format!("/entries/{ARCHIVED}"),
    ] {
        documents.insert(path.clone(), document(&app, &path).await);
    }
    drop(app);
    worker.await.unwrap();
    assert_recorded(RECORD, "entries", &documents.into());
}
