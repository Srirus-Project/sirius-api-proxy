//! Which stored events are answered.

use crate::{
    history::{history_entry, HistoryRow},
    Error,
};
use serde_json::json;
use sirius_master::limits::MAX_TOTAL;

#[test]
fn master_database_history_rows_validate_metadata() {
    let hash = "ab".repeat(32);
    let row = || HistoryRow {
        id: 7,
        content_hash: hash.clone(),
        retained: false,
        published_at: Some("2026-10-01T02:03:04.123456Z".into()),
        version: Some("1.2.3/0123456789abcdef0123456789abcdef".into()),
        resource_version: Some("asset-7".into()),
        file_count: Some(2),
        total_size: Some(4096),
    };
    let entry = serde_json::to_value(history_entry(row()).ok().unwrap()).unwrap();
    assert_eq!(
        entry,
        json!({
            "sequence": "7",
            "content_sha256": hash,
            "retained": false,
            "published_at": "2026-10-01T02:03:04.123456Z",
            "version": "1.2.3/0123456789abcdef0123456789abcdef",
            "resource_version": "asset-7",
            "file_count": 2,
            "total_size": 4096,
        })
    );
    // Offsets are normalized to UTC.
    let mut offset = row();
    offset.published_at = Some("2026-10-01T11:03:04+09:00".into());
    let entry = serde_json::to_value(history_entry(offset).ok().unwrap()).unwrap();
    assert_eq!(entry["published_at"], "2026-10-01T02:03:04Z");
    // Events written before 1.3.0 (or by a 1.2.x writer) carry no metadata.
    let mut legacy = row();
    legacy.version = None;
    legacy.resource_version = None;
    legacy.file_count = None;
    legacy.total_size = None;
    let entry = serde_json::to_value(history_entry(legacy).ok().unwrap()).unwrap();
    for field in ["version", "resource_version", "file_count", "total_size"] {
        assert!(entry[field].is_null(), "{field}");
    }
    assert!(entry["published_at"].is_string());
    let mut unrecorded = row();
    unrecorded.resource_version = None;
    let entry = serde_json::to_value(history_entry(unrecorded).ok().unwrap()).unwrap();
    assert!(entry["resource_version"].is_null() && entry["version"].is_string());
    let max_total = MAX_TOTAL as i64;
    type Mutation = fn(&mut HistoryRow);
    let invalid: [(&str, Mutation); 15] = [
        ("version without totals", |r| r.file_count = None),
        ("totals without version", |r| {
            r.version = None;
            r.resource_version = None;
        }),
        ("asset without version", |r| {
            r.version = None;
            r.file_count = None;
            r.total_size = None;
        }),
        ("path version", |r| {
            r.version = Some("../secret-version".into())
        }),
        ("path asset", |r| {
            r.resource_version = Some("../secret-asset".into())
        }),
        ("long version", |r| r.version = Some("v".repeat(257))),
        ("no files", |r| r.file_count = Some(0)),
        ("negative files", |r| r.file_count = Some(-1)),
        ("negative size", |r| r.total_size = Some(-4096)),
        ("size below count", |r| r.total_size = Some(1)),
        ("size over bound", |r| {
            r.total_size = Some(MAX_TOTAL as i64 + 1)
        }),
        ("no time", |r| r.published_at = None),
        ("bad time", |r| {
            r.published_at = Some("not-a-time-4455".into())
        }),
        ("sequence", |r| r.id = 0),
        ("hash", |r| r.content_hash = "secret-hash".into()),
    ];
    for (name, mutate) in invalid {
        let mut bad = row();
        mutate(&mut bad);
        match history_entry(bad) {
            Err(error @ Error::Integrity) => {
                let text = error.to_string();
                for value in ["secret", "4455", "vvvv", "4096"] {
                    assert!(!text.contains(value), "{name}");
                }
            }
            _ => panic!("{name} accepted"),
        }
    }
    let mut bound = row();
    bound.total_size = Some(max_total);
    assert!(history_entry(bound).is_ok());
}
