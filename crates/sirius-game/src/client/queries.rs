//! The public reads, for this node and for its peers, and which of them the region has.
use super::{calls::Call, GameClient};
use serde_json::Value;
use sirius_core::{error::AppError, future::BoxFuture, rpc::for_family};
use sirius_internal::{
    executor::LocalExecutor,
    observation::Observation,
    peer::{Identity, Operation, CONTRACT_VERSION},
};
use std::sync::Arc;

impl GameClient {
    pub(super) fn supported_routes(&self) -> &'static [&'static str] {
        for_family(self.settings.region.family())
    }
}
/// Executes the operations of the peer contract, for this node and for its peers.
impl LocalExecutor for GameClient {
    fn identity(&self) -> Result<Identity, AppError> {
        Ok(Identity {
            contract_version: CONTRACT_VERSION,
            region: self.settings.region,
            environment: self.settings.environment.clone(),
            platform: self.settings.platform,
            client_version: self.settings.client_version.clone(),
            protocol_sha256: self.protocol_status()?.sha256,
        })
    }
    fn protocol_generation(&self) -> Result<u64, AppError> {
        Ok(self.protocol_status()?.generation)
    }
    fn supports(&self, operation: &Operation) -> bool {
        self.supported_routes().contains(&operation.route())
    }
    fn coalesces(&self, operation: &Operation) -> bool {
        self.flights.shares(operation.route())
    }
    fn observation(&self) -> BoxFuture<'_, Observation> {
        Box::pin(self.observation())
    }
    fn run(
        self: Arc<Self>,
        operation: &Operation,
        protocol_sha256: Option<String>,
    ) -> BoxFuture<'static, Result<Value, AppError>> {
        let rpc = operation.rpc();
        Box::pin(async move {
            let (route, input) = rpc?;
            let call = Call::of(route, input).for_peer(protocol_sha256.as_deref());
            Ok(self.run_call(call).await?.value)
        })
    }
}
