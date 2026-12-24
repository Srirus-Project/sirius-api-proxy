//! The public reads of one region.
use super::{Config, Execution, Router};
use crate::{error::AppError, region::Region};
use serde_json::{json, Value};
use sirius_internal::{executor::LocalExecutor, peer::Operation};
use std::sync::Arc;

/// Answers through the router of a region that has one, and otherwise only on this node.
pub(crate) struct QueryService {
    local: Arc<dyn LocalExecutor>,
    router: Option<Router>,
}
impl QueryService {
    pub fn new(
        local: Arc<dyn LocalExecutor>,
        routing: Option<Config>,
        region: Region,
    ) -> Result<Self, AppError> {
        let router = routing
            .map(|routing| Router::new(routing, region))
            .transpose()?;
        Ok(Self { local, router })
    }
    pub fn status(&self) -> Value {
        self.router
            .as_ref()
            .map_or_else(|| json!({"enabled":false}), Router::status)
    }
    /// The answer with what the node that gave it last saw of the game.
    pub async fn query(&self, operation: Operation) -> Execution {
        if let Some(router) = &self.router {
            return router.call(&self.local, operation).await;
        }
        Execution {
            result: self.local.clone().run(&operation, None).await,
            observation: self.local.observation().await,
        }
    }
    pub async fn call(&self, operation: Operation) -> Result<Value, AppError> {
        self.query(operation).await.result
    }
}
