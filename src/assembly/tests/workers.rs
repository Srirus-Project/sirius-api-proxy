//! The workers of a whole deployment.

use crate::{
    assembly::{fixtures::capture_application_log, prepare_registry, spawn_registry},
    config::{
        fixtures::{notification_policy, registry_owner_config},
        DeploymentConfig,
    },
};
use serde_json::{json, Value};
use sirius_testkit::{
    env::{master_key_env, TempEnv},
    metrics::Metrics,
    sdk::{app_key_env, identity_file},
};
use std::{collections::BTreeSet, path::Path, time::Duration};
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

/// The workers of Master data with a failed pass, by their region, as the metrics name them.
fn failed_in_metrics(metrics: &Metrics) -> BTreeSet<[String; 2]> {
    let runs = metrics.samples("sirius_master_runs_total{");
    let failed = runs
        .iter()
        .filter(|run| run.contains(r#"result="failed""#) && !run.ends_with(" 0"));
    failed
        .map(|run| {
            let labels: Vec<_> = run.split('"').collect();
            [labels[1], labels[3]].map(str::to_owned)
        })
        .collect()
}
/// The same from the application log.
fn failed_in_log(log: &Path) -> BTreeSet<[String; 2]> {
    let text = std::fs::read_to_string(log).unwrap();
    let events = text.lines().map(|line| {
        let event: Value = serde_json::from_str(line).unwrap();
        ["region", "worker"].map(|field| event["fields"][field].as_str().unwrap_or("").to_owned())
    });
    let workers = ["master_", "registry_"];
    events
        .filter(|[_, worker]| workers.iter().any(|kind| worker.starts_with(kind)))
        .collect()
}

/// Whoever is alarmed by a metric looks for the same worker in the log.
#[tokio::test]
async fn the_metrics_and_the_log_have_the_same_names_for_the_workers() {
    let metrics = Metrics::collect();
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("application.log");
    let capture = capture_application_log(&log);
    let nowhere = "http://127.0.0.1:9".to_owned();
    let mut registry = registry_owner_config(nowhere.clone(), root.path().join("registry"));
    registry.notify = Some(notification_policy(nowhere));
    let registry_region = registry.scope.region;
    let registry = prepare_registry(&registry).unwrap();
    let deployment = busy_deployment(root.path()).prepare().unwrap();
    let (stop, stopping) = watch::channel(false);
    let mut tasks = deployment.workers.spawn(&stopping);
    let (owner, notifier) = (registry.owner, registry.notifier);
    tasks.extend(spawn_registry(registry_region, owner, notifier, &stopping));
    let expected = [
        ["hk", "master_git"],
        ["hk", "master_update"],
        ["jp", "master_database"],
        ["jp", "master_notify"],
        ["jp", "master_sync"],
        ["jp", "registry_notify"],
        ["jp", "registry_owner"],
    ];
    let expected = BTreeSet::from(expected.map(|worker| worker.map(str::to_owned)));
    let dispatched = r#"sirius_asset_dispatch_runs_total{region="jp",result="failed"}"#;
    let failed = async {
        while failed_in_metrics(&metrics) != expected || metrics.value(dispatched) == 0.0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let failed = tokio::time::timeout(LIMIT, failed).await;
    assert!(failed.is_ok(), "{:?}", metrics.samples("sirius_"));
    stop.send(true).unwrap();
    for task in tasks {
        tokio::time::timeout(LIMIT, task).await.unwrap().unwrap();
    }
    drop(capture);
    assert_eq!(failed_in_log(&log), expected);
    let histograms = metrics.histograms();
    for (duration, _) in [
        sirius_master_pipeline::metrics::RUN_DURATION,
        sirius_dispatch::metrics::RUN_DURATION,
    ] {
        assert!(histograms.contains(&duration.to_owned()), "{duration}");
    }
}
