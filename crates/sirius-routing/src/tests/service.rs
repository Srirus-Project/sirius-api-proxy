//! The reads of a region through any local executor: no client and no game server.

use super::routed;
use crate::{fixtures::FakeExecutor, Config, QueryService};
use serde_json::json;
use sirius_internal::peer::Operation;
use std::sync::Arc;

/// The reads of the same node without and with a router.
fn both(local: &Arc<FakeExecutor>) -> [Arc<QueryService>; 2] {
    let direct = QueryService::new(local.clone(), None).unwrap();
    [Arc::new(direct), routed(local, Config::default())]
}

/// Only a peer or the router ties a query to one protocol bundle.
#[tokio::test]
async fn queries_run_on_any_local_executor_with_and_without_a_router() {
    let node = Arc::new(FakeExecutor::new(Ok(json!({"answer": 42}))));
    for queries in both(&node) {
        let execution = queries.query(Operation::Version {}).await;
        assert_eq!(execution.result.unwrap()["answer"], 42);
        assert!(execution.observation.maintenance);
    }
    assert_eq!(node.ran(), [None, Some("a".repeat(64))]);
}
