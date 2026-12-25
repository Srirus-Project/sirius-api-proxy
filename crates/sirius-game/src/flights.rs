//! Identical public reads at the same time, which share one execution.
use crate::{rpc::Answer, settings::GameSettings};
use serde_json::{json, Value};
use sirius_core::{
    digest::sha256,
    error::AppError,
    rpc::{
        ANNOUNCEMENT, ANNOUNCEMENTS, CHALLENGE_RANKING, EVENT_RANKING, MUSIC_RANKING, SERVER_LIST,
        VERSION,
    },
    single_flight::SingleFlight,
};
use sirius_protocol::ProtocolStatus;
use std::{future::Future, sync::Arc};
use tokio::time::Instant;

pub(crate) struct Flights {
    settings: Arc<GameSettings>,
    running: SingleFlight<Result<Arc<Answer>, AppError>>,
}
impl Flights {
    pub(crate) fn new(settings: Arc<GameSettings>) -> Self {
        Self {
            settings,
            running: SingleFlight::new(),
        }
    }
    /// Public reads that share one execution among identical concurrent callers. Rankings spend
    /// a game account, so they join only with `upstream.coalesce_public_reads`.
    pub(crate) fn shares(&self, route: &str) -> bool {
        match route {
            VERSION | SERVER_LIST | ANNOUNCEMENTS | ANNOUNCEMENT => true,
            EVENT_RANKING | MUSIC_RANKING | CHALLENGE_RANKING => {
                self.settings.upstream.coalesce_public_reads
            }
            _ => false,
        }
    }
    /// Identity of a shared execution: everything that selects the upstream call and its schema,
    /// including the protocol a peer caller asserted.
    pub(crate) fn key(
        &self,
        protocol: &ProtocolStatus,
        route: &str,
        input: &Value,
        expected_protocol: Option<&str>,
    ) -> Result<[u8; 32], AppError> {
        let scope = json!({"schema":1,"region":self.settings.region,"environment":self.settings.environment,
            "endpoint":self.settings.endpoint,"platform":self.settings.platform,"client":self.settings.client_version,
            "protocol":protocol.sha256,"protocol_generation":protocol.generation,"expected_protocol":expected_protocol,
            "route":route,"input":input});
        let bytes = serde_json::to_vec(&scope).map_err(|_| AppError::Protocol)?;
        Ok(sha256(&bytes))
    }
    /// The answer of the execution under `key`, which `call` is if there is none yet.
    pub(crate) async fn run<F: Future<Output = Result<Answer, AppError>>>(
        &self,
        key: [u8; 32],
        deadline: Instant,
        call: impl FnOnce() -> F,
    ) -> Result<Answer, AppError> {
        let call = || async { call().await.map(Arc::new) };
        let late = Err(AppError::Timeout);
        let answer = self.running.run(key, deadline, late, call).await?;
        Ok(Answer::clone(&answer))
    }
}
