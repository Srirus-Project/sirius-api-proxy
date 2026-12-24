//! The version headers of the calls: which ones a request carries, when a Version call has to renew
//! them, and what every answer says about them.
use crate::{
    catalog::{resource_version_component, select_platform},
    client::GameClient,
    path_health::Ticket,
    rpc::{application_code, header, UNDER_MAINTENANCE},
};
use chrono::{DateTime, Utc};
use hyper::header::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    names::safe_version,
    rpc::{authenticated, CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH, PLAYER_LOGIN, VERSION},
};
use sirius_protocol::ProtocolBundle;
use std::{sync::Arc, time::Duration};

/// Wait between Master version refreshes that failed or did not change the version.
const VERSION_RETRY: Duration = Duration::from_secs(30);
/// What a call needs before its RPC can carry usable version headers.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum VersionNeed {
    Fresh,
    /// No version yet: an authenticated call cannot be sent without one.
    Required,
    /// Too old or reported stale; `wait` when stale, so callers do not repeat the stale header.
    Refresh {
        wait: bool,
    },
}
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
/// What a VERSION answer says beside its body.
#[derive(Clone)]
pub(crate) struct Announcement {
    version: String,
    resource_version: Option<String>,
    cdn: Cdn,
    maintenance: bool,
}
/// The CDN as of one answer. What its headers leave out is as earlier answers announced it.
#[derive(Clone)]
pub(crate) struct Cdn {
    root: String,
    credential_valid: bool,
}
/// The versions that one request states. A header without a version is left out.
pub(crate) struct VersionHeaders {
    pub(crate) master: Option<String>,
    pub(crate) resource: Option<String>,
}
impl GameClient {
    /// Asks the game for its Master data. The answer may be shared with identical calls, but what
    /// other calls observe in the meantime is left out.
    pub async fn announced_master(self: &Arc<Self>) -> Result<AnnouncedMaster, AppError> {
        let answer = self
            .call_selected(VERSION, json!({}), None, None, None)
            .await?;
        let announced = answer.announcement.ok_or(AppError::MasterUnavailable)?;
        // The game can say so in a successful answer, too.
        if announced.maintenance {
            return Err(AppError::Maintenance(0));
        }
        if !safe_version(&announced.version) {
            return Err(AppError::MasterUnavailable);
        }
        let Cdn {
            root,
            credential_valid,
        } = announced.cdn;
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
    /// Authenticated calls need the Master version (and, on Global, the resource version).
    /// Headers older than `version_max_age_seconds`, or reported stale by the game, are due for
    /// a refresh unless a failed refresh is still backing off. Version itself and PlayerLogin
    /// never wait for one.
    pub(crate) async fn version_need(&self, route: &str) -> VersionNeed {
        if matches!(route, VERSION | PLAYER_LOGIN) {
            return VersionNeed::Fresh;
        }
        let state = self.state.lock().await;
        let missing = state.observation.master_version.is_none()
            || (self.settings.region.family().requires_resource_version()
                && state.observation.resource_version.is_none());
        if missing && authenticated(route) {
            return VersionNeed::Required;
        }
        let now = tokio::time::Instant::now();
        if state.observation.master_version.is_none()
            || state.version_retry_at.is_some_and(|at| now < at)
        {
            return VersionNeed::Fresh;
        }
        if state.version_suspect {
            VersionNeed::Refresh { wait: true }
        } else if state.version_fresh_until.is_none_or(|at| now >= at) {
            VersionNeed::Refresh { wait: false }
        } else {
            VersionNeed::Fresh
        }
    }
    /// Runs the Version call a route needs first, single-flight under `bootstrap_lock`. Without
    /// a version an authenticated call fails closed with the bootstrap error. A refresh keeps the
    /// previous headers when it fails, uses at most half of the remaining deadline, and is
    /// skipped (not awaited) by others while an age-only refresh runs. Version is anonymous:
    /// neither kind touches account health.
    pub(crate) async fn ensure_version<'s>(
        &'s self,
        protocol: &ProtocolBundle,
        route: &str,
        ticket: &mut Option<Ticket<'s>>,
        deadline: tokio::time::Instant,
    ) -> Result<(), AppError> {
        let _lock = match self.version_need(route).await {
            VersionNeed::Fresh => return Ok(()),
            VersionNeed::Refresh { wait: false } => match self.bootstrap_lock.try_lock() {
                Ok(guard) => guard,
                Err(_) => return Ok(()),
            },
            _ => self.bootstrap_lock.lock().await,
        };
        match self.version_need(route).await {
            VersionNeed::Fresh => Ok(()),
            VersionNeed::Required => {
                self.admit_path(ticket)?;
                self.execute(protocol, VERSION, json!({}), None, deadline)
                    .await
                    .result
                    .map(drop)
            }
            VersionNeed::Refresh { .. } => {
                // An open path refuses the call itself later, unless a cache hit answers it.
                if self.admit_path(ticket).is_err() {
                    return Ok(());
                }
                let now = tokio::time::Instant::now();
                let until = now + deadline.saturating_duration_since(now) / 2;
                let refreshed = tokio::time::timeout_at(
                    until,
                    self.execute(protocol, VERSION, json!({}), None, until),
                )
                .await
                .map_or(Err(AppError::Timeout), |answered| answered.result);
                if let Err(error) = refreshed {
                    self.state.lock().await.version_retry_at =
                        Some(tokio::time::Instant::now() + VERSION_RETRY);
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
    pub(crate) async fn version_headers(&self, route: &str) -> VersionHeaders {
        let state = self.state.lock().await;
        // Global PlayerLogin is sent like the client's login: no version or player headers.
        // A Version call after a mismatch omits the rejected header, like the first Version
        // call of every process.
        let omit = route == PLAYER_LOGIN || (route == VERSION && state.version_suspect);
        VersionHeaders {
            master: state.observation.master_version.clone().filter(|_| !omit),
            resource: state.observation.resource_version.clone(),
        }
    }
    /// Takes over the versions of a VERSION answer. `cdn` and `maintenance` are what its headers
    /// say.
    pub(crate) async fn adopt_version(
        &self,
        value: &Value,
        md: &HeaderMap,
        cdn: Cdn,
        maintenance: bool,
    ) -> Result<Announcement, AppError> {
        let version = value
            .get("version")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 256 && s.parse::<HeaderValue>().is_ok())
            .ok_or(AppError::Protocol)?;
        let body_resource = value
            .get("resourceVersion")
            .and_then(Value::as_str)
            .filter(|v| safe_version(v))
            .map(str::to_owned);
        // JP VersionResponse has no resource field; its asset version is carried by the
        // x-asset-version header of the same response (selected like resource snapshots).
        let asset = body_resource.clone().or_else(|| {
            header(md, "x-asset-version")
                .and_then(|raw| {
                    select_platform(raw, &self.settings.client_version, self.settings.platform).ok()
                })
                .map(|(version, _)| version)
                .filter(|v| safe_version(v))
        });
        let mut state = self.state.lock().await;
        let now = tokio::time::Instant::now();
        if state.version_suspect && state.observation.master_version.as_deref() == Some(version) {
            // The game still announces the version it called stale: do not refresh on
            // every mismatch.
            state.version_retry_at = Some(now + VERSION_RETRY);
            tracing::warn!(
                error_code = MASTER_VERSION_MISMATCH,
                region = self.settings.region.name(),
                "Version returned the Master version the game reported as stale"
            );
        } else {
            state.version_retry_at = None;
        }
        state.version_suspect = false;
        state.version_fresh_until =
            Some(now + Duration::from_secs(self.settings.upstream.version_max_age_seconds));
        state.observation.master_version = Some(version.to_string());
        if self
            .settings
            .region
            .family()
            .builds_snapshots_from_catalog()
        {
            // Global responses carry `x-asset-version: unknown`; only the body counts.
            state.global_version = body_resource
                .clone()
                .filter(|v| resource_version_component(v))
                .map(|v| (v, Utc::now()));
            state.snapshot_stale = true;
        }
        state.observation.resource_version = body_resource;
        Ok(Announcement {
            version: version.to_string(),
            resource_version: asset,
            cdn,
            maintenance,
        })
    }
    /// Records a gRPC answer; `sent_version` is the `x-master-version` the request carried.
    /// Returns the CDN as of this answer.
    pub(crate) async fn observe(
        &self,
        md: &HeaderMap,
        status: Option<u16>,
        sent_version: Option<&str>,
    ) -> Cdn {
        let mut s = self.state.lock().await;
        s.observation.observed_at = Some(Utc::now());
        s.observation.grpc_status = status;
        s.observation.application_code = application_code(md);
        s.observation.maintenance =
            s.observation.application_code.as_deref() == Some(UNDER_MAINTENANCE);
        let region = self.settings.region.name();
        match s.observation.application_code.as_deref() {
            // Only a mismatch for the version still in use: a late answer to a replaced header
            // says nothing about the current one. The trailer's own version is never adopted;
            // VERSION stays the only source of the version pair.
            Some(MASTER_VERSION_MISMATCH)
                if !s.version_suspect
                    && sent_version.is_some()
                    && sent_version == s.observation.master_version.as_deref() =>
            {
                s.version_suspect = true;
                tracing::warn!(
                    error_code = MASTER_VERSION_MISMATCH,
                    region,
                    status,
                    "game reported a stale Master version; refreshing before the next call"
                );
            }
            Some(CLIENT_UPDATE_REQUIRED) if !s.client_update_required => {
                s.client_update_required = true;
                tracing::warn!(
                    error_code = CLIENT_UPDATE_REQUIRED,
                    region,
                    status,
                    "game requires a newer client; raise client_version"
                );
            }
            _ if status == Some(0) => s.client_update_required = false,
            _ => {}
        }
        s.observation.server_time = header(md, "x-server-time")
            .filter(|v| DateTime::parse_from_rfc3339(v).is_ok())
            .map(str::to_owned);
        if status != Some(0) {
            s.snapshot_stale = true;
        }
        if let Some(root) = header(md, "x-sirius-env") {
            if root != s.cdn_root {
                s.snapshot_stale = true;
                s.credential_valid = false;
            }
            s.cdn_root = root.to_owned();
        }
        if let Some(credential) = header(md, "x-sirius-cred") {
            s.credential_valid = self
                .cdn_secrets
                .get(&s.cdn_root)
                .is_some_and(|c| c == credential);
            if !s.credential_valid {
                s.snapshot_stale = true;
            }
        }
        Cdn {
            root: s.cdn_root.clone(),
            credential_valid: s.credential_valid,
        }
    }
}
