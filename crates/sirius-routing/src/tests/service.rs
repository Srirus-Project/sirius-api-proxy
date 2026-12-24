//! The reads of a region through any local executor: no client and no game server.

use super::routed;
use crate::{fixtures::FakeExecutor, Config, QueryService};
use serde_json::{json, Value};
use sirius_core::error::AppError;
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

#[tokio::test]
async fn no_public_ranking_shows_the_place_of_the_account_that_read_it() {
    let answer = json!({"myRank": 99, "myScore": 88, "ranking": []});
    let rankings: [fn() -> Operation; 2] = [
        || Operation::MusicRanking { music_id: 1 },
        || Operation::ChallengeRanking {
            challenge_music_id: 1,
        },
    ];
    for coalesced in [false, true] {
        let node = FakeExecutor::new(Ok(answer.clone())).coalescing_rankings(coalesced);
        for queries in both(&Arc::new(node)) {
            for ranking in rankings {
                let public = queries.call(ranking()).await.unwrap();
                assert_eq!(public, json!({"ranking": []}));
            }
            // Only these two RPCs have such fields.
            let other = queries.call(Operation::Version {}).await.unwrap();
            assert_eq!(other, answer);
        }
    }
}

#[tokio::test]
async fn a_router_refuses_an_impossible_query_before_any_node() {
    let node = Arc::new(FakeExecutor::new(Ok(json!({}))));
    let queries = routed(&node, Config::default());
    assert!(matches!(
        queries.call(Operation::Profile { profile_id: 0 }).await,
        Err(AppError::InvalidRequest)
    ));
    // JP has no server list.
    assert!(matches!(
        queries.call(Operation::Servers {}).await,
        Err(AppError::UnsupportedRegionOperation)
    ));
    assert!(node.ran().is_empty());
    assert_eq!(queries.status()["targets"][0]["failures"], 0);
}

#[test]
fn a_region_without_routing_says_so() {
    let node = Arc::new(FakeExecutor::new(Ok(Value::Null)));
    let queries = QueryService::new(node, None).unwrap();
    assert_eq!(queries.status(), json!({"enabled": false}));
}
