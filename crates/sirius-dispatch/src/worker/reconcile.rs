//! One pass over the deliveries that are not finished.
use super::{label, Remote, Worker, STORAGE_FAILED};
use crate::{
    control::ReconcileStatus,
    failure::FailureCode,
    jobs::{self, Job, Outcome, Status},
    outbox::{Entry, Error, Identity, State},
};
use sirius_core::digest::digest;

impl Worker {
    /// Publishes counts, time and outcome (never error text) of this pass.
    pub async fn reconcile(&mut self) -> Result<(), Error> {
        self.transport_errors = 0;
        let mut batch = 0;
        let result = self.reconcile_batch(&mut batch).await;
        let transport_errors = self.transport_errors;
        self.publish(|s| {
            s.last_reconcile = Some(ReconcileStatus {
                at: chrono::Utc::now(),
                result: if result.is_ok() {
                    "completed"
                } else {
                    STORAGE_FAILED
                },
                batch,
                transport_errors,
            })
        });
        result
    }
    async fn reconcile_batch(&mut self, batch: &mut usize) -> Result<(), Error> {
        let entries = self.outbox.next_batch(16)?;
        *batch = entries.len();
        for (key, entry) in entries {
            let remote = self.remotes.iter().find(|r| r.receives(&entry.identity));
            let Some(remote) = remote.cloned() else {
                self.fail(&key, &entry, FailureCode::TargetRemoved, None)?;
                continue;
            };
            match &entry.state {
                State::Pending => self.submit(&key, &entry, &remote).await?,
                // No remote retention guarantee exists: never replay an ambiguous POST automatically.
                State::Sending { .. } => {
                    self.fail(&key, &entry, FailureCode::SubmissionAmbiguous, None)?
                }
                State::Submitted { job_id } => self.poll(&key, &entry, job_id, &remote).await?,
                State::Completed { .. } | State::Failed { .. } => {}
            }
        }
        Ok(())
    }
    /// Asks how far an accepted job is.
    async fn poll(
        &mut self,
        key: &str,
        entry: &Entry,
        job_id: &str,
        remote: &Remote,
    ) -> Result<(), Error> {
        match remote.client.get(job_id, &entry.identity.request).await {
            Ok(job) if job.idempotency_sha256 != Some(digest(key.as_bytes())) => {
                self.fail(key, entry, FailureCode::JobIdentityMismatch, None)
            }
            Ok(job) => self.settle(key, entry, job),
            Err(jobs::Error::Status(404)) => {
                self.fail(key, entry, FailureCode::JobPruned, Some(404))
            }
            Err(jobs::Error::Protocol) => {
                self.fail(key, entry, FailureCode::InvalidJobResponse, None)
            }
            Err(jobs::Error::Status(status)) => {
                self.transport_warning(entry, "poll", Some(status));
                Ok(())
            }
            Err(jobs::Error::Config | jobs::Error::Transport) => {
                self.transport_warning(entry, "poll", None);
                Ok(())
            }
        }
    }
    /// Records the end of an accepted job. Its key is the one of the entry.
    pub(super) fn settle(&mut self, key: &str, entry: &Entry, job: Job) -> Result<(), Error> {
        match job.status {
            Status::Queued | Status::Running | Status::Cancelling => Ok(()),
            Status::Failed => self.fail(key, entry, FailureCode::JobFailed, None),
            Status::Cancelled => self.fail(key, entry, FailureCode::JobCancelled, None),
            Status::Completed => match job.outcome {
                Some(outcome) if matches_outcome(&entry.identity, &outcome) => {
                    self.outbox.complete(
                        key,
                        &job.id,
                        &outcome.verification.catalog_sha256,
                        outcome.publication_id,
                    )
                }
                Some(outcome) if self.is_newer(&entry.identity, &outcome) => {
                    self.supersede(key, entry)
                }
                _ => self.fail(key, entry, FailureCode::OutcomeMismatch, None),
            },
        }
    }
    /// Whether a job confirms what the target of `identity` had to get after it. The updater takes
    /// the resources that the game has when the job runs, not when it was submitted.
    fn is_newer(&self, identity: &Identity, outcome: &Outcome) -> bool {
        let mut newer = self.observed.newer_than(identity);
        newer.any(|identity| matches_outcome(identity, outcome))
    }
    /// Ends the delivery of outdated resources. Unlike [`Worker::fail`] this calls no operator.
    fn supersede(&mut self, key: &str, entry: &Entry) -> Result<(), Error> {
        self.outbox.fail(key, FailureCode::Superseded)?;
        tracing::info!(
            region = self.scope.region.name(),
            profile = entry.identity.request.profile.as_str(),
            target = label(&entry.identity.destination_sha256),
            error_code = FailureCode::Superseded.name(),
            "Asset job delivered newer resources than the ones it was submitted for"
        );
        Ok(())
    }
}
fn matches_outcome(identity: &Identity, o: &Outcome) -> bool {
    let v = &o.verification;
    v.region == identity.request.region
        && v.environment == identity.environment
        && v.platform == identity.platform
        && v.resource_version == identity.resource_version
        && v.platform_hash == identity.platform_hash
        && v.catalog_verified
        && (!identity.require_full_catalog || v.full_catalog)
        && (!identity.require_full_export
            || o.export
                .as_ref()
                .is_some_and(|e| e.full_export && (e.retained || o.publication_id.is_some())))
        && (!identity.require_publication || o.publication_id.is_some())
}
