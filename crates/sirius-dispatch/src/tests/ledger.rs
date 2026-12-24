//! Ledger files of other releases. The recorded files of this format are compared byte for byte by
//! the contract tests of the program.

use crate::{
    failure::FailureCode,
    fixtures::identity,
    outbox::{Error, Outbox, State},
};
use serde_json::{json, Value};
use std::path::Path;

const FILE: &str = "outbox.json";

fn read(directory: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(directory.join(FILE)).unwrap()).unwrap()
}
fn write(directory: &Path, ledger: &Value) {
    std::fs::write(directory.join(FILE), ledger.to_string()).unwrap();
}
fn failed(version: &str, code: &str) -> (String, Value) {
    let identity = identity(version);
    let state = json!({"state": "failed", "job_id": null, "code": code});
    (
        identity.key().unwrap(),
        json!({"identity": identity, "state": state}),
    )
}

/// The first releases wrote no cursor, and a later one may write a code that is unknown here.
#[test]
fn a_ledger_of_another_release_opens_and_keeps_what_is_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let (known, known_entry) = failed("v1", "submission_ambiguous");
    let (unknown, unknown_entry) = failed("v2", "future_unknown_code");
    let ledger = json!({
        "schema_version": 1,
        "entries": {&known: known_entry, &unknown: unknown_entry},
    });
    write(directory.path(), &ledger);
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    let mut expected = ledger;
    expected["reconciliation_cursor"] = Value::Null;
    assert_eq!(read(directory.path()), expected);

    // Nobody knows whether a job was accepted for an unknown code, so it cannot be adopted.
    let job = uuid::Uuid::new_v4().to_string();
    assert!(matches!(store.adopt(&unknown, &job), Err(Error::Invalid)));
    store.adopt(&known, &job).unwrap();
    // Neither code is delivered again.
    assert_eq!(store.observe(identity("v2")).unwrap(), unknown);
    assert_eq!(store.next_batch(16).unwrap().len(), 1);
    drop(store);
    let store = Outbox::open(directory.path(), 2).unwrap();
    assert!(
        matches!(&store.entries()[&unknown].state, State::Failed { code, .. } if code == "future_unknown_code")
    );
}

#[test]
fn a_ledger_that_this_release_cannot_keep_is_refused_and_left_alone() {
    let (key, entry) = failed("v1", "job_failed");
    let (other, second) = failed("v2", "job_failed");
    let valid = json!({
        "schema_version": 1,
        "reconciliation_cursor": key,
        "entries": {&key: entry},
    });
    let change = |change: &dyn Fn(&mut Value)| {
        let mut ledger = valid.clone();
        change(&mut ledger);
        ledger
    };
    let refused = [
        change(&|l| l["schema_version"] = 2.into()),
        change(&|l| l["added_later"] = true.into()),
        change(&|l| l["reconciliation_cursor"] = other.as_str().into()),
        change(&|l| l["entries"][&other] = second.clone()),
        change(&|l| l["entries"][&key]["identity"]["platform_hash"] = "another".into()),
        change(&|l| l["entries"][&key]["state"]["code"] = "Job Failed".into()),
        change(&|l| l["entries"][&key]["state"]["job_id"] = "../job".into()),
    ];
    let directory = tempfile::tempdir().unwrap();
    write(directory.path(), &valid);
    drop(Outbox::open(directory.path(), 1).unwrap());
    for ledger in refused {
        write(directory.path(), &ledger);
        let opened = Outbox::open(directory.path(), 1);
        assert!(matches!(opened, Err(Error::Storage)), "{ledger}");
        assert_eq!(read(directory.path()), ledger);
    }
}

/// Every step of a delivery needs the one before it.
#[test]
fn a_finished_delivery_stays_as_it_is() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 1).unwrap();
    let key = store.observe(identity("v1")).unwrap();
    store.fail(&key, FailureCode::TargetRemoved).unwrap();
    let before = read(directory.path());
    let job = uuid::Uuid::new_v4().to_string();
    assert!(store.fail(&key, FailureCode::JobFailed).is_err());
    assert!(store.begin_send(&key).is_err());
    assert!(store.refused(&key).is_err());
    assert!(store.acknowledge(&key, &job).is_err());
    assert!(store.complete(&key, &job, &"b".repeat(64), None).is_err());
    assert_eq!(read(directory.path()), before);
}
