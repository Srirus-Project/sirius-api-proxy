//! The version headers of the calls: when a Version call has to renew them, and what every answer
//! says about them. The rules are in [`crate::state`].
use crate::{
    catalog::select_platform,
    codes::{header, CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH},
    kind::RpcKind,
    path::PathAdmission,
    settings::GameSettings,
    state::{Observed, Renewal, Report, Signal, State, VersionNeed},
};
use chrono::Utc;
use hyper::header::HeaderMap;
use serde_json::Value;
use sirius_core::{error::AppError, header::header_value, names::safe_version};
use std::{future::Future, sync::Arc};
use tokio::{
    sync::Mutex,
    time::{timeout_at, Instant},
};

/// What a VERSION answer says.
#[derive(Clone)]
pub(crate) struct Announcement {
    pub(crate) version: String,
    pub(crate) resource_version: Option<String>,
    pub(crate) observed: Observed,
}
/// Keeps the versions in the state new. It does not send the Version call itself.
pub(crate) struct Versions {
    settings: Arc<GameSettings>,
    state: Arc<Mutex<State>>,
    /// Held during the Version call that a call needs first.
    renewing: Mutex<()>,
}
impl Versions {
    pub(crate) fn new(settings: Arc<GameSettings>, state: Arc<Mutex<State>>) -> Self {
        Self {
            settings,
            state,
            renewing: Mutex::new(()),
        }
    }
    async fn need(&self, kind: RpcKind) -> VersionNeed {
        let state = self.state.lock().await;
        state.version().need(kind, Instant::now())
    }
    /// Runs the Version call that a call needs first, one at a time: `ask` sends it and has to end
    /// at the time it gets. Without a version an authenticated call fails closed with the error of
    /// that call. A refresh keeps the previous headers when it fails, uses at most half of the
    /// remaining deadline, and is skipped (not awaited) by others while an age-only refresh runs.
    /// Version is anonymous: neither kind touches account health.
    pub(crate) async fn ensure<F>(
        &self,
        kind: RpcKind,
        path: &mut PathAdmission<'_>,
        deadline: Instant,
        ask: impl FnOnce(Instant) -> F,
    ) -> Result<(), AppError>
    where
        F: Future<Output = Result<(), AppError>>,
    {
        let _renewing = match self.need(kind).await {
            VersionNeed::Fresh => return Ok(()),
            VersionNeed::Refresh { wait: false } => match self.renewing.try_lock() {
                Ok(guard) => guard,
                Err(_) => return Ok(()),
            },
            VersionNeed::Required | VersionNeed::Refresh { wait: true } => {
                self.renewing.lock().await
            }
        };
        match self.need(kind).await {
            VersionNeed::Fresh => Ok(()),
            VersionNeed::Required => {
                path.require()?;
                ask(deadline).await
            }
            VersionNeed::Refresh { .. } => {
                // An open path refuses the call itself later, unless a cache hit answers it.
                if path.require().is_err() {
                    return Ok(());
                }
                let now = Instant::now();
                let until = now + deadline.saturating_duration_since(now) / 2;
                let refreshed = timeout_at(until, ask(until)).await;
                if let Err(error) = refreshed.unwrap_or(Err(AppError::Timeout)) {
                    let mut state = self.state.lock().await;
                    state.version_refresh_failed(Instant::now());
                    drop(state);
                    tracing::warn!(
                        error_code = error.code(),
                        region = self.settings.region.name(),
                        "Master version refresh failed; keeping the previous version headers"
                    );
                }
                Ok(())
            }
        }
    }
    /// Takes over the versions of a VERSION answer. `observed` is what the state says after its
    /// headers.
    pub(crate) async fn adopt(
        &self,
        value: &Value,
        metadata: &HeaderMap,
        observed: Observed,
    ) -> Result<Announcement, AppError> {
        let version = value
            .get("version")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 256 && header_value(s).is_some())
            .ok_or(AppError::Protocol)?;
        let body_resource = value
            .get("resourceVersion")
            .and_then(Value::as_str)
            .filter(|v| safe_version(v))
            .map(str::to_owned);
        // JP VersionResponse has no resource field; its asset version is carried by the
        // x-asset-version header of the same response (selected like resource snapshots).
        let asset = body_resource.clone().or_else(|| {
            header(metadata, "x-asset-version")
                .and_then(|raw| {
                    select_platform(raw, &self.settings.client_version, self.settings.platform).ok()
                })
                .map(|(version, _)| version)
                .filter(|v| safe_version(v))
        });
        let renewal = {
            let mut state = self.state.lock().await;
            state.version_renewed(version.into(), body_resource, Instant::now(), Utc::now())
        };
        if renewal == Renewal::StillStale {
            tracing::warn!(
                error_code = MASTER_VERSION_MISMATCH,
                region = self.settings.region.name(),
                "Version returned the Master version the game reported as stale"
            );
        }
        Ok(Announcement {
            version: version.into(),
            resource_version: asset,
            observed,
        })
    }
    /// Records an answer and reports what is new about the versions.
    pub(crate) async fn observe(&self, report: &Report<'_>) -> Observed {
        let (observed, signal) = {
            let mut state = self.state.lock().await;
            state.answered(report, Utc::now())
        };
        let region = self.settings.region.name();
        let status = report.grpc_status;
        match signal {
            None => {}
            Some(Signal::StaleMaster) => tracing::warn!(
                error_code = MASTER_VERSION_MISMATCH,
                region,
                status,
                "game reported a stale Master version; refreshing before the next call"
            ),
            Some(Signal::OutdatedClient) => tracing::warn!(
                error_code = CLIENT_UPDATE_REQUIRED,
                region,
                status,
                "game requires a newer client; raise client_version"
            ),
        }
        observed
    }
}
