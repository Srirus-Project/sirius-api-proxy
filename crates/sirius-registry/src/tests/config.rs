//! The configuration file, its section `owner` and the credentials that it names.

use super::support::registry_owner_config;
use crate::{
    owner::{Owner, Settings},
    OwnerConfig,
};
use sirius_core::error::AppError;
use sirius_master::{fixtures::registry_scope, retention::Retention};

fn refusal<T>(result: Result<T, AppError>) -> &'static str {
    match result.err() {
        Some(AppError::Config(text)) => text,
        Some(other) => panic!("{other}"),
        None => "",
    }
}

/// Retention applies only where synchronization writes snapshots.
#[test]
fn an_owner_prunes_only_what_it_has_synchronized() {
    let directory = tempfile::tempdir().unwrap();
    let keep = |n| Some(Retention { keep_snapshots: n });
    let mut owner = registry_owner_config("http://127.0.0.1:9".into(), "master".into())
        .owner
        .unwrap();
    let build = |owner: &OwnerConfig| {
        Owner::new(Settings {
            policy: owner.clone(),
            scope: registry_scope(),
            directory: directory.path().join("owner"),
            database: None,
            source_token: Some("owner-read".into()),
        })
    };
    let text = "registry owner retention requires a source and keep_snapshots 2..10000";
    owner.retention = keep(2);
    assert!(build(&owner).is_ok());
    owner.retention = keep(1);
    assert_eq!(refusal(build(&owner)), text);
    owner.retention = keep(2);
    owner.source = None;
    owner.local_interval_seconds = Some(300);
    assert_eq!(refusal(build(&owner)), text);
    let parsed: OwnerConfig =
        yaml_serde::from_str("internal_token_env: X\nretention:\n  keep_snapshots: 5\n").unwrap();
    assert_eq!(parsed.retention.unwrap().keep_snapshots, 5);
    assert!(
        yaml_serde::from_str::<OwnerConfig>("internal_token_env: X\nretention:\n  keep: 5\n")
            .is_err()
    );
}
