//! Origins that the worker accepts although their spelling is repaired.

use crate::{
    asset_dispatch::{Config as DispatchConfig, Target, Worker},
    client::GameClient,
    tests::support::config,
};
use sirius_testkit::{capture::Capture, env::TempEnv};

/// The log of a worker with these destinations.
fn log(origins: &[&str]) -> String {
    let directory = tempfile::tempdir().unwrap();
    let token = TempEnv::new("SIRIUS_DISPATCH_ORIGIN", "updater-token");
    let mut cfg = config();
    cfg.asset_dispatch = Some(DispatchConfig {
        state_directory: directory.path().join("outbox"),
        interval_seconds: 10,
        request_timeout_ms: 1000,
        history_capacity: 100,
        targets: origins
            .iter()
            .map(|origin| Target {
                user_agent: None,
                origin: (*origin).into(),
                token_env: token.name().into(),
                allow_http: false,
                profile: "full".into(),
                profile_revision: "1".into(),
                require_full_catalog: true,
                require_full_export: true,
                require_publication: false,
            })
            .collect(),
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let logs = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(logs.clone())
        .finish();
    // Without a second dispatcher a parallel test could switch the callsite off, see the test of
    // the Global secrets.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::subscriber::with_default(subscriber, || {
        Worker::new(&cfg, game).unwrap();
    });
    logs.text()
}

#[test]
fn a_repaired_updater_origin_is_accepted_with_one_warning() {
    use sha2::{Digest, Sha256};
    assert_eq!(
        log(&["https://updater.example", "https://other.example/"]),
        ""
    );
    let log = log(&["https://updater.example", " https://other.example\\"]);
    let warnings: Vec<_> = log.lines().collect();
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("asset_dispatch_origin_spelling"));
    // The target is named like everywhere: by the hash of the repaired address.
    let digest = format!("{:x}", Sha256::digest("https://other.example/"));
    assert!(warnings[0].contains(&digest[..12]), "{log}");
    assert!(!log.contains(".example") && !log.contains("updater-token"));
}
