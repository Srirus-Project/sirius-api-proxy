//! Local execution through its port: no client and no game server.

use crate::{
    node_routing::QueryService,
    region::Region,
    tests::support::{body, outgoing_peer_request, peer_send},
};
use serde_json::{json, Value};
use sirius_core::{error::AppError, future::BoxFuture, region::Platform};
use sirius_internal::{
    executor::LocalExecutor,
    observation::Observation,
    peer::{Identity, Operation, CONTRACT_VERSION},
};
use std::sync::{Arc, Mutex};

/// A node whose game answers every query with 42 and is under maintenance.
#[derive(Default)]
struct Node {
    /// The bundles that the callers asked for.
    ran: Mutex<Vec<Option<String>>>,
}
impl LocalExecutor for Node {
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
    fn supports(&self, _: &Operation) -> bool {
        true
    }
    fn coalesces(&self, _: &Operation) -> bool {
        false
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
        self.ran.lock().unwrap().push(protocol_sha256);
        Box::pin(async { Ok(json!({"answer": 42})) })
    }
}

/// Only a peer or the router ties a query to one protocol bundle.
#[tokio::test]
async fn queries_run_on_any_local_executor_with_and_without_a_router() {
    let node = Arc::new(Node::default());
    let routing = crate::node_routing::Settings {
        region: Region::Jp,
        policy: crate::node_routing::Config::default(),
        tokens: Vec::new(),
    };
    for routing in [None, Some(routing)] {
        let queries = QueryService::new(node.clone(), routing).unwrap();
        let execution = queries.query(Operation::Version {}).await;
        assert_eq!(execution.result.unwrap()["answer"], 42);
        assert!(execution.observation.maintenance);
    }
    assert_eq!(*node.ran.lock().unwrap(), [None, Some("a".repeat(64))]);
}

#[tokio::test]
async fn the_peer_route_offers_any_local_executor() {
    let node = Arc::new(Node::default());
    let mut request = outgoing_peer_request();
    request.identity = node.identity().unwrap();
    let app = crate::peer::router(node.clone(), "/internal/v1/peer", "peer".into());
    let request = serde_json::to_value(request).unwrap();
    let reply = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        reply["outcome"],
        json!({"status": "success", "data": {"answer": 42}})
    );
    assert_eq!(*node.ran.lock().unwrap(), [Some("a".repeat(64))]);
}
