//! The Git worker with a store, a state directory and a remote.

use crate::{
    git_stage::{Config, Settings, Worker},
    hub::PublicationHub,
};
use serde_json::Value;
use sirius_master::fixtures::{install_plain_master, registry_fixture, registry_scope};
use sirius_master_git as git;
use sirius_testkit::{git::git_output, http::peer_http_server};
use std::{path::Path, sync::Arc, time::Duration};
#[cfg(unix)]
use {
    crate::fixtures::wait_git_status,
    serde_json::json,
    sirius_master::{fixtures::master_fixture, import::import_directory},
};

/// Publishes to `state` and, if there is one, to `remote`, every ten seconds.
fn policy(state: &Path, remote: Option<git::Remote>) -> Config {
    Config {
        layout: Default::default(),
        branch: git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: state.into(),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote,
    }
}
fn worker(policy: Config, snapshots: &Path) -> (Worker, Arc<PublicationHub>) {
    let hub = super::support::hub();
    let settings = Settings {
        policy,
        scope: registry_scope(),
        directory: snapshots.into(),
    };
    (Worker::new(settings, hub.clone()).unwrap(), hub)
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_worker_periodically_retries_rejected_push_preserving_installed_master() {
    use std::os::unix::fs::PermissionsExt;
    let (root, input, source, _) = registry_fixture();
    let remote = root.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&remote)
        .status()
        .unwrap()
        .success());
    let destination = git::Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(&remote).unwrap().to_string(),
        authorization_env: None,
        allow_file: true,
        allow_http: false,
    };
    let policy = policy(&root.path().join("git"), Some(destination));
    let (worker, hub) = worker(policy, &source);
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    let first = wait_git_status(&hub, "ready", None).await;
    assert_eq!(first["last_success"]["remote_verified"], true);
    let hook = remote.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "retry-worker".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    import_directory(&input, &source, &decoder).unwrap();
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    hub.record_update(json!({"status":"ready","result":{"action":"updated"}}));
    let failed = wait_git_status(&hub, "failed", None).await;
    assert_eq!(failed["last_success"], first["last_success"]);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    std::fs::remove_file(hook).unwrap();
    // No wake notification: actual interval retry must recover the existing local commit.
    let recovered = wait_git_status(&hub, "ready", first["last_success"]["commit"].as_str()).await;
    assert_eq!(recovered["last_success"]["changed"], false);
    assert_eq!(recovered["last_success"]["remote_verified"], true);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_worker_shutdown_cancels_stalled_remote_request() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let app = axum::Router::new().fallback({
        let entered = entered.clone();
        move || {
            let entered = entered.clone();
            async move {
                entered.notify_one();
                tokio::time::sleep(Duration::from_secs(60)).await;
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let (root, _, source, _) = registry_fixture();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let destination = git::Remote {
        proxy_url_env: None,
        url: format!("{origin}/repository.git"),
        authorization_env: None,
        allow_file: false,
        allow_http: true,
    };
    let policy = policy(&root.path().join("git"), Some(destination));
    let (worker, hub) = worker(policy, &source);
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    // Reaching the stalled remote spawns several Git processes (init, refs, git-remote-http);
    // Windows process startup under the parallel release suite can exceed 5 s. Only the
    // shutdown bound below is the property under test.
    tokio::time::timeout(Duration::from_secs(30), entered.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hub.git_status()["status"], "stopped");
    assert_eq!(hub.git_status()["last_success"], Value::Null);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    // Cancellation must also release the managed-state lock for restart recovery.
    assert!(
        git::commit(&source, &root.path().join("git"), registry_scope())
            .await
            .is_ok()
    );
    server.abort();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_worker_reports_missing_asset_version_and_retries_after_installation() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    install_plain_master(&source, "3.0.0", None, &[("MasterA", b"[]")]);
    let policy = Config {
        layout: git::Layout::IndentedRoot,
        branch: "main".into(),
        interval_seconds: 86400,
        ..policy(&root.path().join("git"), None)
    };
    let (mut worker, hub) = worker(policy, &source);
    assert!(matches!(
        worker.update_once().await,
        Err(git::Error::AssetVersion)
    ));
    let status = hub.git_status();
    assert_eq!(status["status"], "failed");
    assert_eq!(status["error_code"], "asset_version_unavailable");
    let repository = root.path().join("git/repository.git");
    assert_eq!(
        git_output(&repository, &["for-each-ref"]).unwrap_or_default(),
        ""
    );
    install_plain_master(&source, "3.0.1", Some("a-3"), &[("MasterA", b"[]")]);
    let receipt = worker.update_once().await.unwrap();
    assert!(receipt.changed);
    assert_eq!(hub.git_status()["status"], "ready");
    assert_eq!(
        git_output(&repository, &["show", "main:version.json"]).unwrap(),
        "{\n  \"dataVersion\": \"3.0.1\",\n  \"assetVersion\": \"a-3\"\n}\n"
    );
}
