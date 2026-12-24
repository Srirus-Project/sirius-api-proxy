//! What every status document says about the passes of its worker.

use crate::status::{Cause, Outcome, Progress, Report, Step, Tally};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{json, Value};
use sirius_testkit::contracts::recorded_json;

const CAUSE: Cause = Cause {
    step: Step::Download,
    code: "timeout",
};
/// `minutes` after an arbitrary moment.
fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + TimeDelta::minutes(minutes)
}

#[test]
fn progress_tells_the_last_check_the_last_success_and_the_last_error() {
    let mut progress = Progress::default();
    let own = json!({"status":"pending"});
    assert_eq!(
        progress.describe(own.clone()),
        json!({
            "status": "pending",
            "last_checked_at": null,
            "last_success_at": null,
            "consecutive_failures": 0,
            "last_error": null,
        })
    );
    progress.settle(at(1), Outcome::Changed);
    progress.settle(at(2), Outcome::Failure(CAUSE));
    progress.settle(at(3), Outcome::Failure(CAUSE));
    assert_eq!(
        progress.describe(own.clone()),
        json!({
            "status": "pending",
            "last_checked_at": at(3),
            "last_success_at": at(1),
            "consecutive_failures": 2,
            "last_error": {"at": at(3), "code": "timeout", "step": "download"},
        })
    );
    // A maintenance is a check, but neither a failure nor a success. It keeps its beginning.
    for minute in 4..=6 {
        progress.settle(at(minute), Outcome::Maintenance);
    }
    assert_eq!(
        progress.describe(own.clone()),
        json!({
            "status": "pending",
            "last_checked_at": at(6),
            "last_success_at": at(1),
            "consecutive_failures": 2,
            "last_error": {"at": at(3), "code": "timeout", "step": "download"},
            "maintenance_since": at(4),
        })
    );
    // Nor does a failure end it, because it may have come before the game was asked.
    progress.settle(at(7), Outcome::Failure(CAUSE));
    let document = progress.describe(own.clone());
    assert_eq!(document["maintenance_since"], json!(at(4)));
    assert_eq!(document["consecutive_failures"], 3);
    progress.settle(at(8), Outcome::Unchanged);
    let document = progress.describe(own);
    assert_eq!(document["last_success_at"], json!(at(8)));
    assert_eq!(document["consecutive_failures"], 0);
    assert_eq!(document["last_error"]["at"], json!(at(7)));
    assert!(document.get("maintenance_since").is_none());
}

#[test]
fn a_tally_is_the_same_from_the_progress_and_from_its_document() {
    let mut progress = Progress::default();
    let outcomes = [
        (Outcome::Failure(CAUSE), (1, None)),
        (Outcome::Maintenance, (1, None)),
        (Outcome::Changed, (0, Some(at(2)))),
        (Outcome::Failure(CAUSE), (1, Some(at(2)))),
        (Outcome::Held, (1, Some(at(2)))),
        (Outcome::Failure(CAUSE), (2, Some(at(2)))),
        (Outcome::Unchanged, (0, Some(at(6)))),
    ];
    for (minute, (outcome, (consecutive_failures, last_success_at))) in (0..).zip(outcomes) {
        progress.settle(at(minute), outcome);
        let expected = Tally {
            consecutive_failures,
            last_success_at,
        };
        assert_eq!(progress.tally(), expected, "{minute}");
        let Report { document, tally } = progress.report(json!({"status":"any"}));
        assert_eq!(tally, expected, "{minute}");
        let told = [
            &document["consecutive_failures"],
            &document["last_success_at"],
        ];
        let expected = [json!(consecutive_failures), json!(last_success_at)];
        assert_eq!(told, expected.each_ref(), "{minute}");
    }
    // Before the first pass.
    assert_eq!(Progress::default().tally(), Tally::default());
}

/// The keys that release 1.3.7 had in the recorded documents. The root package compares these with
/// what the service answers.
#[test]
fn every_status_document_keeps_the_keys_of_1_3_7() {
    let before = json!({
        "updater": {
            "pending": ["status"],
            "running": ["started_at", "status"],
            "updated": ["completed_at", "result", "started_at", "status"],
            "unchanged": ["completed_at", "result", "started_at", "status"],
            "failed": ["completed_at", "error", "started_at", "status"],
            // Had the status `failed`.
            "maintenance": ["completed_at", "error", "started_at", "status"],
        },
        "sync": {
            "pending": ["status"],
            "running": ["mode", "status"],
            "updated": ["completed_at", "mode", "result", "status"],
            "unchanged": ["completed_at", "mode", "result", "status"],
            "failed": ["error", "mode", "status"],
        },
        "git": {
            "pending": ["status"],
            "running": ["last_success", "status"],
            "ready": ["checked_at", "last_success", "status"],
            "failed_first": ["checked_at", "error_code", "last_success", "status"],
            "stopped": ["last_success", "status"],
        },
        "database": {
            "pending": ["status"],
            "running": ["last_success", "status"],
            "failed_first": ["checked_at", "error_code", "last_success", "status"],
            "stopped": ["last_success", "status"],
        },
        "database_published": {
            "changed": ["checked_at", "last_success", "status"],
            "unchanged": ["checked_at", "last_success", "status"],
            "failed": ["checked_at", "error_code", "last_success", "status"],
            "stopped": ["last_success", "status"],
        },
    });
    let now = recorded_json("status-workers.json");
    let fields = |value: &Value| value.as_object().unwrap().clone();
    let names = |value: &Value| fields(value).keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&now), names(&before));
    for (worker, documents) in fields(&now) {
        assert_eq!(names(&documents), names(&before[&worker]), "{worker}");
        for (name, document) in fields(&documents) {
            for key in before[&worker][&name].as_array().unwrap() {
                let key = key.as_str().unwrap();
                assert!(document.get(key).is_some(), "{worker} {name}: {key}");
            }
        }
    }
}
