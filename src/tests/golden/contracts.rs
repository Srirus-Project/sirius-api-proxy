//! Peer contract, error table, Master routes and files on disk.
//!
//! The samples live in `tests/fixtures/contracts`; the README there says what a change of a
//! sample requires. Tests that need a `Config` or a `GameClient` are kept apart from the ones
//! that only read a wire type.

mod asset_updater;
mod config_api;
mod config_keys;
mod config_registry;
mod config_sections;
mod errors;
mod identities;
mod master_documents;
mod master_notification;
mod master_postgres;
mod master_routes;
mod outbound;
mod peer_executor;
mod peer_wire;
mod recorder;
mod resource_snapshots;
mod status_dispatch;
mod status_registry;
mod status_service;
mod status_workers;

use crate::{
    master_registry::Scope,
    tests::support::{copy_tree, lf},
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/contracts")
}
fn recorded(name: &str) -> String {
    let path = fixtures().join(name);
    lf(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}
fn recorded_json(name: &str) -> Value {
    serde_json::from_str(&recorded(name)).unwrap()
}
/// Compares one section of a recorded document with the answer of this build.
#[track_caller]
fn assert_recorded(name: &str, section: &str, actual: &Value) {
    let expected = &recorded_json(name)[section];
    assert!(
        expected == actual,
        "{section:?} of {name} differs; this build answers\n{}",
        serde_json::to_string_pretty(actual).unwrap()
    );
}
/// Replaces what differs from one run to the next, so that everything else can be recorded.
fn stable(value: Value) -> Value {
    let hex =
        |text: &str, length| text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit());
    match value {
        Value::String(text) => {
            if chrono::DateTime::parse_from_rfc3339(&text).is_ok() {
                "<time>".into()
            } else if text.strip_prefix("master-").is_some_and(|id| hex(id, 32)) {
                "<snapshot>".into()
            } else if hex(&text, 40) {
                "<commit>".into()
            } else {
                text.into()
            }
        }
        Value::Array(items) => items.into_iter().map(stable).collect(),
        Value::Object(fields) => fields.into_iter().map(|(k, v)| (k, stable(v))).collect(),
        other => other,
    }
}
/// A copy of the recorded Master store: three publications of synthetic tables. The oldest is a
/// 1.1 snapshot without an index, a region and a predecessor record.
fn master_store() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    copy_tree(&fixtures().join("master-store"), directory.path());
    directory
}
fn contract_scope() -> Scope {
    serde_json::from_value(serde_json::json!({
        "region": "jp", "environment": "contract", "platform": "iOS"
    }))
    .unwrap()
}
/// The samples of a `.jsonl` file; each line is one message exactly as it is sent.
fn samples(name: &str) -> Vec<String> {
    let lines: Vec<_> = recorded(name).lines().map(str::to_owned).collect();
    assert!(!lines.is_empty(), "{name} is empty");
    lines
}

/// Parses a sample and requires that writing it again gives the same bytes.
#[track_caller]
fn round_trip<T: DeserializeOwned + Serialize>(sample: &str) -> T {
    let value: T = serde_json::from_str(sample).unwrap_or_else(|e| panic!("{e} in {sample}"));
    assert_eq!(serde_json::to_string(&value).unwrap(), sample);
    value
}
/// Every object of the sample, one after the other, with a field that no release has written.
/// `opaque` names a member that carries foreign JSON, whose fields are not part of the contract.
fn with_unknown_fields(sample: &str, opaque: Option<&str>) -> Vec<(String, String)> {
    fn objects(value: &Value, at: &str, opaque: Option<&str>, found: &mut Vec<String>) {
        if opaque == Some(at) {
            return;
        }
        let children: Vec<_> = match value {
            Value::Object(fields) => {
                found.push(at.to_owned());
                fields.iter().map(|(k, v)| (k.clone(), v)).collect()
            }
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v))
                .collect(),
            _ => Vec::new(),
        };
        for (name, child) in children {
            objects(child, &format!("{at}/{name}"), opaque, found);
        }
    }
    let value: Value = serde_json::from_str(sample).unwrap();
    let mut pointers = Vec::new();
    objects(&value, "", opaque, &mut pointers);
    pointers
        .into_iter()
        .map(|pointer| {
            let mut changed = value.clone();
            changed.pointer_mut(&pointer).unwrap()["added_later"] = true.into();
            (pointer, changed.to_string())
        })
        .collect()
}
#[track_caller]
fn rejects_unknown_fields<T: DeserializeOwned>(sample: &str, opaque: Option<&str>) {
    for (pointer, changed) in with_unknown_fields(sample, opaque) {
        assert!(
            serde_json::from_str::<T>(&changed).is_err(),
            "accepted an unknown field at {pointer:?} of {sample}"
        );
    }
}
