//! The client, the ledger, the worker and its control. No test needs a game or the program.

mod contracts;
mod control;
mod cycle;
mod failure;
mod jobs;
mod ledger;
mod log;
mod outbox;
mod polling;
mod submission;
mod supersede;

use crate::config::{Config, Settings, Target};
use serde_json::{json, Value};
use sirius_core::{
    region::{Platform, Region},
    scope::Scope,
};
use sirius_internal::snapshot::ResourceSnapshot;
use std::path::Path;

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
