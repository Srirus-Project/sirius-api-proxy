//! What the worker logs: fixed codes and the hash of an address, never the address, a credential or
//! an answer.

use super::settings;
use crate::{fixtures::NoSnapshots, worker::Worker};
use sirius_testkit::capture::Capture;
use tracing::Dispatch;

/// A subscriber that writes into `logs`.
fn subscriber(logs: &Capture) -> Dispatch {
    let subscriber = tracing_subscriber::fmt().with_ansi(false).without_time();
    subscriber.with_writer(logs.clone()).finish().into()
}

/// The log of a worker with these destinations.
fn log(origins: &[&str]) -> String {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), origins);
    let logs = Capture::default();
    let subscriber = subscriber(&logs);
    // Without a second dispatcher a parallel test without a subscriber could switch the callsite off.
    let _second = Dispatch::new(tracing_subscriber::registry());
    tracing::dispatcher::with_default(&subscriber, || {
        Worker::new(settings, Box::new(NoSnapshots)).unwrap();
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
