//! The POST of a delivery and what its answer means for the entry.
use super::{label, Remote, Worker};
use crate::{
    failure::FailureCode,
    jobs,
    outbox::{Entry, Error},
};

/// Like the original's busy retry (10 × one interval), but only for answers that guarantee the
/// updater did not accept the job; the same Idempotency-Key is reused.
pub(super) const MAX_REFUSALS: u32 = 10;

/// Terminal classification of a submission the updater answered with a definite HTTP status.
fn rejected_submission(status: u16) -> Option<FailureCode> {
    match status {
        400 | 404 | 405 | 413 | 415 | 422 => Some(FailureCode::SubmissionRejected),
        401 | 403 => Some(FailureCode::SubmissionUnauthorized),
        409 => Some(FailureCode::IdempotencyConflict),
        _ => None,
    }
}
impl Worker {
    pub(super) async fn submit(
        &mut self,
        key: &str,
        entry: &Entry,
        remote: &Remote,
    ) -> Result<(), Error> {
        self.outbox.begin_send(key)?;
        // Make the persisted `sending` visible before a possibly long POST.
        self.publish(|_| {});
        match remote.client.submit(&entry.identity.request, key).await {
            Ok(job) => {
                self.outbox.acknowledge(key, &job.id)?;
                self.refusals.remove(key);
                self.settle(key, entry, job)
            }
            // A definite answer to the POST: the updater did not accept the job.
            Err(jobs::Error::Status(status @ (429 | 503))) => self.refused(key, entry, status),
            Err(jobs::Error::Status(status)) => match rejected_submission(status) {
                Some(code) => self.fail(key, entry, code, Some(status)),
                None => {
                    self.transport_warning(entry, "submit", Some(status));
                    Ok(())
                }
            },
            // Raised before any request is sent (invalid key or request).
            Err(jobs::Error::Config) => self.fail(key, entry, FailureCode::RequestInvalid, None),
            Err(jobs::Error::Protocol) => {
                self.fail(key, entry, FailureCode::InvalidJobResponse, None)
            }
            Err(jobs::Error::Transport) => {
                self.transport_warning(entry, "submit", None);
                Ok(())
            }
        }
    }
    /// The updater was busy. Submits again in a later pass, a bounded number of times.
    fn refused(&mut self, key: &str, entry: &Entry, status: u16) -> Result<(), Error> {
        let refusals = self.refusals.entry(key.to_owned()).or_default();
        *refusals += 1;
        if *refusals >= MAX_REFUSALS {
            return self.fail(key, entry, FailureCode::SubmissionRefused, Some(status));
        }
        self.outbox.refused(key)?;
        tracing::warn!(
            region = self.scope.region.name(),
            profile = entry.identity.request.profile.as_str(),
            target = label(&entry.identity.destination_sha256),
            stage = "submit",
            status,
            error_code = "asset_dispatch_busy",
            "Asset updater is busy; the job will be submitted again"
        );
        Ok(())
    }
}
