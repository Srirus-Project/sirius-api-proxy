//! The workers of a whole deployment.

use crate::config::DeploymentConfig;
use serde_json::{json, Value};
use sirius_testkit::{
    env::{master_key_env, TempEnv},
    sdk::{app_key_env, identity_file},
};
use std::{path::Path, time::Duration};
use tokio::sync::watch;

const LIMIT: Duration = Duration::from_secs(30);

/// JP and HK with every worker that a region can have. None of them can reach anything.
fn busy_deployment(root: &Path) -> DeploymentConfig {
    let variable = |value: &str| TempEnv::new("SIRIUS_TEST_SERVICES", value).keep();
    let (key_hex_env, iv_hex_env) = master_key_env();
    let nowhere = "http://127.0.0.1:9";
    let region = |name: &str, workers: Value| {
        let mut config = json!({
            "region": name,
            "environment": "release",
            "endpoint": "https://game.example.invalid",
            "client_version": "1.0.3",
            "api_token_env": variable(&format!("public-{name}")),
            "internal_token_env": variable(&format!("internal-{name}")),
            "default_cdn_root": "https://cdn.example.invalid",
            "cdn_credential_env": {},
            "master_directory": root.join(name),
        });
        let keys = config.as_object_mut().unwrap();
        keys.extend(workers.as_object().unwrap().clone());
        config
    };
    let jp = json!({
        "cdn_credential_env": {"https://cdn.example.invalid": variable("cdn")},
        "master_sync": {
            "origin": nowhere,
            "allow_http": true,
            "token_env": variable("owner"),
            "interval_seconds": 60,
        },
        "master_notify": {
            "targets": [{
                "name": "consumer",
                "origin": nowhere,
                "allow_http": true,
                "token_env": variable("consumer"),
            }],
        },
        "master_database": {
            "connection": {
                "host": "127.0.0.1",
                "database": "master",
                "username": "publisher",
                "password_env": variable("database"),
            },
            "interval_seconds": 60,
        },
        "asset_dispatch": {
            "state_directory": root.join("dispatch"),
            "interval_seconds": 60,
            "request_timeout_ms": 1000,
            "history_capacity": 10,
            "targets": [{
                "origin": nowhere,
                "allow_http": true,
                "token_env": variable("updater"),
                "profile": "full",
                "profile_revision": "1",
                "require_full_catalog": true,
                "require_full_export": true,
                "require_publication": false,
            }],
        },
    });
    let hk = json!({
        "master_update": {
            "cdn_authorization": "none",
            "key_hex_env": key_hex_env,
            "iv_hex_env": iv_hex_env,
            "interval_seconds": 60,
        },
        "master_git": {"state_directory": root.join("git")},
        "accounts": [{"name": "guest", "global_identity_file": identity_file(root, json!({}))}],
        "global_login": {"sdk_app_key_env": app_key_env()},
    });
    let deployment = json!({
        "listen": "127.0.0.1:0",
        "regions": {"jp": region("jp", jp), "hk": region("hk", hk)},
    });
    DeploymentConfig::parse(&deployment.to_string()).unwrap()
}

#[tokio::test]
async fn every_configured_worker_is_started_and_ends_when_asked() {
    let root = tempfile::tempdir().unwrap();
    let workers = busy_deployment(root.path()).prepare().unwrap().workers;
    let kinds = [
        workers.updaters.len(),
        workers.syncers.len(),
        workers.asset_dispatchers.len(),
        workers.notifiers.len(),
        workers.git_publishers.len(),
        workers.sdk_keepalives.len(),
        workers.database_publishers.len(),
    ];
    assert_eq!(kinds, [1; 7]);
    // Asked before they start, so that none of them does any work.
    let (stop, stopping) = watch::channel(false);
    stop.send(true).unwrap();
    let tasks = workers.spawn(&stopping);
    assert_eq!(tasks.len(), kinds.len());
    for task in tasks {
        tokio::time::timeout(LIMIT, task).await.unwrap().unwrap();
    }
}
