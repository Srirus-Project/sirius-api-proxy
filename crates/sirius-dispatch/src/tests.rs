//! The client, the ledger, the worker and its control. No test needs a game or the program.

mod contracts;
mod control;
mod cycle;
mod failure;
mod jobs;
mod ledger;
mod log;
mod metrics;
mod outbox;
mod polling;
mod submission;
mod supersede;

use crate::{
    config::{Config, Settings, Target},
    failure::FailureCode,
    outbox::Outbox,
    source::SnapshotSource,
};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    future::BoxFuture,
    region::{Platform, Region},
    scope::Scope,
};
use sirius_internal::snapshot::ResourceSnapshot;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

/// The JP release for iOS with one target at each origin. Everything about the full profile is
/// required except a publication.
fn settings(state_directory: &Path, origins: &[&str]) -> Settings {
    let targets = origins.iter().map(|origin| Target {
        user_agent: None,
        origin: (*origin).into(),
        token_env: "NOT_READ_HERE".into(),
        allow_http: true,
        profile: "full".into(),
        profile_revision: "1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    });
    Settings {
        scope: Scope {
            region: Region::Jp,
            environment: "release".into(),
            platform: Platform::Ios,
        },
        policy: Config {
            state_directory: state_directory.into(),
            interval_seconds: 10,
            request_timeout_ms: 5000,
            history_capacity: 100,
            targets: targets.collect(),
        },
        tokens: vec!["updater-token".into(); origins.len()],
    }
}
/// What the game of these settings has in this version.
fn snapshot(resource_version: &str) -> ResourceSnapshot {
    ResourceSnapshot {
        schema_version: 2,
        region: Region::Jp,
        environment: "release".into(),
        platform: "iOS",
        client_version: "1.0.3".into(),
        protocol_version: "1.0.3".into(),
        master_version: None,
        resource_version: resource_version.into(),
        platform_hash: "hash1".into(),
        effective_cdn_root: String::new(),
        credential_ref: String::new(),
        observed_at: chrono::Utc::now(),
        source: "remote",
        catalog_layout: None,
        catalog_url: None,
        bundle_base_url: None,
        cdn_authorization: None,
    }
}
/// The first target has failed to deliver this version, so no cycle has anything to send for it.
fn with_failed_delivery(settings: &Settings, resource_version: &str) {
    let policy = &settings.policy;
    let known = policy.targets[0].identity(&snapshot(resource_version));
    let mut store = Outbox::open(&policy.state_directory, policy.history_capacity).unwrap();
    let known = store.observe(known.unwrap()).unwrap();
    store.fail(&known, FailureCode::JobFailed).unwrap();
}
/// Answers in this order. Then the game says nothing any more, and whoever waits for the end is told.
struct Script(
    Mutex<VecDeque<Result<ResourceSnapshot, AppError>>>,
    Arc<Notify>,
);
impl Script {
    fn answering<const N: usize>(
        answers: [Result<ResourceSnapshot, AppError>; N],
    ) -> (Self, Arc<Notify>) {
        let end = Arc::new(Notify::new());
        (Self(Mutex::new(answers.into()), end.clone()), end)
    }
}
impl SnapshotSource for Script {
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
        let answer = self.0.lock().unwrap().pop_front();
        Box::pin(async {
            match answer {
                Some(answer) => answer,
                None => {
                    self.1.notify_one();
                    std::future::pending().await
                }
            }
        })
    }
}
/// The outcome of a job that did everything for this version.
fn outcome(resource_version: &str) -> Value {
    json!({
        "verification": {
            "region": "jp", "environment": "release", "platform": "iOS",
            "resource_version": resource_version, "platform_hash": "hash1",
            "catalog_sha256": "b".repeat(64), "catalog_verified": true, "full_catalog": true,
        },
        "export": {"full_export": true, "retained": true, "files": 1, "bytes": 10},
        "publication_id": null,
    })
}
