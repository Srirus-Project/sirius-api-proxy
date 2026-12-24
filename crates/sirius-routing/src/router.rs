//! Ordered, bounded node selection for verified public reads only.
use crate::{
    breaker::{Breaker, Transition},
    config::Settings,
    execution::{target_fault, Execution},
    metrics,
    node::Node,
};
use serde_json::{json, Value};
use sirius_core::{
    digest::sha256, error::AppError, region::Region, rpc, single_flight::SingleFlight,
};
use sirius_internal::{
    executor::LocalExecutor,
    peer::{Identity, Operation, Request},
};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::Instant};

pub(crate) struct Router {
    region: Region,
    /// In the order in which they are asked.
    nodes: Vec<Node>,
    /// For a whole query: admission and every attempt.
    timeout: Duration,
    inflight: Semaphore,
    flights: SingleFlight<Execution>,
}
impl Router {
    pub fn new(settings: Settings) -> Result<Self, AppError> {
        let Settings {
            region,
            policy,
            tokens,
        } = settings;
        policy.validate(region)?;
        if tokens.len() != policy.targets.len() {
            return Err(AppError::Config(
                "node routing needs one token for every target",
            ));
        }
        let cooldown = Duration::from_millis(policy.cooldown_ms);
        let breaker = || Breaker::new(policy.failure_threshold, cooldown);
        let mut nodes = Vec::new();
        if let Some(priority) = policy.local_priority {
            nodes.push(Node {
                name: "local".into(),
                priority,
                remote: None,
                breaker: breaker(),
            });
        }
        for (target, token) in policy.targets.iter().zip(&tokens) {
            let remote = policy
                .peer(target, token, region)
                .map_err(|_| AppError::Config("invalid peer transport credential"))?;
            nodes.push(Node {
                name: target.name.clone(),
                priority: target.priority,
                remote: Some(remote),
                breaker: breaker(),
            });
        }
        // Stable sort keeps local first on ties, followed by configured remote order.
        nodes.sort_by_key(|node| node.priority);
        for node in &nodes {
            metrics::begin(region, &node.name);
        }
        tracing::info!(
            event = "node_router_ready",
            total = nodes.len() as u64,
            "Node routing enabled"
        );
        Ok(Self {
            region,
            nodes,
            timeout: Duration::from_millis(policy.timeout_ms),
            inflight: Semaphore::new(policy.max_inflight),
            flights: SingleFlight::new(),
        })
    }
    pub fn status(&self) -> Value {
        let nodes = self.nodes.iter().map(|node| {
            let health = node.breaker.status();
            json!({"name":node.name,"priority":node.priority,"failures":health.failures,"probing":health.probing,
                "cooldown_remaining_ms":health.cooldown_remaining.as_millis() as u64})
        });
        json!({"enabled":true,"targets":nodes.collect::<Vec<_>>()})
    }
    pub fn record_metrics(&self) {
        for node in &self.nodes {
            metrics::state(self.region, &node.name, node.breaker.status().phase);
        }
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
        let deadline = Instant::now() + self.timeout;
        if !local.coalesces(&operation) {
            return self.ask(local, operation, route, identity, deadline).await;
        }
        // Identical public reads share one routed execution (one admission, one peer POST)
        // before any target is chosen. The request ID is per execution and not part of the key.
        let key = match flight_key(local.as_ref(), &identity, &operation) {
            Ok(v) => v,
            Err(e) => return Execution::error(e),
        };
        self.flights
            .run(key, deadline, Execution::error(AppError::Timeout), || {
                self.ask(local, operation, route, identity, deadline)
            })
            .await
    }
    /// Asks one node after the other until one answers or the rules forbid to go on.
    async fn ask(
        &self,
        local: &Arc<dyn LocalExecutor>,
        operation: Operation,
        route: &'static str,
        identity: Identity,
        deadline: Instant,
    ) -> Execution {
        let request = Request {
            request_id: uuid::Uuid::new_v4().to_string(),
            identity,
            operation,
        };
        let _admission = match tokio::time::timeout_at(deadline, self.inflight.acquire()).await {
            Ok(Ok(v)) => v,
            _ => return Execution::error(AppError::Timeout),
        };
        let mut last = Execution::error(AppError::NodeUnavailable);
        let mut failed_before: Option<&Node> = None;
        for node in &self.nodes {
            if Instant::now() >= deadline {
                return Execution::error(AppError::Timeout);
            }
            let Some(permit) = node.breaker.admit() else {
                continue;
            };
            if let Some(before) = failed_before {
                metrics::failed_over(self.region, &before.name);
            }
            let began = Instant::now();
            let attempt = node.attempt(local, &request, deadline).await;
            let error = attempt.execution.result.as_ref().err();
            metrics::asked(self.region, &node.name, error, began.elapsed());
            let failed = error.is_some_and(target_fault);
            let transition = permit.finish(failed);
            metrics::changed(self.region, &node.name, &transition);
            log_transition(node, transition, error, attempt.status);
            // Authenticated reads fail over only when the attempt provably did not execute.
            let stop = !attempt.not_executed && rpc::authenticated(route);
            if failed {
                tracing::debug!(
                    event = "node_target_failed",
                    node = node.name.as_str(),
                    error_code = error.map(AppError::code),
                    status = attempt.status,
                    failover = !stop,
                    "Node call failed"
                );
            }
            if !failed || stop {
                return attempt.execution;
            }
            last = attempt.execution;
            failed_before = Some(node);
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
fn log_transition(
    node: &Node,
    transition: Transition,
    error: Option<&AppError>,
    status: Option<u16>,
) {
    let cooldown_ms = node.breaker.cooldown().as_millis() as u64;
    let node = node.name.as_str();
    let error_code = error.map(AppError::code);
    match transition {
        Transition::None => {}
        Transition::CooldownStarted => tracing::warn!(
            event = "node_cooldown_started",
            node,
            error_code,
            status,
            cooldown_ms,
            "Node reached the failure threshold; cooling down"
        ),
        Transition::ProbeFailed => tracing::warn!(
            event = "node_probe_failed",
            node,
            error_code,
            status,
            cooldown_ms,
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
/// Identity of a shared routed execution: the caller identity (including the protocol hash),
/// the protocol generation and the operation.
fn flight_key(
    local: &dyn LocalExecutor,
    identity: &Identity,
    operation: &Operation,
) -> Result<[u8; 32], AppError> {
    let scope = json!({"schema":1,"identity":identity,
        "protocol_generation":local.protocol_generation()?,"operation":operation});
    let bytes = serde_json::to_vec(&scope).map_err(|_| AppError::Protocol)?;
    Ok(sha256(&bytes))
}
