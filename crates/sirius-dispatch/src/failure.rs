//! Why the worker gives up a delivery.

/// The codes with their names. One table, so that no code can be missing in the list of all codes.
macro_rules! failure_codes {
    ($($(#[$doc:meta])* $code:ident = $name:literal,)*) => {
        /// Every reason that the worker writes into the ledger. The name stays there for good. It is
        /// also the `error_code` of the log event and the key of the count in the status document.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum FailureCode {
            $($(#[$doc])* $code,)*
        }
        impl FailureCode {
            pub(crate) const ALL: &[Self] = &[$(Self::$code,)*];
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$code => $name,)*
                }
            }
        }
    };
}
/// Stands for the codes of another release, where they are counted.
pub(crate) const OTHER: &str = "other";
failure_codes! {
    /// The configuration no longer has a target with this destination and profile.
    TargetRemoved = "target_removed",
    /// The service stopped or lost the answer while it submitted, so the updater may have the job.
    SubmissionAmbiguous = "submission_ambiguous",
    /// The job was submitted under another key.
    JobIdentityMismatch = "job_identity_mismatch",
    JobFailed = "job_failed",
    JobCancelled = "job_cancelled",
    /// The job completed without an outcome, or for other resources or a smaller scope.
    OutcomeMismatch = "outcome_mismatch",
    /// The job completed with what the same target had to get after this. The delivery is outdated,
    /// not lost, so no operator has to act.
    Superseded = "superseded",
    /// The updater no longer knows the accepted job.
    JobPruned = "job_pruned",
    /// The updater was busy at every attempt.
    SubmissionRefused = "submission_refused",
    SubmissionRejected = "submission_rejected",
    SubmissionUnauthorized = "submission_unauthorized",
    /// The updater knows the key with another request.
    IdempotencyConflict = "idempotency_conflict",
    /// This service refused the request before it was sent.
    RequestInvalid = "asset_dispatch_request_invalid",
    InvalidJobResponse = "invalid_job_response",
}
impl FailureCode {
    /// The code with this name. The ledger of another release may hold names without one.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|code| code.name() == name)
    }
    /// Whether the updater may have accepted the job without telling its ID, so that an operator can
    /// still name it.
    pub(crate) fn adoptable(self) -> bool {
        matches!(self, Self::SubmissionAmbiguous | Self::InvalidJobResponse)
    }
}
