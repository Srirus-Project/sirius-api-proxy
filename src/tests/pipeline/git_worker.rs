//! The Git worker of a region and its configuration.

#[cfg(unix)]
use crate::tests::support::{master_fixture, wait_git_status};
use crate::{
    client::GameClient,
    tests::support::{
        config, git_output, install_plain_master, peer_http_server, regional_config,
        registry_fixture, registry_scope,
    },
};
#[cfg(unix)]
use serde_json::json;
use serde_json::Value;
use std::{sync::Arc, time::Duration};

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
    let mut cfg = config();
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
            proxy_url_env: None,
            url: url::Url::from_directory_path(&remote).unwrap().to_string(),
            authorization_env: None,
            allow_file: true,
            allow_http: false,
        }),
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    let first = wait_git_status(&game, "ready", None).await;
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
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    let failed = wait_git_status(&game, "failed", None).await;
    assert_eq!(failed["last_success"], first["last_success"]);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    std::fs::remove_file(hook).unwrap();
    // No wake notification: actual interval retry must recover the existing local commit.
    let recovered = wait_git_status(&game, "ready", first["last_success"]["commit"].as_str()).await;
    assert_eq!(recovered["last_success"]["changed"], false);
    assert_eq!(recovered["last_success"]["remote_verified"], true);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[cfg(unix)]
#[test]
fn master_git_worker_rejects_credential_scope_reuse_and_invalid_configuration() {
    use base64::Engine;
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    let name = format!("SIRIUS_GIT_WORKER_{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source);
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
            proxy_url_env: None,
            url: "https://git.example/repo.git".into(),
            authorization_env: Some(name.clone()),
            allow_file: false,
            allow_http: false,
        }),
    });
    for value in [
        "Authorization: Bearer public-jp".to_owned(),
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:internal-jp")
        ),
        "Authorization: Basic malformed".to_owned(),
    ] {
        std::env::set_var(&name, value);
        assert!(crate::master_git_worker::validate_tokens(&[&cfg]).is_err());
    }
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    assert!(crate::master_git_worker::validate_tokens(&[&cfg]).is_ok());
    assert!(cfg.validate().is_ok());
    let mut other = regional_config(crate::region::Region::En);
    let other_name = format!("SIRIUS_GIT_OTHER_{}", uuid::Uuid::new_v4().simple());
    other.master_git = cfg.master_git.clone();
    other
        .master_git
        .as_mut()
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .authorization_env = Some(other_name.clone());
    std::env::set_var(
        &other_name,
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:independent-git-fixture")
        ),
    );
    assert!(crate::master_git_worker::validate_tokens(&[&cfg, &other]).is_err());
    other.master_git = None;
    std::env::set_var(&name, "Authorization: Bearer internal-en");
    assert!(crate::master_git_worker::validate_tokens(&[&cfg, &other]).is_err());
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    std::env::remove_var(other_name);
    cfg.master_git.as_mut().unwrap().interval_seconds = 86401;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 9;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 10;
    let game = GameClient::new(cfg.clone()).unwrap();
    for (timeout, valid) in [(9, false), (10, true), (600, true), (601, false)] {
        cfg.master_git.as_mut().unwrap().timeout_seconds = timeout;
        assert_eq!(cfg.validate().is_ok(), valid, "{timeout}");
        assert_eq!(GameClient::new(cfg.clone()).is_ok(), valid, "{timeout}");
        let game = game.clone();
        assert_eq!(
            crate::master_git_worker::Worker::new(&cfg, game).is_ok(),
            valid,
            "{timeout}"
        );
    }
    cfg.master_git.as_mut().unwrap().timeout_seconds = 120;
    cfg.master_directory = None;
    assert!(cfg.validate().is_err());
    std::env::remove_var(name);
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
    let mut cfg = config();
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
            proxy_url_env: None,
            url: format!("{origin}/repository.git"),
            authorization_env: None,
            allow_file: false,
            allow_http: true,
        }),
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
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
    assert_eq!(game.master_git_status().await["status"], "stopped");
    assert_eq!(game.master_git_status().await["last_success"], Value::Null);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    // Cancellation must also release the managed-state lock for restart recovery.
    assert!(
        crate::master_git::commit(&source, &root.path().join("git"), registry_scope())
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
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: crate::master_git::Layout::IndentedRoot,
        branch: "main".into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 86400,
        timeout_seconds: 120,
        remote: None,
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let mut worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
    assert!(matches!(
        worker.update_once().await,
        Err(crate::master_git::Error::AssetVersion)
    ));
    let status = game.master_git_status().await;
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
    assert_eq!(game.master_git_status().await["status"], "ready");
    assert_eq!(
        git_output(&repository, &["show", "main:version.json"]).unwrap(),
        "{\n  \"dataVersion\": \"3.0.1\",\n  \"assetVersion\": \"a-3\"\n}\n"
    );
}

#[test]
fn master_git_layout_and_branch_configuration_is_strict_and_defaults_to_native() {
    use crate::master_git_worker::Config as GitConfig;
    let parsed: GitConfig = yaml_serde::from_str("state_directory: ./git\n").unwrap();
    assert_eq!(parsed.layout, crate::master_git::Layout::Native);
    assert_eq!(parsed.branch, "master-data");
    assert_eq!(parsed.options(), crate::master_git::Options::default());
    let parsed: GitConfig =
        yaml_serde::from_str("state_directory: ./git\nlayout: indented_root\nbranch: main\n")
            .unwrap();
    assert_eq!(parsed.layout, crate::master_git::Layout::IndentedRoot);
    assert_eq!(parsed.branch, "main");
    for invalid in [
        "state_directory: ./git\nlayout: pretty\n",
        "state_directory: ./git\nlayout: IndentedRoot\n",
        "state_directory: ./git\nbranches: main\n",
    ] {
        assert!(
            yaml_serde::from_str::<GitConfig>(invalid).is_err(),
            "{invalid}"
        );
    }
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(source);
    cfg.master_git = Some(parsed);
    cfg.master_git.as_mut().unwrap().state_directory = root.path().join("git");
    assert!(cfg.validate().is_ok());
    for branch in ["feature/x-1.2", "a_b"] {
        cfg.master_git.as_mut().unwrap().branch = branch.into();
        assert!(cfg.validate().is_ok(), "{branch}");
    }
    for branch in [
        "",
        "refs/heads/../x",
        "main.lock",
        "main\n",
        "a:b",
        "a@{1}",
        "a*",
    ] {
        cfg.master_git.as_mut().unwrap().branch = branch.into();
        assert!(cfg.validate().is_err(), "{branch:?}");
    }
}
