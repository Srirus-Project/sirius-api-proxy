//! The version headers of the calls: when a Version call has to renew them, and what every answer
//! says about them. The rules are in [`state`].
mod state;

pub(crate) use state::{Renewal, Signal, VersionHeaders, VersionNeed, VersionState};

use crate::{
    catalog::select_platform,
    client::GameClient,
    path_health::Ticket,
    rpc::{header, RpcKind},
    state::{Cdn, Observed, Report},
};
use chrono::Utc;
use hyper::header::HeaderMap;
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    header::header_value,
    names::safe_version,
    rpc::{CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH, VERSION},
};
use sirius_protocol::ProtocolBundle;
use std::sync::Arc;
use tokio::time::Instant;

/// The Master data that the game announced in one VERSION answer. What other calls observe after
/// that answer does not get into it, so calls that fail at the same time do not matter.
///
/// Deliberately not Debug or Serialize: this holds a CDN password.
pub struct AnnouncedMaster {
    /// Safe as a path component.
    pub version: String,
    /// Asset version of the same answer, when the game reported one.
    pub resource_version: Option<String>,
    pub cdn_root: String,
    /// The configured password of that root, unless the game announced another one.
    pub cdn_password: Option<String>,
}
/// What a VERSION answer says.
#[derive(Clone)]
pub(crate) struct Announcement {
    version: String,
    resource_version: Option<String>,
    observed: Observed,
}
impl GameClient {
    /// Asks the game for its Master data. The answer may be shared with identical calls, but what
    /// other calls observe in the meantime is left out.
    pub async fn announced_master(self: &Arc<Self>) -> Result<AnnouncedMaster, AppError> {
        let answer = self
            .call_selected(VERSION, json!({}), None, None, None)
            .await?;
        let announced = answer.announcement.ok_or(AppError::MasterUnavailable)?;
        let Observed { cdn, maintenance } = announced.observed;
        // The game can say so in a successful answer, too.
        if maintenance {
            return Err(AppError::Maintenance(0));
        }
        if !safe_version(&announced.version) {
            return Err(AppError::MasterUnavailable);
        }
        let Cdn {
            root,
            credential_valid,
        } = cdn;
        Ok(AnnouncedMaster {
            version: announced.version,
            resource_version: announced.resource_version,
            cdn_password: self
                .cdn_secrets
                .get(&root)
                .filter(|_| credential_valid)
                .cloned(),
            cdn_root: root,
        })
    }
    pub(crate) async fn version_need(&self, kind: RpcKind) -> VersionNeed {
        let state = self.state.lock().await;
        state.version().need(kind, Instant::now())
    }
    /// Runs the Version call that a call needs first, single-flight under `bootstrap_lock`. Without
    /// a version an authenticated call fails closed with the bootstrap error. A refresh keeps the
    /// previous headers when it fails, uses at most half of the remaining deadline, and is
    /// skipped (not awaited) by others while an age-only refresh runs. Version is anonymous:
    /// neither kind touches account health.
    pub(crate) async fn ensure_version<'s>(
        &'s self,
        protocol: &ProtocolBundle,
        kind: RpcKind,
        ticket: &mut Option<Ticket<'s>>,
        deadline: Instant,
    ) -> Result<(), AppError> {
        let _lock = match self.version_need(kind).await {
            VersionNeed::Fresh => return Ok(()),
            VersionNeed::Refresh { wait: false } => match self.bootstrap_lock.try_lock() {
                Ok(guard) => guard,
                Err(_) => return Ok(()),
            },
            VersionNeed::Required | VersionNeed::Refresh { wait: true } => {
                self.bootstrap_lock.lock().await
            }
        };
        match self.version_need(kind).await {
            VersionNeed::Fresh => Ok(()),
            VersionNeed::Required => {
                self.admit_path(ticket)?;
                self.execute(protocol, VERSION, json!({}), deadline)
                    .await
                    .result
                    .map(drop)
            }
            VersionNeed::Refresh { .. } => {
                // An open path refuses the call itself later, unless a cache hit answers it.
                if self.admit_path(ticket).is_err() {
                    return Ok(());
                }
                let now = Instant::now();
                let until = now + deadline.saturating_duration_since(now) / 2;
                let refreshed = tokio::time::timeout_at(
                    until,
                    self.execute(protocol, VERSION, json!({}), until),
                )
                .await
                .map_or(Err(AppError::Timeout), |answered| answered.result);
                if let Err(error) = refreshed {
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
    pub(crate) async fn adopt_version(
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
            state.answered(report, &self.cdn_secrets, Utc::now())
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
