//! Ordered, bounded node selection for verified public reads only.
use crate::{error::AppError, peer_transport};
use serde::Deserialize;
use serde_json::{json, Value};
use sirius_core::{region::Region, rpc, secret::secret, single_flight::SingleFlight};
use sirius_internal::{
    executor::LocalExecutor,
    observation::Observation,
    peer::{self, Failure, Operation, Outcome},
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

mod service;
pub(crate) use service::QueryService;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub local_priority: Option<i32>,
    pub targets: Vec<TargetConfig>,
    pub timeout_ms: u64,
    pub max_inflight: usize,
    pub failure_threshold: u32,
    pub cooldown_ms: u64,
    pub transport: peer_transport::Policy,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            local_priority: Some(0),
            targets: Vec::new(),
            timeout_ms: 20_000,
            max_inflight: 64,
            failure_threshold: 3,
            cooldown_ms: 30_000,
            transport: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetConfig {
    pub name: String,
    pub origin: String,
    pub token_env: String,
    #[serde(default = "priority")]
    pub priority: i32,
    #[serde(default)]
    pub regional_paths: bool,
    #[serde(default)]
    pub allow_http: bool,
}
fn priority() -> i32 {
    10
}
impl Config {
    pub fn validate(&self, region: Region) -> Result<(), AppError> {
        if self.targets.len() > 16
            || (self.targets.is_empty() && self.local_priority.is_none())
            || !(100..=300_000).contains(&self.timeout_ms)
            || !(1..=4096).contains(&self.max_inflight)
            || !(1..=100).contains(&self.failure_threshold)
            || !(100..=300_000).contains(&self.cooldown_ms)
        {
            return Err(AppError::Config("invalid node routing bounds"));
        }
        self.transport
            .validate()
            .map_err(|_| AppError::Config("invalid peer transport policy"))?;
        let mut names = std::collections::BTreeSet::new();
        let mut destinations = std::collections::BTreeSet::new();
        for target in &self.targets {
            if target.name.is_empty()
                || target.name.len() > 64
                || target.name == "local"
                || !target
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || !names.insert(&target.name)
                || target.token_env.is_empty()
                || target.token_env.len() > 256
                || !target
                    .token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(AppError::Config(
                    "invalid or duplicate node name or credential reference",
                ));
            }
            peer_transport::Client::new(
                &target.origin,
                "validation",
                region,
                target.regional_paths,
                target.allow_http,
                self.transport.clone(),
            )
            .map_err(|_| AppError::Config("invalid peer destination"))?;
            let url = url::Url::parse(&target.origin)
                .map_err(|_| AppError::Config("invalid peer destination"))?;
            if !destinations.insert((url.origin().ascii_serialization(), target.regional_paths)) {
                return Err(AppError::Config("duplicate peer destination"));
            }
        }
        Ok(())
    }
    /// Reads the token of every target, in their order.
    pub(crate) fn tokens(&self) -> Result<Vec<String>, AppError> {
        self.targets.iter().map(|t| secret(&t.token_env)).collect()
    }
}
/// What a [`Router`] is built from.
pub struct Settings {
    pub region: Region,
    pub policy: Config,
    /// One for every target of `policy`.
    pub tokens: Vec<String>,
}
#[derive(Clone)]
pub struct Execution {
    pub result: Result<Value, AppError>,
    pub observation: Observation,
}
impl Execution {
    fn error(error: AppError) -> Self {
        Self {
            result: Err(error),
            observation: Observation::default(),
        }
    }
}
#[derive(Default)]
struct Health {
    failures: u32,
    open_until: Option<Instant>,
    probing: bool,
}
struct Target {
    name: String,
    priority: i32,
    remote: Option<peer_transport::Client>,
    health: Mutex<Health>,
}
struct Permit<'a> {
    target: &'a Target,
    probe: bool,
}
/// A health change worth an operator log line; logged after the health lock is released.
#[derive(Debug, PartialEq, Eq)]
enum Transition {
    None,
    CooldownStarted,
    ProbeFailed,
    Recovered,
}
impl Target {
    fn admit(&self) -> Option<Permit<'_>> {
        let mut health = self.health.lock().ok()?;
        if let Some(until) = health.open_until {
            if until > Instant::now() || health.probing {
                return None;
            }
            health.probing = true;
        }
        Some(Permit {
            target: self,
            probe: health.open_until.is_some(),
        })
    }
}
impl Permit<'_> {
    fn finish(&self, failed: bool, config: &Config) -> Transition {
        let Ok(mut health) = self.target.health.lock() else {
            return Transition::None;
        };
        if failed {
            health.failures = health.failures.saturating_add(1);
            if health.failures >= config.failure_threshold {
                let cooling = health.open_until.is_some();
                health.open_until =
                    Some(Instant::now() + Duration::from_millis(config.cooldown_ms));
                return match (self.probe, cooling) {
                    (true, _) => Transition::ProbeFailed,
                    (false, false) => Transition::CooldownStarted,
                    (false, true) => Transition::None,
                };
            }
            Transition::None
        } else {
            health.failures = 0;
            if health.open_until.take().is_some() {
                Transition::Recovered
            } else {
                Transition::None
            }
        }
    }
}
/// Drives one target's health through `outcomes` (true = target fault), expiring any cooldown
/// before each call so it is admitted as a probe, and returns the transitions.
#[cfg(test)]
pub(crate) fn test_transitions(config: &Config, outcomes: &[bool]) -> Vec<String> {
    let target = Target {
        name: "t".into(),
        priority: 0,
        remote: None,
        health: Default::default(),
    };
    outcomes
        .iter()
        .map(|failed| {
            if let Some(until) = target.health.lock().unwrap().open_until.as_mut() {
                *until = Instant::now();
            }
            let permit = target.admit().expect("admitted");
            format!("{:?}", permit.finish(*failed, config))
        })
        .collect()
}
/// `status` is the peer's HTTP status when it answered one (a bare number, never a body).
fn log_transition(
    node: &str,
    transition: Transition,
    error: Option<&AppError>,
    status: Option<u16>,
    config: &Config,
) {
    let error_code = error.map(AppError::code);
    match transition {
        Transition::None => {}
        Transition::CooldownStarted => tracing::warn!(
            event = "node_cooldown_started",
            node,
            error_code,
            status,
            cooldown_ms = config.cooldown_ms,
            "Node reached the failure threshold; cooling down"
        ),
        Transition::ProbeFailed => tracing::warn!(
            event = "node_probe_failed",
            node,
            error_code,
            status,
            cooldown_ms = config.cooldown_ms,
            "Node probe failed; cooldown extended"
        ),
        Transition::Recovered => {
            tracing::info!(
                event = "node_recovered",
                node,
                "Node recovered after cooldown"
            )
        }
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if self.probe {
            if let Ok(mut h) = self.target.health.lock() {
                h.probing = false;
            }
        }
    }
}
pub struct Router {
    config: Config,
    targets: Vec<Target>,
    inflight: tokio::sync::Semaphore,
    flights: SingleFlight<Execution>,
}
impl Router {
    pub fn new(settings: Settings) -> Result<Self, AppError> {
        let Settings {
            region,
            policy: config,
            tokens,
        } = settings;
        config.validate(region)?;
        if tokens.len() != config.targets.len() {
            return Err(AppError::Config(
                "node routing needs one token for every target",
            ));
        }
        let mut targets = Vec::new();
        if let Some(priority) = config.local_priority {
            targets.push(Target {
                name: "local".into(),
                priority,
                remote: None,
                health: Default::default(),
            });
        }
        for (target, token) in config.targets.iter().zip(&tokens) {
            let remote = peer_transport::Client::new(
                &target.origin,
                token,
                region,
                target.regional_paths,
                target.allow_http,
                config.transport.clone(),
            )
            .map_err(|_| AppError::Config("invalid peer transport credential"))?;
            targets.push(Target {
                name: target.name.clone(),
                priority: target.priority,
                remote: Some(remote),
                health: Default::default(),
            });
        }
        // Stable sort keeps local first on ties, followed by configured remote order.
        targets.sort_by_key(|target| target.priority);
        tracing::info!(
            event = "node_router_ready",
            total = targets.len() as u64,
            "Node routing enabled"
        );
        let inflight = tokio::sync::Semaphore::new(config.max_inflight);
        Ok(Self {
            config,
            targets,
            inflight,
            flights: SingleFlight::new(),
        })
    }
    pub fn status(&self) -> Value {
        json!({"enabled":true,"targets":self.targets.iter().map(|target| {
            let health=target.health.lock().unwrap_or_else(|e|e.into_inner());
            json!({"name":target.name,"priority":target.priority,"failures":health.failures,"probing":health.probing,
                "cooldown_remaining_ms":health.open_until.map_or(0,|until|until.saturating_duration_since(Instant::now()).as_millis() as u64)})
        }).collect::<Vec<_>>()})
    }
    pub async fn call(&self, local: &Arc<dyn LocalExecutor>, operation: Operation) -> Execution {
        let route = match operation.rpc() {
            Ok((route, _)) => route,
            Err(e) => return Execution::error(e),
        };
        if !local.supports(&operation) {
            return Execution::error(AppError::UnsupportedRegionOperation);
        }
        let identity = match local.identity() {
            Ok(v) => v,
            Err(e) => return Execution::error(e),
        };
        let deadline = Instant::now() + Duration::from_millis(self.config.timeout_ms);
        if !local.coalesces(&operation) {
            return self
                .call_inner(local, operation, route, identity, deadline)
                .await;
        }
        // Identical public reads share one routed execution (one admission, one peer POST)
        // before any target is chosen. The request ID is per execution and not part of the key.
        let key = match flight_key(local.as_ref(), &identity, &operation) {
            Ok(v) => v,
            Err(e) => return Execution::error(e),
        };
        self.flights
            .run(
                key,
                deadline,
                Execution::error(AppError::Timeout),
                || async {
                    let mut execution = self
                        .call_inner(local, operation, route, identity, deadline)
                        .await;
                    if let Ok(value) = &mut execution.result {
                        rpc::strip_account_fields(route, value);
                    }
                    execution
                },
            )
            .await
    }
    async fn call_inner(
        &self,
        local: &Arc<dyn LocalExecutor>,
        operation: Operation,
        route: &'static str,
        identity: peer::Identity,
        deadline: Instant,
    ) -> Execution {
        let request = peer::Request {
            request_id: uuid::Uuid::new_v4().to_string(),
            identity,
            operation,
        };
        let _admission = match tokio::time::timeout_at(deadline, self.inflight.acquire()).await {
            Ok(Ok(v)) => v,
            _ => return Execution::error(AppError::Timeout),
        };
        let mut last = Execution::error(AppError::NodeUnavailable);
        for target in &self.targets {
            if Instant::now() >= deadline {
                return Execution::error(AppError::Timeout);
            }
            let Some(permit) = target.admit() else {
                continue;
            };
            let mut status = None;
            let (execution, definitely_not_executed) = if let Some(remote) = &target.remote {
                match remote.call(&request, deadline).await {
                    Ok(reply) => {
                        let safe = matches!(
                            &reply.outcome,
                            Outcome::Failure {
                                kind: Failure::IdentityMismatch {}
                                    | Failure::UnsupportedOperation {}
                                    | Failure::UnavailableBeforeDispatch {}
                            }
                        );
                        let maintenance = reply.observation.maintenance;
                        let result = match reply.outcome {
                            Outcome::Success { data } => Ok(data),
                            Outcome::Failure { kind } => Err(failure_error(kind, maintenance)),
                        };
                        (
                            Execution {
                                result,
                                observation: reply.observation,
                            },
                            safe,
                        )
                    }
                    Err(error) => {
                        let safe = error.definitely_not_sent() || error.rejected_before_dispatch();
                        if let peer_transport::Error::Status(code) = &error {
                            status = Some(*code);
                        }
                        let error = match error {
                            peer_transport::Error::Timeout | peer_transport::Error::NotSent => {
                                AppError::Timeout
                            }
                            peer_transport::Error::Protocol => AppError::Protocol,
                            _ => AppError::Transport,
                        };
                        (Execution::error(error), safe)
                    }
                }
            } else {
                let protocol = request.identity.protocol_sha256.clone();
                let result = tokio::time::timeout_at(
                    deadline,
                    local.clone().run(&request.operation, Some(protocol)),
                )
                .await
                .unwrap_or(Err(AppError::Timeout));
                let safe = matches!(
                    &result,
                    Err(AppError::PeerIdentityMismatch
                        | AppError::PeerAccountUnavailable
                        | AppError::UnsupportedRegionOperation)
                );
                (
                    Execution {
                        result,
                        observation: local.observation().await,
                    },
                    safe,
                )
            };
            let target_fault = execution.result.as_ref().is_err_and(target_fault);
            let transition = permit.finish(target_fault, &self.config);
            log_transition(
                &target.name,
                transition,
                execution.result.as_ref().err(),
                status,
                &self.config,
            );
            // Authenticated reads fail over only when the attempt provably did not execute: a
            // connection-level not-sent error, a typed pre-dispatch outcome, or a peer HTTP
            // status the executor answers only before dispatch (`PRE_DISPATCH_STATUSES`).
            let stop = !definitely_not_executed && rpc::authenticated(route);
            if target_fault {
                tracing::debug!(
                    event = "node_target_failed",
                    node = target.name.as_str(),
                    error_code = execution.result.as_ref().err().map(AppError::code),
                    status,
                    failover = !stop,
                    "Node call failed"
                );
            }
            if !target_fault || stop {
                return execution;
            }
            last = execution;
        }
        if let Err(error) = &last.result {
            tracing::warn!(
                event = "node_unavailable",
                error_code = error.code(),
                "No node completed the call"
            );
        }
        last
    }
}
/// Whether an error counts against the node that answered with it: the node is degraded and an
/// unauthenticated read may go to the next one. Every other error is the answer to the request.
pub(crate) fn target_fault(error: &AppError) -> bool {
    match error {
        AppError::Transport
        | AppError::Proxy
        | AppError::Timeout
        | AppError::Protocol
        | AppError::PeerIdentityMismatch
        | AppError::PeerAccountUnavailable
        | AppError::AccountUnavailable
        | AppError::UnsupportedRegionOperation => true,
        AppError::NodeUnavailable
        | AppError::ProtocolDefinition
        | AppError::Config(_)
        | AppError::InvalidRequest
        | AppError::Unauthorized
        | AppError::Forbidden
        | AppError::AuthUnavailable
        | AppError::NotFound
        | AppError::UpstreamUnavailable
        | AppError::Grpc(_)
        | AppError::Maintenance(_)
        | AppError::SnapshotUnavailable
        | AppError::MasterUnavailable => false,
    }
}
/// Identity of a shared routed execution: the caller identity (including the protocol hash),
/// the protocol generation and the operation.
fn flight_key(
    local: &dyn LocalExecutor,
    identity: &peer::Identity,
    operation: &Operation,
) -> Result<[u8; 32], AppError> {
    use sha2::{Digest, Sha256};
    let scope = json!({"schema":1,"identity":identity,
        "protocol_generation":local.protocol_generation()?,"operation":operation});
    let bytes = serde_json::to_vec(&scope).map_err(|_| AppError::Protocol)?;
    Ok(Sha256::digest(bytes).into())
}
pub(crate) fn failure_error(failure: Failure, maintenance: bool) -> AppError {
    match failure {
        Failure::IdentityMismatch {} => AppError::PeerIdentityMismatch,
        Failure::UnsupportedOperation {} => AppError::UnsupportedRegionOperation,
        Failure::UnavailableBeforeDispatch {} => AppError::PeerAccountUnavailable,
        Failure::AccountUnavailable {} => AppError::AccountUnavailable,
        Failure::Timeout {} => AppError::Timeout,
        Failure::Transport {} => AppError::Transport,
        Failure::Protocol {} => AppError::Protocol,
        Failure::Game { grpc_status } if maintenance => AppError::Maintenance(grpc_status),
        Failure::Game { grpc_status } => AppError::Grpc(grpc_status),
        Failure::NotFound {} => AppError::NotFound,
    }
}
