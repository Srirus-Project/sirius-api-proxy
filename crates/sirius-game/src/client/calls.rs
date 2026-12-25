//! What can be asked of the client, and what may answer it: a stored response, the execution of
//! another caller or one of its own, which [`super::execution`] has.
use super::{execution::Execution, GameClient};
use crate::{kind::RpcKind, responses::Refresh, rpc::Answer};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    future::BoxFuture,
    rpc::{PLAYER_DATA, ROUTES, SERVER_LIST, WHOAMI},
};
use std::sync::Arc;
use tokio::time::Instant;
use tracing::Instrument;

/// What a caller asks for.
pub(super) struct Call<'a> {
    pub(super) route: &'a str,
    pub(super) input: Value,
    /// The name of the account that has to make it. Otherwise it is a public read.
    pub(super) account: Option<&'a str>,
    /// The stored response that the call renews.
    pub(super) refreshes: Option<String>,
    /// The bundle that a peer requires.
    pub(super) expected_protocol: Option<&'a str>,
}
impl<'a> Call<'a> {
    pub(super) fn of(route: &'a str, input: Value) -> Self {
        Self {
            route,
            input,
            account: None,
            refreshes: None,
            expected_protocol: None,
        }
    }
    pub(super) fn as_account(name: &'a str, route: &'a str) -> Self {
        Self {
            account: Some(name),
            ..Self::of(route, json!({}))
        }
    }
    pub(super) fn for_peer(self, expected_protocol: Option<&'a str>) -> Self {
        Self {
            expected_protocol,
            ..self
        }
    }
    /// Whether another caller may get the same answer.
    fn is_public(&self) -> bool {
        self.account.is_none() && self.refreshes.is_none()
    }
}
impl GameClient {
    pub async fn call(self: &Arc<Self>, route: &str, input: Value) -> Result<Value, AppError> {
        Ok(self.run_call(Call::of(route, input)).await?.value)
    }
    pub async fn call_account(
        self: &Arc<Self>,
        name: &str,
        route: &str,
    ) -> Result<Value, AppError> {
        if !matches!(route, WHOAMI | PLAYER_DATA) {
            return Err(AppError::InvalidRequest);
        }
        Ok(self.run_call(Call::as_account(name, route)).await?.value)
    }
    pub(super) fn run_call<'a>(
        self: &'a Arc<Self>,
        call: Call<'a>,
    ) -> BoxFuture<'a, Result<Answer, AppError>> {
        Box::pin(async move {
            let route = call.route;
            if !ROUTES.contains(&route) && route != SERVER_LIST {
                return Err(AppError::InvalidRequest);
            }
            // Global never sends Whoami (disabled in production): the account identity is the
            // PlayerLogin result, served without an upstream identity RPC.
            let family = self.settings.region.family();
            let identity_only = family.logs_in_through_sdk() && route == WHOAMI;
            if !identity_only && !self.supported_routes().contains(&route) {
                return Err(AppError::UnsupportedRegionOperation);
            }
            let mut execution = Execution {
                client: self,
                kind: RpcKind::of(route),
                identity_only,
                deadline: Instant::now() + self.timeout,
                missed: None,
                call,
            };
            if !execution.call.is_public() {
                return execution.run().await;
            }
            // Hits are answered first, so they never wait for or hold a shared execution,
            // admission, the protocol barrier or an account lease.
            if let Some(value) = execution.look_up().await {
                return Ok(value.into());
            }
            if !self.flights.shares(route) {
                return execution.run().await;
            }
            execution.join().await
        })
    }
    /// Refreshes a stale entry in the background, at most once per key at a time, pinned to the
    /// account whose scope keyed it. The refresh is an ordinary admitted call.
    pub(super) fn spawn_refresh(self: &Arc<Self>, stale: Refresh, route: &str, input: &Value) {
        let Some(guard) = self.responses.refreshing(&stale.key) else {
            return;
        };
        let client = self.clone();
        let route = route.to_owned();
        let input = input.clone();
        let refresh = async move {
            let _guard = guard;
            let call = Call {
                account: stale.account.as_deref(),
                refreshes: Some(stale.key),
                ..Call::of(&route, input)
            };
            let _ = client.run_call(call).await;
        };
        // The log names the request that found the stale entry.
        tokio::spawn(refresh.in_current_span());
    }
}
