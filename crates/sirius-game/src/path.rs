//! Which attempts count for or against an upstream path, and who pays for a path that fails: the
//! account that saw the fault or nobody. The decision itself is made in [`crate::path_health`].
use crate::{
    accounts::{Account, Charge, Lease},
    client::GameClient,
    path_health::{Outcome, Ticket, Transition},
    version::Announcement,
};
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_global_sdk::SdkError;

/// One upstream attempt on a path. Its outcome is recorded when it is dropped, so an attempt
/// abandoned at the logical deadline still counts as a timeout; one cancelled earlier, or never
/// sent, counts for nothing.
pub(crate) struct UpstreamAttempt<'a> {
    pub(crate) client: &'a GameClient,
    pub(crate) sdk: bool,
    pub(crate) source: Option<String>,
    pub(crate) deadline: tokio::time::Instant,
    pub(crate) sent: bool,
    /// Explicit outcome; `Some(None)` is neutral.
    pub(crate) outcome: Option<Option<Outcome>>,
    /// The response's `x-sirius-error-code` (only `[A-Z0-9_]`).
    pub(crate) code: Option<String>,
    pub(crate) announcement: Option<Announcement>,
}
impl UpstreamAttempt<'_> {
    pub(crate) fn fault(&mut self, error: &AppError) {
        self.outcome = Some(Some(Outcome::Fault(error.code())));
    }
}
impl Drop for UpstreamAttempt<'_> {
    fn drop(&mut self) {
        let outcome = match self.outcome.take() {
            Some(outcome) => outcome,
            None if self.sent && tokio::time::Instant::now() >= self.deadline => {
                Some(Outcome::Fault(if self.sdk {
                    SdkError::Transport.code()
                } else {
                    AppError::Timeout.code()
                }))
            }
            None => None,
        };
        if let Some(outcome) = outcome {
            self.client
                .record_path(self.sdk, self.source.as_deref(), outcome);
        }
    }
}
impl GameClient {
    /// Records one attempt on the game path (or the SDK path), withdraws the account charges of
    /// a streak that has just been attributed to the path, and logs transitions.
    fn record_path(&self, sdk: bool, source: Option<&str>, outcome: Outcome) {
        let Some(path) = (if sdk {
            self.sdk_path.as_ref()
        } else {
            Some(&self.path)
        }) else {
            return;
        };
        let change = path.record(source, outcome);
        if let Some(streak) = change.attributed.filter(|_| !sdk) {
            if let Ok(pool) = self.accounts.lock() {
                pool.revoke_path_failures(streak, &self.settings.account_pool);
            }
        }
        let region = self.settings.region.name();
        let error_code = match outcome {
            Outcome::Fault(code) => Some(code),
            Outcome::Healthy => None,
        };
        let cooldown_ms = path.interval().as_millis() as u64;
        match change.transition {
            Transition::None => {}
            Transition::Opened => tracing::warn!(
                event = if sdk { "sdk_path_opened" } else { "upstream_path_opened" },
                region,
                error_code,
                cooldown_ms,
                "Upstream path reached the failure threshold; refusing calls until a probe succeeds"
            ),
            Transition::ProbeFailed => tracing::warn!(
                event = if sdk {
                    "sdk_path_probe_failed"
                } else {
                    "upstream_path_probe_failed"
                },
                region,
                error_code,
                cooldown_ms,
                "Upstream path probe failed; still refusing calls"
            ),
            Transition::Recovered => tracing::info!(
                event = if sdk {
                    "sdk_path_recovered"
                } else {
                    "upstream_path_recovered"
                },
                region,
                "Upstream path recovered"
            ),
        }
    }
    /// Admits a logical call on the game path once; the ticket is then held for the whole call,
    /// so its bootstrap, retries and prerequisite RPCs continue even if the path opens.
    pub(crate) fn admit_path<'s>(
        &'s self,
        ticket: &mut Option<Ticket<'s>>,
    ) -> Result<(), AppError> {
        if ticket.is_none() {
            *ticket = Some(self.path.admit().ok_or(AppError::UpstreamUnavailable)?);
        }
        Ok(())
    }
    /// Applies a call outcome to the leased account, charging path-class faults as the path
    /// health decides.
    pub(crate) fn report_lease(
        &self,
        lease: &Lease,
        result: &Result<Value, AppError>,
        code: Option<&str>,
    ) {
        let charge = self.path.charge();
        lease.report(
            result,
            code,
            &self.settings.account_pool,
            self.settings.global_login.as_ref(),
            charge,
        );
        self.settle_charge(&lease.account, charge);
    }
    /// The streak may have been attributed to the path between `charge()` and the charge
    /// landing; withdraw it then, as the attribution itself would have.
    pub(crate) fn settle_charge(&self, account: &Account, charge: Charge) {
        if let Charge::Account {
            streak: Some(streak),
        } = charge
        {
            if self.path.attributed(streak) {
                account.revoke_path_failures(streak, &self.settings.account_pool);
            }
        }
    }
}
