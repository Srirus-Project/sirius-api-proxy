//! The public reads of one region.
use crate::{config::Settings, execution::Execution, router::Router};
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc};
use sirius_internal::{executor::LocalExecutor, peer::Operation};
use std::sync::Arc;

/// Answers through the router of a region that has one, and otherwise only on this node.
pub struct QueryService {
    local: Arc<dyn LocalExecutor>,
    router: Option<Router>,
}
impl QueryService {
    pub fn new(local: Arc<dyn LocalExecutor>, routing: Option<Settings>) -> Result<Self, AppError> {
        let router = routing.map(Router::new).transpose()?;
        Ok(Self { local, router })
    }
    pub fn status(&self) -> Value {
        self.router
            .as_ref()
            .map_or_else(|| json!({"enabled":false}), Router::status)
    }
    /// Writes the metrics that change without an event, such as the end of a cooldown. To be called
    /// before each scrape.
    pub fn record_metrics(&self) {
        if let Some(router) = &self.router {
            router.record_metrics();
        }
    }
    /// The answer with what the node that gave it last saw of the game.
    ///
    /// Every public read leaves through here, so this is where a ranking loses the place and the
    /// score of the account that asked for it, on this node or on another one.
    pub async fn query(&self, operation: Operation) -> Execution {
        let route = operation.route();
        let mut execution = match &self.router {
            Some(router) => router.call(&self.local, operation).await,
            None => Execution {
                result: self.local.clone().run(&operation, None).await,
                observation: self.local.observation().await,
            },
        };
        if let Ok(answer) = &mut execution.result {
            rpc::strip_account_fields(route, answer);
        }
        execution
    }
    pub async fn call(&self, operation: Operation) -> Result<Value, AppError> {
        self.query(operation).await.result
    }
}
