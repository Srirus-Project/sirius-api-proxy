//! Background catalog observation and durable updater reconciliation.
use crate::{
    asset_dispatch_admin::{DispatchStatus, ObservationStatus, ReconcileStatus},
    asset_jobs::{self, Operation, Request, Status},
    asset_outbox::{Entry, Identity, Outbox, State},
    error::AppError,
    resources::ResourceSnapshot,
};
use serde::Deserialize;
use sirius_core::{digest::digest, scope::Scope, secret::secret};
use sirius_dispatch::source::SnapshotSource;
use std::{path::PathBuf, time::Duration};
use tokio::sync::watch;
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub state_directory: PathBuf,
    pub interval_seconds: u64,
    pub request_timeout_ms: u64,
    pub history_capacity: usize,
    pub targets: Vec<Target>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub origin: String,
    pub token_env: String,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub allow_http: bool,
    pub profile: String,
    pub profile_revision: String,
    pub require_full_catalog: bool,
    pub require_full_export: bool,
    pub require_publication: bool,
}
impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.state_directory.as_os_str().is_empty()
            || !(1..=16).contains(&self.targets.len())
            || !(10..=86400).contains(&self.interval_seconds)
            || !(100..=300_000).contains(&self.request_timeout_ms)
            || !(1..=100_000).contains(&self.history_capacity)
        {
            return Err(AppError::Config("invalid asset dispatch bounds"));
        }
        let mut keys = std::collections::HashSet::new();
        for target in &self.targets {
            if target.token_env.is_empty()
                || target.token_env.len() > 256
                || !target
                    .token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !keys.insert((destination(&target.origin)?, target.profile.clone()))
            {
                return Err(AppError::Config(
                    "invalid or duplicate asset dispatch target",
                ));
            }
            asset_jobs::Client::new(
                &target.origin,
                "configuration-validation",
                target.allow_http,
                self.request_timeout_ms,
            )
            .and_then(|client| client.with_user_agent(target.user_agent.as_deref()))
            .map_err(|_| AppError::Config("invalid asset dispatch transport"))?;
            identity(
                target,
                &ResourceSnapshot {
                    schema_version: 2,
                    region: crate::region::Region::Jp,
                    environment: "validation".into(),
                    platform: "iOS",
                    client_version: "1".into(),
                    protocol_version: "1".into(),
                    master_version: None,
                    resource_version: "1".into(),
                    platform_hash: "hash".into(),
                    effective_cdn_root: String::new(),
                    credential_ref: String::new(),
                    observed_at: chrono::Utc::now(),
                    source: "remote",
                    catalog_layout: None,
                    catalog_url: None,
                    bundle_base_url: None,
                    cdn_authorization: None,
                },
            )?
            .key()
            .map_err(|_| AppError::Config("invalid asset dispatch profile"))?;
        }
        Ok(())
    }
    /// Reads the token of every target, in their order.
    pub(crate) fn tokens(&self) -> Result<Vec<String>, AppError> {
        self.targets.iter().map(|t| secret(&t.token_env)).collect()
    }
}
/// What a [`Worker`] is built from.
pub struct Settings {
    /// What the state directory belongs to.
    pub scope: Scope,
    pub policy: Config,
    /// One for every target of `policy`.
    pub tokens: Vec<String>,
}
fn destination(origin: &str) -> Result<String, AppError> {
    let url =
        url::Url::parse(origin).map_err(|_| AppError::Config("invalid asset dispatch origin"))?;
    Ok(digest(url.as_str().as_bytes()))
}
fn identity(target: &Target, s: &ResourceSnapshot) -> Result<Identity, AppError> {
    Ok(Identity {
        destination_sha256: destination(&target.origin)?,
        request: Request {
            region: s.region,
            profile: target.profile.clone(),
            operation: Operation::Update,
        },
        profile_revision: target.profile_revision.clone(),
        environment: s.environment.clone(),
        platform: s.platform.into(),
        resource_version: s.resource_version.clone(),
        platform_hash: s.platform_hash.clone(),
        require_full_catalog: target.require_full_catalog,
        require_full_export: target.require_full_export,
        require_publication: target.require_publication,
    })
}
struct Remote {
    config: Target,
    digest: String,
    client: asset_jobs::Client,
}
pub struct Worker {
    source: Box<dyn SnapshotSource>,
    region: crate::region::Region,
    environment: String,
    platform: String,
    config: Config,
    outbox: Outbox,
    remotes: Vec<Remote>,
    control: crate::asset_dispatch_admin::Control,
    commands: tokio::sync::mpsc::Receiver<crate::asset_dispatch_admin::Command>,
    /// Busy answers (429/503) per entry since this process started; bounded by
    /// [`MAX_REFUSALS`] before the entry fails as `submission_refused`.
    refusals: std::collections::HashMap<String, u32>,
    status: watch::Sender<DispatchStatus>,
    /// Transport failures in the current reconciliation pass.
    transport_errors: usize,
}
/// Every code this worker persists; the status route counts any other code as `other`.
pub(crate) const FAILURE_CODES: &[&str] = &[
    "target_removed",
    "submission_ambiguous",
    "job_identity_mismatch",
    "job_failed",
    "job_cancelled",
    "outcome_mismatch",
    "job_pruned",
    "submission_refused",
    "submission_rejected",
    "submission_unauthorized",
    "idempotency_conflict",
    "asset_dispatch_request_invalid",
    "invalid_job_response",
];
/// Like the original's busy retry (10 × one interval), but only for answers that guarantee the
/// updater did not accept the job; the same Idempotency-Key is reused.
const MAX_REFUSALS: u32 = 10;
/// Terminal classification of a submission the updater answered with a definite HTTP status.
fn rejected_submission(status: u16) -> Option<&'static str> {
    match status {
        400 | 404 | 405 | 413 | 415 | 422 => Some("submission_rejected"),
        401 | 403 => Some("submission_unauthorized"),
        409 => Some("idempotency_conflict"),
        _ => None,
    }
}
/// Log label for a target without its origin or token.
fn target_label(entry: &Entry) -> &str {
    let digest = &entry.identity.destination_sha256;
    &digest[..digest.len().min(12)]
}
impl Worker {
    pub fn new(
        settings: Settings,
        source: Box<dyn SnapshotSource>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let Settings {
            scope,
            policy: cfg,
            tokens,
        } = settings;
        cfg.validate()?;
        if tokens.len() != cfg.targets.len() {
            return Err(AppError::Config("asset dispatch needs one token for every target").into());
        }
        let mut remotes = Vec::new();
        for (target, token) in cfg.targets.iter().zip(&tokens) {
            let digest = destination(&target.origin)?;
            let client = asset_jobs::Client::new(
                &target.origin,
                token,
                target.allow_http,
                cfg.request_timeout_ms,
            )?
            .with_user_agent(target.user_agent.as_deref())?;
            if client.origin_repaired() {
                tracing::warn!(
                    region = scope.region.name(),
                    profile = target.profile.as_str(),
                    target = &digest[..12],
                    error_code = "asset_dispatch_origin_spelling",
                    "Asset updater origin has whitespace, a backslash or more than 2048 characters; write it plainly"
                );
            }
            remotes.push(Remote {
                digest,
                client,
                config: target.clone(),
            });
        }
        let outbox = Outbox::open(&cfg.state_directory, cfg.history_capacity)?;
        if outbox.entries().values().any(|e| {
            e.identity.request.region != scope.region
                || e.identity.environment != scope.environment
                || e.identity.platform != scope.platform.name()
        }) {
            return Err(AppError::Config(
                "asset dispatch state belongs to another region or environment",
            )
            .into());
        }
        let (control, commands, status) = crate::asset_dispatch_admin::channel(
            DispatchStatus::pending(&outbox, cfg.history_capacity),
        );
        Ok(Self {
            control,
            commands,
            status,
            transport_errors: 0,
            region: scope.region,
            environment: scope.environment,
            platform: scope.platform.name().into(),
            source,
            config: cfg,
            outbox,
            remotes,
            refusals: Default::default(),
        })
    }
    pub fn control(&self) -> crate::asset_dispatch_admin::Control {
        self.control.clone()
    }
    /// Observation does not dispatch synchronously from any public/internal snapshot route.
    pub fn observe(
        &mut self,
        snapshot: &ResourceSnapshot,
    ) -> Result<(), crate::asset_outbox::Error> {
        if snapshot.region != self.region
            || snapshot.environment != self.environment
            || snapshot.platform != self.platform
        {
            return Err(crate::asset_outbox::Error::Invalid);
        }
        for remote in &self.remotes {
            let value = identity(&remote.config, snapshot)
                .map_err(|_| crate::asset_outbox::Error::Invalid)?;
            self.outbox.observe(value)?;
        }
        Ok(())
    }
    /// Publishes counts, time and outcome (never error text) of this pass.
    pub async fn reconcile(&mut self) -> Result<(), crate::asset_outbox::Error> {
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
                    "storage_failed"
                },
                batch,
                transport_errors,
            })
        });
        result
    }
    async fn reconcile_batch(
        &mut self,
        batch: &mut usize,
    ) -> Result<(), crate::asset_outbox::Error> {
        let entries = self.outbox.next_batch(16)?;
        *batch = entries.len();
        for (key, entry) in entries {
            let Some(remote) = self.remotes.iter().find(|r| {
                r.digest == entry.identity.destination_sha256
                    && r.config.profile == entry.identity.request.profile
            }) else {
                self.fail(&key, &entry, "target_removed", None)?;
                continue;
            };
            let pending = matches!(entry.state, State::Pending);
            let result = match &entry.state {
                State::Pending => {
                    self.outbox.begin_send(&key)?;
                    // Make the persisted `sending` visible before a possibly long POST.
                    self.publish(|_| {});
                    remote.client.submit(&entry.identity.request, &key).await
                }
                State::Sending { .. } => {
                    // No remote retention guarantee exists: never replay an ambiguous POST automatically.
                    self.fail(&key, &entry, "submission_ambiguous", None)?;
                    continue;
                }
                State::Submitted { job_id } => {
                    remote.client.get(job_id, &entry.identity.request).await
                }
                _ => continue,
            };
            match result {
                Ok(job) => {
                    let expected = digest(key.as_bytes());
                    if job.idempotency_sha256.as_deref() != Some(expected.as_str()) {
                        self.fail(&key, &entry, "job_identity_mismatch", None)?;
                        continue;
                    }
                    if pending {
                        self.outbox.acknowledge(&key, &job.id)?;
                        self.refusals.remove(&key);
                    }
                    match job.status {
                        Status::Failed => self.fail(&key, &entry, "job_failed", None)?,
                        Status::Cancelled => self.fail(&key, &entry, "job_cancelled", None)?,
                        Status::Completed => {
                            if let Some(outcome) =
                                job.outcome.filter(|o| matches_outcome(&entry.identity, o))
                            {
                                self.outbox.complete(
                                    &key,
                                    &job.id,
                                    &outcome.verification.catalog_sha256,
                                    outcome.publication_id,
                                )?;
                            } else {
                                self.fail(&key, &entry, "outcome_mismatch", None)?;
                            }
                        }
                        _ => {}
                    }
                }
                Err(asset_jobs::Error::Status(404))
                    if matches!(entry.state, State::Submitted { .. }) =>
                {
                    self.fail(&key, &entry, "job_pruned", Some(404))?
                }
                // A definite answer to the POST: the updater did not accept the job.
                Err(asset_jobs::Error::Status(status @ (429 | 503))) if pending => {
                    let refusals = self.refusals.entry(key.clone()).or_default();
                    *refusals += 1;
                    if *refusals >= MAX_REFUSALS {
                        self.refusals.remove(&key);
                        self.fail(&key, &entry, "submission_refused", Some(status))?;
                    } else {
                        self.outbox.refused(&key)?;
                        tracing::warn!(
                            region = self.region.name(),
                            profile = entry.identity.request.profile.as_str(),
                            target = target_label(&entry),
                            stage = "submit",
                            status,
                            error_code = "asset_dispatch_busy",
                            "Asset updater is busy; the job will be submitted again"
                        );
                    }
                }
                Err(asset_jobs::Error::Status(status)) if pending => {
                    if let Some(code) = rejected_submission(status) {
                        self.refusals.remove(&key);
                        self.fail(&key, &entry, code, Some(status))?;
                    } else {
                        self.transport_warning(&entry, pending, Some(status));
                    }
                }
                // Raised before any request is sent (invalid key or request).
                Err(asset_jobs::Error::Config) if pending => {
                    self.fail(&key, &entry, "asset_dispatch_request_invalid", None)?
                }
                Err(asset_jobs::Error::Protocol) => {
                    self.fail(&key, &entry, "invalid_job_response", None)?
                }
                Err(asset_jobs::Error::Status(status)) => {
                    self.transport_warning(&entry, pending, Some(status))
                }
                Err(_) => self.transport_warning(&entry, pending, None),
            }
        }
        Ok(())
    }
    fn fail(
        &mut self,
        key: &str,
        entry: &Entry,
        code: &str,
        status: Option<u16>,
    ) -> Result<(), crate::asset_outbox::Error> {
        self.outbox.fail(key, code)?;
        self.refusals.remove(key);
        tracing::warn!(
            region = self.region.name(),
            profile = entry.identity.request.profile.as_str(),
            target = target_label(entry),
            status,
            error_code = code,
            "Asset dispatch requires operator reconciliation"
        );
        Ok(())
    }
    fn transport_warning(&mut self, entry: &Entry, pending: bool, status: Option<u16>) {
        self.transport_errors += 1;
        tracing::warn!(
            region = self.region.name(),
            profile = entry.identity.request.profile.as_str(),
            target = target_label(entry),
            stage = if pending { "submit" } else { "poll" },
            status,
            error_code = "asset_dispatch_transport",
            "Asset job request failed; persisted state retained"
        );
    }
    /// Applies `change` and refreshes the timestamp and working-ledger counts.
    fn publish(&self, change: impl FnOnce(&mut DispatchStatus)) {
        let (entries, failed_by_code) = crate::asset_dispatch_admin::summarize(
            &self.outbox,
            self.config.history_capacity,
            &self.refusals,
        );
        self.status.send_modify(|s| {
            change(s);
            s.updated_at = chrono::Utc::now();
            s.entries = entries;
            s.failed_by_code = failed_by_code;
        });
    }
    pub async fn run(mut self, mut stop: watch::Receiver<bool>) {
        let reason = self.cycles(&mut stop).await;
        self.publish(|s| {
            s.status = "stopped";
            s.stop_reason = Some(reason);
            s.cycle_started_at = None;
            s.next_cycle_at = None;
        });
    }
    /// Returns the stop reason reported by the status route.
    async fn cycles(&mut self, stop: &mut watch::Receiver<bool>) -> &'static str {
        loop {
            if *stop.borrow() {
                return "shutdown";
            }
            self.publish(|s| {
                s.status = "observing";
                s.cycle_started_at = Some(chrono::Utc::now());
                s.next_cycle_at = None;
            });
            let snapshot =
                tokio::select! {r=self.source.refresh()=>r,_=stop.changed()=>return "shutdown"};
            let (result, resource_version) = match snapshot {
                Ok(snapshot) => match self.observe(&snapshot) {
                    Ok(()) => ("recorded", Some(snapshot.resource_version)),
                    Err(error) => {
                        tracing::error!(
                            error_code = "asset_outbox_observe",
                            "Failed to persist asset observation"
                        );
                        let result = match error {
                            crate::asset_outbox::Error::Full => "capacity_exhausted",
                            crate::asset_outbox::Error::Invalid => "rejected",
                            crate::asset_outbox::Error::Storage
                            | crate::asset_outbox::Error::Locked => "storage_failed",
                        };
                        (result, None)
                    }
                },
                Err(_) => {
                    tracing::warn!(
                        error_code = "asset_observation_failed",
                        "Asset version observation unavailable"
                    );
                    ("unavailable", None)
                }
            };
            self.publish(|s| {
                s.status = "reconciling";
                s.last_observation = Some(ObservationStatus {
                    at: chrono::Utc::now(),
                    result,
                    resource_version,
                });
            });
            let result = tokio::select! {r=self.reconcile()=>r,_=stop.changed()=>return "shutdown"};
            if result.is_err() {
                tracing::error!(
                    error_code = "asset_outbox_storage",
                    "Asset dispatch stopped after persistence failure"
                );
                return "asset_outbox_storage";
            }
            let interval = self.config.interval_seconds;
            self.publish(|s| {
                let now = chrono::Utc::now();
                s.status = "idle";
                s.cycle_started_at = None;
                s.last_cycle_at = Some(now);
                s.next_cycle_at = Some(now + chrono::TimeDelta::seconds(interval as i64));
            });
            let pause = tokio::time::sleep(Duration::from_secs(interval));
            tokio::pin!(pause);
            loop {
                tokio::select! {
                    biased;
                    _ = stop.changed() => return "shutdown",
                    _ = &mut pause => break,
                    Some(command) = self.commands.recv() => {
                        crate::asset_dispatch_admin::handle(command, &mut self.outbox);
                        self.publish(|_| {});
                    }
                }
            }
        }
    }
}
fn matches_outcome(identity: &Identity, o: &asset_jobs::Outcome) -> bool {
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
