//! The choice between this node and its peers. This node is a fake executor, the peers are servers of
//! the testkit.

mod breaker;
mod config;
mod execution;
mod failover;
mod local;
mod metrics;
mod peers;
mod service;

use crate::{
    fixtures::{target, FakeExecutor},
    Config, QueryService, Settings, TargetConfig,
};
use sirius_core::{error::AppError, region::Region};
use std::sync::Arc;

/// The reads of a node with this routing. Every peer takes the same token.
fn routed(local: &Arc<FakeExecutor>, policy: Config) -> Arc<QueryService> {
    let settings = Settings {
        region: Region::Jp,
        tokens: vec!["node-secret".into(); policy.targets.len()],
        policy,
    };
    Arc::new(QueryService::new(local.clone(), Some(settings)).unwrap())
}
/// The same for a node that only asks its peers.
fn peers(policy: Config) -> Arc<QueryService> {
    assert!(policy.local_priority.is_none());
    let local = FakeExecutor::new(Err(AppError::NodeUnavailable));
    routed(&Arc::new(local), policy)
}
fn peer(name: &str, origin: String, priority: i32) -> TargetConfig {
    target(name, origin, priority, "SIRIUS_PEER_TOKEN".into())
}
