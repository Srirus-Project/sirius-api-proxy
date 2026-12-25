//! Which attempts count for or against an upstream path, and who pays for a path that fails: the
//! account that saw the fault or nobody. The decision itself is made in [`crate::path_health`].
use crate::{
    accounts::{Account, Accounts},
    kind::RpcKind,
    metrics,
    path_health::{Outcome, PathHealth, Ticket},
    settings::PoolPolicy,
    upstream::{End, Phase, Request, SdkLogin, Transition, Upstream},
    verdict::Charge,
};
use serde_json::Value;
use sirius_core::{error::AppError, region::Region};
use sirius_global_sdk::SdkError;
use std::{sync::Arc, time::Instant};

/// One upstream attempt on a path. Its outcome is recorded when it is dropped, so an attempt
/// abandoned at the logical deadline still counts as a timeout; one cancelled earlier, or never
/// sent, counts for nothing. The metrics count every one that was sent.
pub(crate) struct UpstreamAttempt<'a> {
    paths: &'a Paths,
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
        paths: &'a Paths,
        kind: RpcKind,
        source: Option<&'a str>,
        deadline: tokio::time::Instant,
    ) -> Self {
        Self {
            paths,
            request: Request::Game(kind),
            source,
            deadline,
            progress: Progress::Unsent,
            sent_at: None,
            end: None,
        }
    }
    /// An SDK request that is sent right now.
    pub(crate) fn sdk(paths: &'a Paths, purpose: SdkLogin, deadline: tokio::time::Instant) -> Self {
        Self {
            paths,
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
            self.paths.record(upstream, self.source, outcome);
        }
        if let Some(sent_at) = self.sent_at {
            let abandoned = too_late.map_or(End::Cancelled, End::Failed);
            let end = self.end.unwrap_or(abandoned);
            let region = self.paths.region;
            metrics::requested(region, self.request, end, sent_at.elapsed());
        }
    }
}
/// The admission of one logical call to the game. The ticket is taken once, right before the first
/// contact, and then held for the whole call, so its Version call, retries and prerequisite RPCs
/// continue even if the path opens.
pub(crate) struct PathAdmission<'a> {
    path: &'a PathHealth,
    ticket: Option<Ticket<'a>>,
}
impl PathAdmission<'_> {
    pub(crate) fn require(&mut self) -> Result<(), AppError> {
        if self.ticket.is_none() {
            self.ticket = Some(self.path.admit().ok_or(AppError::UpstreamUnavailable)?);
        }
        Ok(())
    }
}

/// The health of both paths, and the accounts that a fault may be charged to. It outlives reloads of
/// accounts and of the protocol.
pub(crate) struct Paths {
    region: Region,
    policy: PoolPolicy,
    accounts: Arc<Accounts>,
    /// Shared by every account and anonymous call of the region.
    game: PathHealth,
    /// Only for a region that logs in through the SDK.
    sdk: Option<PathHealth>,
}
impl Paths {
    pub(crate) fn new(
        region: Region,
        policy: PoolPolicy,
        accounts: Arc<Accounts>,
        with_sdk: bool,
    ) -> Self {
        let sdk = with_sdk.then(|| PathHealth::new(&policy, false));
        Self {
            region,
            game: PathHealth::new(&policy, true),
            sdk,
            policy,
            accounts,
        }
    }
    /// The region begins to count.
    pub(crate) fn begin_metrics(&self) {
        metrics::begin(self.region, self.each().map(|(upstream, _)| upstream));
    }
    fn each(&self) -> impl Iterator<Item = (Upstream, &PathHealth)> {
        let sdk = self.sdk.iter().map(|sdk| (Upstream::Sdk, sdk));
        [(Upstream::Game, &self.game)].into_iter().chain(sdk)
    }
    fn health(&self, upstream: Upstream) -> Option<&PathHealth> {
        match upstream {
            Upstream::Game => Some(&self.game),
            Upstream::Sdk => self.sdk.as_ref(),
        }
    }
    /// Whether calls are refused now, or only one of them is let through.
    pub(crate) fn is_open(&self, upstream: Upstream) -> bool {
        let health = self.health(upstream);
        health.is_some_and(|health| health.phase() != Phase::Closed)
    }
    /// The accounts and the paths for the operator.
    pub(crate) fn status(&self) -> Result<Value, AppError> {
        let mut status = self.accounts.status()?;
        status["path"] = self.game.status();
        if let Some(sdk) = &self.sdk {
            status["sdk_path"] = sdk.status();
        }
        Ok(status)
    }
    pub(crate) fn record_metrics(&self) {
        for (upstream, health) in self.each() {
            metrics::path(self.region, upstream, health.phase());
        }
    }
    /// For a call to the game that may not need it.
    pub(crate) fn admission(&self) -> PathAdmission<'_> {
        PathAdmission {
            path: &self.game,
            ticket: None,
        }
    }
    /// For a request to the SDK that is sent now.
    pub(crate) fn admit_sdk(&self) -> Result<Ticket<'_>, AppError> {
        let ticket = self.sdk.as_ref().and_then(PathHealth::admit);
        ticket.ok_or(AppError::UpstreamUnavailable)
    }
    /// Records one attempt on the game path (or the SDK path), withdraws the account charges of
    /// a streak that has just been attributed to the path, and logs transitions.
    fn record(&self, upstream: Upstream, source: Option<&str>, outcome: Outcome) {
        let sdk = upstream == Upstream::Sdk;
        let Some(path) = self.health(upstream) else {
            return;
        };
        let change = path.record(source, outcome);
        if let Some(streak) = change.attributed.filter(|_| !sdk) {
            self.accounts.revoke_path_failures(streak, &self.policy);
        }
        metrics::path_changed(self.region, upstream, &change.transition);
        let region = self.region.name();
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
    /// Applies the outcome of a login or a call to its account: the error, if it failed, and the
    /// `x-sirius-error-code` of the answer. Path-class faults are charged as the path health decides.
    pub(crate) fn report(&self, account: &Account, error: Option<&AppError>, code: Option<&str>) {
        let policy = &self.policy;
        let charge = self.game.charge();
        account.report(error, code, policy, charge);
        // The streak may have been attributed to the path between `charge()` and the charge
        // landing; withdraw it then, as the attribution itself would have.
        if let Charge::Account {
            streak: Some(streak),
        } = charge
        {
            if self.game.attributed(streak) {
                account.revoke_path_failures(streak, policy);
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn for_test(&self, upstream: Upstream) -> &PathHealth {
        self.health(upstream).unwrap()
    }
}
