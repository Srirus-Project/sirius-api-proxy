//! Background catalog observation and durable updater reconciliation.

mod error;
mod observe;
mod reconcile;
mod submit;

pub use error::Error;

use crate::{
    config::{Settings, Target},
    control::{
        command::{channel, handle, Command},
        summarize, Control, DispatchStatus, ObservationStatus, SHUTDOWN,
    },
    failure::FailureCode,
    jobs,
    metrics::Meter,
    outbox::{self, Entry, Identity, Outbox},
    progress::Cycle,
    source::SnapshotSource,
};
use observe::Observed;
use sirius_core::{error::AppError, scope::Scope};
use sirius_internal::snapshot::ResourceSnapshot;
use std::{collections::HashMap, ops::ControlFlow, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

/// A configured target with its credential.
struct Remote {
    target: Target,
    destination: String,
    client: jobs::Client,
}
impl Remote {
    fn receives(&self, identity: &Identity) -> bool {
        self.destination == identity.destination_sha256
            && self.target.profile == identity.request.profile
    }
}
/// Label for a target without its origin or token.
fn label(destination: &str) -> &str {
    &destination[..destination.len().min(12)]
}

/// The observations that are no failure.
const RECORDED: &str = "recorded";
const MAINTENANCE: &str = "maintenance";
/// The ledger could not be written.
const STORAGE_FAILED: &str = "storage_failed";
/// The request to an updater got no usable answer.
const TRANSPORT: &str = "asset_dispatch_transport";

/// The one owner of the ledger of a region.
pub struct Worker {
    source: Box<dyn SnapshotSource>,
    scope: Scope,
    interval_seconds: u64,
    capacity: usize,
    outbox: Outbox,
    remotes: Vec<Arc<Remote>>,
    control: Control,
    commands: mpsc::Receiver<Command>,
    /// Busy answers (429/503) per entry since this process started; bounded by
    /// [`submit::MAX_REFUSALS`] before the entry fails as `submission_refused`.
    refusals: HashMap<String, u32>,
    observed: Observed,
    /// Whether the game was under maintenance when it answered last.
    maintenance: bool,
    status: watch::Sender<DispatchStatus>,
    meter: Meter,
    /// Transport failures in the current reconciliation pass.
    transport_errors: usize,
}
impl Worker {
    pub fn new(settings: Settings, source: Box<dyn SnapshotSource>) -> Result<Self, Error> {
        let Settings {
            scope,
            policy,
            tokens,
        } = settings;
        policy.validate()?;
        if tokens.len() != policy.targets.len() {
            return Err(AppError::Config("asset dispatch needs one token for every target").into());
        }
        let mut remotes = Vec::new();
        for (target, token) in policy.targets.into_iter().zip(&tokens) {
            let destination = target.destination()?;
            let client = target.client(token, policy.request_timeout_ms)?;
            if client.origin_repaired() {
                tracing::warn!(
                    region = scope.region.name(),
                    profile = target.profile.as_str(),
                    target = label(&destination),
                    error_code = "asset_dispatch_origin_spelling",
                    "Asset updater origin has whitespace, a backslash or more than 2048 characters; write it plainly"
                );
            }
            remotes.push(Arc::new(Remote {
                target,
                destination,
                client,
            }));
        }
        let outbox = Outbox::open(&policy.state_directory, policy.history_capacity)?;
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
        let pending = DispatchStatus::pending(&outbox, policy.history_capacity);
        let meter = Meter::new(scope.region);
        meter.ledger(&pending.entries, &pending.failed_by_code);
        let (control, commands, status) = channel(pending);
        Ok(Self {
            source,
            scope,
            interval_seconds: policy.interval_seconds,
            capacity: policy.history_capacity,
            outbox,
            remotes,
            control,
            commands,
            refusals: HashMap::new(),
            observed: Observed::default(),
            maintenance: false,
            status,
            meter,
            transport_errors: 0,
        })
    }
    pub fn control(&self) -> Control {
        self.control.clone()
    }
    /// Ends a delivery for good.
    fn fail(
        &mut self,
        key: &str,
        entry: &Entry,
        code: FailureCode,
        status: Option<u16>,
    ) -> Result<(), outbox::Error> {
        self.outbox.fail(key, code)?;
        self.refusals.remove(key);
        tracing::warn!(
            region = self.scope.region.name(),
            profile = entry.identity.request.profile.as_str(),
            target = label(&entry.identity.destination_sha256),
            status,
            error_code = code.name(),
            "Asset dispatch requires operator reconciliation"
        );
        Ok(())
    }
    /// A request without a usable answer. The entry stays as it is for the next pass.
    fn transport_warning(&mut self, entry: &Entry, stage: &'static str, status: Option<u16>) {
        self.transport_errors += 1;
        self.meter.failure(stage, TRANSPORT);
        tracing::warn!(
            region = self.scope.region.name(),
            profile = entry.identity.request.profile.as_str(),
            target = label(&entry.identity.destination_sha256),
            stage,
            status,
            error_code = TRANSPORT,
            "Asset job request failed; persisted state retained"
        );
    }
    /// Applies `change` and refreshes the timestamp and working-ledger counts.
    fn publish(&self, change: impl FnOnce(&mut DispatchStatus)) {
        let (entries, failed_by_code) = summarize(&self.outbox, self.capacity, &self.refusals);
        self.meter.ledger(&entries, &failed_by_code);
        let given_up = self.given_up();
        self.status.send_modify(|s| {
            change(s);
            s.progress.given_up = given_up;
            s.updated_at = chrono::Utc::now();
            s.entries = entries;
            s.failed_by_code = failed_by_code;
        });
    }
    pub async fn run(mut self, mut stop: watch::Receiver<bool>) {
        let reason = self.cycles(&mut stop).await;
        self.publish(|s| s.stop(reason));
    }
    /// Returns the stop reason reported by the status route.
    async fn cycles(&mut self, stop: &mut watch::Receiver<bool>) -> &'static str {
        loop {
            if *stop.borrow() {
                return SHUTDOWN;
            }
            let began = Instant::now();
            self.publish(|s| {
                s.status = "observing";
                s.cycle_started_at = Some(chrono::Utc::now());
                s.next_cycle_at = None;
            });
            let snapshot =
                tokio::select! {r=self.source.refresh()=>r,_=stop.changed()=>return SHUTDOWN};
            let observation = self.record(snapshot);
            let observed = observation.result;
            self.publish(|s| {
                s.status = "reconciling";
                s.last_observation = Some(observation);
            });
            let result = tokio::select! {r=self.reconcile()=>r,_=stop.changed()=>return SHUTDOWN};
            let outcome = self.outcome(observed, result.is_ok());
            self.meter.run(outcome, began.elapsed());
            if result.is_err() {
                self.meter.failure("reconcile", STORAGE_FAILED);
                tracing::error!(
                    error_code = "asset_outbox_storage",
                    "Asset dispatch stopped after persistence failure"
                );
                return "asset_outbox_storage";
            }
            let interval = self.interval_seconds;
            self.publish(|s| {
                let now = chrono::Utc::now();
                s.status = "idle";
                s.progress.settle(outcome);
                s.cycle_started_at = None;
                s.last_cycle_at = Some(now);
                s.next_cycle_at = Some(now + chrono::TimeDelta::seconds(interval as i64));
            });
            if self.pause(stop).await.is_break() {
                return SHUTDOWN;
            }
        }
    }
    /// What the metrics call a cycle with this observation, whose reconciliation has ended.
    fn outcome(&self, observed: &'static str, reconciled: bool) -> Cycle {
        match observed {
            _ if !reconciled || self.transport_errors > 0 => Cycle::Failed,
            RECORDED => Cycle::Completed,
            MAINTENANCE => Cycle::Maintenance,
            _ => Cycle::Failed,
        }
    }
    /// Writes what the game answered into the ledger.
    fn record(&mut self, snapshot: Result<ResourceSnapshot, AppError>) -> ObservationStatus {
        match &snapshot {
            Ok(_) => self.note_maintenance(false),
            Err(AppError::Maintenance(_)) => self.note_maintenance(true),
            Err(_) => {}
        }
        let (result, resource_version) = match snapshot {
            Ok(snapshot) => match self.observe(&snapshot) {
                Ok(()) => (RECORDED, Some(snapshot.resource_version)),
                Err(error) => {
                    tracing::error!(
                        error_code = "asset_outbox_observe",
                        "Failed to persist asset observation"
                    );
                    let result = match error {
                        outbox::Error::Full => "capacity_exhausted",
                        outbox::Error::Invalid => "rejected",
                        outbox::Error::Storage | outbox::Error::Locked => STORAGE_FAILED,
                    };
                    (result, None)
                }
            },
            Err(AppError::Maintenance(_)) => (MAINTENANCE, None),
            Err(_) => {
                tracing::warn!(
                    error_code = "asset_observation_failed",
                    "Asset version observation unavailable"
                );
                ("unavailable", None)
            }
        };
        if !matches!(result, RECORDED | MAINTENANCE) {
            self.meter.failure("observe", result);
        }
        ObservationStatus {
            at: chrono::Utc::now(),
            result,
            resource_version,
        }
    }
    /// Serves the operators until the next cycle, or breaks when the service stops.
    async fn pause(&mut self, stop: &mut watch::Receiver<bool>) -> ControlFlow<()> {
        let pause = tokio::time::sleep(Duration::from_secs(self.interval_seconds));
        tokio::pin!(pause);
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => return ControlFlow::Break(()),
                _ = &mut pause => return ControlFlow::Continue(()),
                Some(command) = self.commands.recv() => {
                    handle(command, &mut self.outbox);
                    self.publish(|_| {});
                }
            }
        }
    }
}
