//! The published list of failure codes.

use crate::failure::FailureCode::{self, *};
use std::collections::HashSet;

/// The name that ledgers already hold. A new code does not compile without a line here.
fn persisted(code: FailureCode) -> &'static str {
    match code {
        TargetRemoved => "target_removed",
        SubmissionAmbiguous => "submission_ambiguous",
        JobIdentityMismatch => "job_identity_mismatch",
        JobFailed => "job_failed",
        JobCancelled => "job_cancelled",
        OutcomeMismatch => "outcome_mismatch",
        Superseded => "superseded",
        JobPruned => "job_pruned",
        SubmissionRefused => "submission_refused",
        SubmissionRejected => "submission_rejected",
        SubmissionUnauthorized => "submission_unauthorized",
        IdempotencyConflict => "idempotency_conflict",
        RequestInvalid => "asset_dispatch_request_invalid",
        InvalidJobResponse => "invalid_job_response",
    }
}

/// The worker can only write a [`FailureCode`], so every code that it persists is known.
#[test]
fn asset_dispatch_failure_codes_cover_worker() {
    let mut names = HashSet::new();
    for code in FailureCode::ALL.iter().copied() {
        let name = code.name();
        assert_eq!(name, persisted(code));
        assert_eq!(FailureCode::from_name(name), Some(code));
        assert!(names.insert(name), "{name} stands for two codes");
        // The ledger refuses any other form, and the status document counts unknown codes as `other`.
        assert!(name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        assert_ne!(name, "other");
    }
    assert_eq!(names.len(), 14);
    for unknown in ["other", "", "JobFailed", "job_failed ", "outdated"] {
        assert_eq!(FailureCode::from_name(unknown), None, "{unknown:?}");
    }
}
