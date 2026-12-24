//! Which attempts count for or against an upstream path, and who pays for a path that fails: the
//! account that saw the fault or nobody. The decision itself is made in [`crate::path_health`].
use crate::{
    accounts::{Account, Charge},
    client::GameClient,
    login::SdkLogin,
    metrics,
    path_health::{Outcome, Ticket, Transition},
    rpc::RpcKind,
};
use sirius_core::error::AppError;
use sirius_global_sdk::SdkError;
use std::time::Instant;

/// The two paths of a region. Each has a health of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Upstream {
    Game,
    Sdk,
}
/// What is sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Request {
    Game(RpcKind),
    SdkLogin(SdkLogin),
}
impl Request {
    fn upstream(self) -> Upstream {
        match self {
            Self::Game(_) => Upstream::Game,
            Self::SdkLogin(_) => Upstream::Sdk,
        }
    }
}

/// How a request ended that was sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum End {
    Succeeded,
    /// With the stable code of an error.
    Failed(&'static str),
    /// Its caller went away before the deadline.
    Cancelled,
}

/// One upstream attempt on a path. Its outcome is recorded when it is dropped, so an attempt
/// abandoned at the logical deadline still counts as a timeout; one cancelled earlier, or never
/// sent, counts for nothing. The metrics count every one that was sent.
pub(crate) struct UpstreamAttempt<'a> {
    client: &'a GameClient,
    request: Request,
    source: Option<&'a str>,
    deadline: tokio::time::Instant,
    progress: Progress,
    sent_at: Option<Instant>,
    /// What came of it for the caller. A path can work although its answer is an error.
    end: Option<End>,
}
enum Progress {
    Unsent,
    Sent,
    /// Nothing more will happen. Without an outcome it says nothing about the path.
    Over(Option<Outcome>),
}
impl<'a> UpstreamAttempt<'a> {
    /// A call to the game. `source` is the account that makes it, if it needs one.
    pub(crate) fn game(
        client: &'a GameClient,
        kind: RpcKind,
        source: Option<&'a str>,
        deadline: tokio::time::Instant,
    ) -> Self {
        Self {
            client,
            request: Request::Game(kind),
            source,
            deadline,
            progress: Progress::Unsent,
            sent_at: None,
            end: None,
        }
    }
    /// An SDK request that is sent right now.
    pub(crate) fn sdk(
        client: &'a GameClient,
        purpose: SdkLogin,
        deadline: tokio::time::Instant,
    ) -> Self {
        Self {
            client,
            request: Request::SdkLogin(purpose),
            source: None,
            deadline,
            progress: Progress::Sent,
            sent_at: Some(Instant::now()),
            end: None,
        }
    }
    pub(crate) fn sent(&mut self) {
        self.progress = Progress::Sent;
        self.sent_at = Some(Instant::now());
    }
    pub(crate) fn fault(&mut self, error: &AppError) {
        self.over(Some(Outcome::Fault(error.code())));
    }
    pub(crate) fn over(&mut self, outcome: Option<Outcome>) {
        self.progress = Progress::Over(outcome);
    }
    /// The caller has its result, with the stable code of an error.
    pub(crate) fn ended(&mut self, result: Result<(), &'static str>) {
        self.end = Some(result.map_or_else(End::Failed, |()| End::Succeeded));
    }
}
impl Drop for UpstreamAttempt<'_> {
    fn drop(&mut self) {
        let upstream = self.request.upstream();
        let too_late = (tokio::time::Instant::now() >= self.deadline).then(|| match upstream {
            Upstream::Game => AppError::Timeout.code(),
            Upstream::Sdk => SdkError::Transport.code(),
        });
        let outcome = match self.progress {
            Progress::Over(outcome) => outcome,
            Progress::Sent => too_late.map(Outcome::Fault),
            Progress::Unsent => None,
        };
        if let Some(outcome) = outcome {
            self.client.record_path(upstream, self.source, outcome);
        }
        if let Some(sent_at) = self.sent_at {
            let abandoned = too_late.map_or(End::Cancelled, End::Failed);
            let end = self.end.unwrap_or(abandoned);
            let region = self.client.settings.region;
            metrics::requested(region, self.request, end, sent_at.elapsed());
        }
    }
}
impl GameClient {
    /// Records one attempt on the game path (or the SDK path), withdraws the account charges of
    /// a streak that has just been attributed to the path, and logs transitions.
    fn record_path(&self, upstream: Upstream, source: Option<&str>, outcome: Outcome) {
        let sdk = upstream == Upstream::Sdk;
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
        metrics::path_changed(self.settings.region, upstream, &change.transition);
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
    /// Applies the outcome of a login or a call to its account: the error, if it failed, and the
    /// `x-sirius-error-code` of the answer. Path-class faults are charged as the path health decides.
    pub(crate) fn report(&self, account: &Account, error: Option<&AppError>, code: Option<&str>) {
        let policy = &self.settings.account_pool;
        let charge = self.path.charge();
        account.report(error, code, policy, charge);
        // The streak may have been attributed to the path between `charge()` and the charge
        // landing; withdraw it then, as the attribution itself would have.
        if let Charge::Account {
            streak: Some(streak),
        } = charge
        {
            if self.path.attributed(streak) {
                account.revoke_path_failures(streak, policy);
            }
        }
    }
}
