//! A local node without a game, and settings, for tests.

use crate::TargetConfig;
use serde_json::Value;
use sirius_core::{
    error::AppError,
    future::BoxFuture,
    region::{Platform, Region},
    rpc,
};
use sirius_internal::{
    executor::LocalExecutor,
    observation::Observation,
    peer::{Identity, Operation, CONTRACT_VERSION},
};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

/// The local node of a JP region. It gives every query the same answer, reports maintenance as its
/// observation, and supports and shares the operations that a real node does.
pub struct FakeExecutor {
    coalesces_rankings: bool,
    script: Mutex<Script>,
}
struct Script {
    answer: Result<Value, AppError>,
    delay: Duration,
    ran: Vec<Option<String>>,
}
impl FakeExecutor {
    pub fn new(answer: Result<Value, AppError>) -> Self {
        Self {
            coalesces_rankings: false,
            script: Mutex::new(Script {
                answer,
                delay: Duration::ZERO,
                ran: Vec::new(),
            }),
        }
    }
    /// With `upstream.coalesce_public_reads` identical rankings share one execution as well.
    pub fn coalescing_rankings(mut self, on: bool) -> Self {
        self.coalesces_rankings = on;
        self
    }
    /// The answer to every query from now on.
    pub fn set_answer(&self, answer: Result<Value, AppError>) {
        self.script().answer = answer;
    }
    /// How long every query takes from now on.
    pub fn set_delay(&self, delay: Duration) {
        self.script().delay = delay;
    }
    /// The protocol bundles that the callers asked for, one for every query so far.
    pub fn ran(&self) -> Vec<Option<String>> {
        self.script().ran.clone()
    }
    fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl LocalExecutor for FakeExecutor {
    fn identity(&self) -> Result<Identity, AppError> {
        Ok(Identity {
            contract_version: CONTRACT_VERSION,
            region: Region::Jp,
            environment: "release".into(),
            platform: Platform::Ios,
            client_version: "1.0.3".into(),
            protocol_sha256: "a".repeat(64),
        })
    }
    fn protocol_generation(&self) -> Result<u64, AppError> {
        Ok(1)
    }
    fn supports(&self, operation: &Operation) -> bool {
        rpc::for_family(Region::Jp.family()).contains(&operation.route())
    }
    fn coalesces(&self, operation: &Operation) -> bool {
        match operation {
            Operation::EventRanking { .. }
            | Operation::MusicRanking { .. }
            | Operation::ChallengeRanking { .. } => self.coalesces_rankings,
            _ => !rpc::authenticated(operation.route()),
        }
    }
    fn observation(&self) -> BoxFuture<'_, Observation> {
        Box::pin(async {
            Observation {
                maintenance: true,
                ..Default::default()
            }
        })
    }
    fn run(
        self: Arc<Self>,
        _: &Operation,
        protocol_sha256: Option<String>,
    ) -> BoxFuture<'static, Result<Value, AppError>> {
        let (answer, delay) = {
            let mut script = self.script();
            script.ran.push(protocol_sha256);
            (script.answer.clone(), script.delay)
        };
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            answer
        })
    }
}

/// A peer in its default place that is reached without TLS.
pub fn target(name: &str, origin: String, priority: i32, token_env: String) -> TargetConfig {
    TargetConfig {
        name: name.into(),
        origin,
        token_env,
        priority,
        regional_paths: false,
        allow_http: true,
    }
}
