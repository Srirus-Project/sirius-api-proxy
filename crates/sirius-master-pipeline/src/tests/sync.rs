//! Synchronization from a Master owner: its deadline, and what it says about a failure.

use super::support::hub;
use crate::{
    fixtures::sync_policy,
    hub::PublicationHub,
    sync::{Error, Settings, Syncer},
};
use axum::{
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json, Router,
};
use futures::FutureExt;
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_master::{
    fixtures::{registry_fixture, registry_scope},
    published::{manifest, table},
    store::WriterLock,
};
use sirius_testkit::{capture::lines, env::TempEnv, http::peer_http_server};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[tokio::test]
async fn master_sync_whole_deadline_bounds_stalled_owner_and_preserves_current() {
    let (_root, _input, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let (origin, server) = peer_http_server(axum::Router::new().fallback(|| async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        axum::Json(serde_json::json!({}))
    }))
    .await;
    let token = TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep();
    let mut policy = sync_policy(origin, token);
    policy.timeout_seconds = 1;
    policy.request_timeout_ms = 5000;
    let settings = Settings {
        token: policy.token().unwrap(),
        policy,
        scope: registry_scope(),
        directory: output.clone(),
        retention: None,
    };
    let syncer = Syncer::new(settings, Some(hub())).unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(syncer.update_once().await, Err(Error::Timeout)));
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    assert!(WriterLock::acquire(&output).is_ok());
    server.abort();
}

/// How the owner of a test answers.
#[derive(Clone, Copy)]
enum Mode {
    Healthy,
    Down,
    /// Its manifest is JSON, but no manifest.
    Nonsense,
    /// Its tables are not those of its manifest.
    WrongTables,
}
/// An owner of the snapshots in `output`.
async fn owner(output: PathBuf) -> (String, Arc<Mutex<Mode>>) {
    let mode = Arc::new(Mutex::new(Mode::Healthy));
    let current = mode.clone();
    let answer = move |request: Request| {
        let mode = *current.lock().unwrap();
        let path: Vec<_> = request.uri().path().split('/').collect();
        let response = match (mode, &path[..]) {
            (Mode::Down, _) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            (Mode::Nonsense, _) => Json(json!({})).into_response(),
            (_, [.., "manifest"]) => {
                document(manifest(&output, None, registry_scope()).unwrap().bytes)
            }
            (Mode::WrongTables, _) => Json(json!([])).into_response(),
            (_, [.., snapshot, "tables", name, hash]) => {
                let table = table(&output, Region::Jp, snapshot, name, hash);
                document(table.unwrap().bytes)
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        };
        std::future::ready(response)
    };
    let (origin, _) = peer_http_server(Router::new().fallback(answer)).await;
    (origin, mode)
}
fn document(bytes: Vec<u8>) -> Response {
    ([("content-type", "application/json")], bytes).into_response()
}
fn syncer(origin: &str, directory: &Path) -> (Arc<Syncer>, Arc<PublicationHub>) {
    let token = TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep();
    let policy = sync_policy(origin.into(), token);
    let settings = Settings {
        token: policy.token().unwrap(),
        policy,
        scope: registry_scope(),
        directory: directory.into(),
        retention: None,
    };
    let hub = hub();
    (Syncer::new(settings, Some(hub.clone())).unwrap(), hub)
}

#[tokio::test]
async fn a_failed_synchronization_keeps_the_last_success_and_names_its_cause() {
    let (_root, _input, output, _) = registry_fixture();
    let (origin, mode) = owner(output).await;
    let consumer = tempfile::tempdir().unwrap();
    let (syncer, hub) = syncer(&origin, consumer.path());
    let failure = |status: &Value| {
        let error = &status["last_error"];
        [&error["step"], &error["code"], &status["error"]].map(|v| v.as_str().unwrap().to_owned())
    };

    *mode.lock().unwrap() = Mode::WrongTables;
    syncer.update_once().await.unwrap_err();
    let integrity = "Master owner manifest or file integrity failed";
    let status = hub.update_status();
    assert_eq!(failure(&status), ["download", "integrity", integrity]);
    assert!(status["last_success_at"].is_null());

    *mode.lock().unwrap() = Mode::Healthy;
    let result = syncer.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert!(hub.installed_for_git().now_or_never().is_some());
    let success = hub.update_status();
    assert_eq!(success["mode"], "sync");
    assert_eq!(success["consecutive_failures"], 0);
    assert_eq!(success["last_success_at"], success["completed_at"]);

    let request = "Master owner request failed";
    let store = "Master consumer storage failed";
    let mut writer = None;
    for (failures, (next, cause)) in [
        (Mode::Down, ["manifest", "request_failed", request]),
        (Mode::Nonsense, ["manifest", "integrity", integrity]),
        // Another writer of the same directory.
        (Mode::Healthy, ["lock", "writer_busy", store]),
    ]
    .into_iter()
    .enumerate()
    {
        *mode.lock().unwrap() = next;
        if matches!(next, Mode::Healthy) {
            writer = Some(WriterLock::acquire(consumer.path()).unwrap());
        }
        syncer.update_once().await.unwrap_err();
        let status = hub.update_status();
        assert_eq!(status["status"], "failed");
        assert_eq!(failure(&status), cause);
        assert_eq!(status["consecutive_failures"], failures + 1);
        assert_eq!(status["last_success_at"], success["completed_at"]);
        let text = status.to_string();
        assert!(!text.contains(&origin) && !text.contains(consumer.path().to_str().unwrap()));
    }
    drop(writer);
    assert_eq!(syncer.update_once().await.unwrap()["action"], "unchanged");
    assert!(hub.installed_for_git().now_or_never().is_none());
    assert_eq!(hub.update_status()["consecutive_failures"], 0);
}

#[tokio::test]
async fn the_log_has_the_cause_of_a_failed_synchronization() {
    let (_root, _input, output, _) = registry_fixture();
    let (origin, mode) = owner(output).await;
    *mode.lock().unwrap() = Mode::Down;
    let consumer = tempfile::tempdir().unwrap();
    let (syncer, hub) = syncer(&origin, consumer.path());
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let lines = lines(async {
        let failed = async {
            while hub.update_status()["status"] != "failed" {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            stop.send_replace(true);
        };
        tokio::join!(syncer.run(stopping), failed);
    })
    .await;
    assert_eq!(
        lines,
        [
            r#"WARN sirius_master_pipeline::sync::worker: Master sync failed; installed snapshot retained event="master_sync_failed" error_code="request_failed" stage="manifest""#
        ]
    );
}
