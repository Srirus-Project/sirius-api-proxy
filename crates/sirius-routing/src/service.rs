//! The public reads of one region.
use crate::{config::Settings, execution::Execution, router::Router};
use serde_json::{json, Value};
use sirius_core::error::AppError;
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
    /// The answer with what the node that gave it last saw of the game.
    pub async fn query(&self, operation: Operation) -> Execution {
        match &self.router {
            Some(router) => router.call(&self.local, operation).await,
            None => Execution {
                result: self.local.clone().run(&operation, None).await,
                observation: self.local.observation().await,
            },
        }
    }
    pub async fn call(&self, operation: Operation) -> Result<Value, AppError> {
        self.query(operation).await.result
    }
}
