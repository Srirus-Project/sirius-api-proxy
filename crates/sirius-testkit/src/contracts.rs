//! Recorded messages, documents and files that must not change by accident, and what compares them with
//! this build.
//!
//! The samples live in `tests/fixtures/contracts`; the README there says what a change of a sample
//! requires.

use crate::{
    files::{copy_tree, lf},
    paths::workspace_root,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::path::PathBuf;

pub fn directory() -> PathBuf {
    workspace_root().join("tests/fixtures/contracts")
}
pub fn recorded(name: &str) -> String {
    let path = directory().join(name);
    lf(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}
pub fn recorded_json(name: &str) -> Value {
    serde_json::from_str(&recorded(name)).unwrap()
}
/// Compares one section of a recorded document with the answer of this build.
#[track_caller]
pub fn assert_recorded(name: &str, section: &str, actual: &Value) {
    let expected = &recorded_json(name)[section];
    assert!(
        expected == actual,
        "{section:?} of {name} differs; this build answers\n{}",
        serde_json::to_string_pretty(actual).unwrap()
    );
}
/// Replaces what differs from one run to the next, so that everything else can be recorded.
pub fn stable(value: Value) -> Value {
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
/// The value `name` that an independent script beside the samples computed.
pub fn vector(name: &str) -> Value {
    recorded_json("vectors.json")[name].take()
}
/// A copy of the recorded Master store: three publications of synthetic tables. The oldest is a
/// 1.1 snapshot without an index, a region and a predecessor record.
pub fn master_store() -> tempfile::TempDir {
    let store = tempfile::tempdir().unwrap();
    copy_tree(&directory().join("master-store"), store.path());
    store
}
/// The samples of a `.jsonl` file; each line is one message exactly as it is sent.
pub fn samples(name: &str) -> Vec<String> {
    let lines: Vec<_> = recorded(name).lines().map(str::to_owned).collect();
    assert!(!lines.is_empty(), "{name} is empty");
    lines
}

/// Parses a sample and requires that writing it again gives the same bytes.
#[track_caller]
pub fn round_trip<T: DeserializeOwned + Serialize>(sample: &str) -> T {
    let value: T = serde_json::from_str(sample).unwrap_or_else(|e| panic!("{e} in {sample}"));
    assert_eq!(serde_json::to_string(&value).unwrap(), sample);
    value
}
/// Every object of the sample, one after the other, with a field that no release has written.
/// `opaque` names a member that carries foreign JSON, whose fields are not part of the contract.
pub fn with_unknown_fields(sample: &str, opaque: Option<&str>) -> Vec<(String, String)> {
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
pub fn rejects_unknown_fields<T: DeserializeOwned>(sample: &str, opaque: Option<&str>) {
    for (pointer, changed) in with_unknown_fields(sample, opaque) {
        assert!(
            serde_json::from_str::<T>(&changed).is_err(),
            "accepted an unknown field at {pointer:?} of {sample}"
        );
    }
}
