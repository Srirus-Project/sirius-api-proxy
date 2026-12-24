//! The peer executor routes.

use super::support::{
    application_error_reply, body, client, config, fixture, global_config, maintenance_reply,
    master_version_reply, outgoing_peer_request, peer_executor_app, peer_http_server, peer_request,
    peer_send, region_around, signal_reply, single_account_config, strict_single_account_config,
    Reply,
};
use crate::peer;
use axum::response::IntoResponse;
use serde_json::json;
use sirius_core::{error::AppError, region::Region, rpc::VERSION};
use sirius_game::GameClient;
use sirius_http::error::ApiError;
use sirius_internal::{
    executor::LocalExecutor,
    peer::{
        client::{Client, Error, Policy, PRE_DISPATCH_STATUSES},
        Failure, Outcome, Request,
    },
};
use sirius_routing::fixtures::FakeExecutor;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tower::ServiceExt;

#[tokio::test]
async fn peer_queries_execute_local_rpc_and_return_typed_game_failure() {
    let mut failure = Reply::version();
    failure
        .trailers
        .insert("grpc-status", "14".parse().unwrap());
    failure
        .trailers
        .insert("grpc-message", "SECRET_MUST_NOT_ESCAPE".parse().unwrap());
    let f = fixture(vec![Reply::version(), failure]).await;
    let c = client(&f, config());
    let app = peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(c.identity().unwrap(), json!({"type":"version"}));
    let response = peer_send(app.clone(), "peer", request.clone()).await;
    assert_eq!(response.status(), 200);
    let reply = body(response).await;
    assert_eq!(reply["request_id"], request["request_id"]);
    assert_eq!(reply["identity"], request["identity"]);
    assert_eq!(reply["outcome"]["data"]["version"], "master-fixture");
    let response = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        response["outcome"],
        json!({"status":"failure","kind":{"type":"game","grpc_status":14}})
    );
    assert!(!response.to_string().contains("SECRET"));
    let seen = f.received.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (route, headers, _) in seen.iter() {
        assert_eq!(route, VERSION);
        assert!(headers.get("authorization").is_none());
    }
}

#[tokio::test]
async fn peer_auth_identity_allowlist_and_limits_reject_before_game_calls() {
    let f = fixture(vec![]).await;
    let c = client(&f, config());
    let region = region_around(&config(), c.clone());
    let app = region.router("api", "internal").merge(peer::router(
        c.clone(),
        "/internal/v1/peer",
        "peer".into(),
    ));
    let request = peer_request(c.identity().unwrap(), json!({"type":"version"}));
    for token in ["", "api", "internal"] {
        assert_eq!(
            peer_send(app.clone(), token, request.clone())
                .await
                .status(),
            401
        );
    }
    let admin = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/internal/v1/protocol/reload")
                .header("authorization", "Bearer peer")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(admin.status(), 401);
    for (key, value) in [
        ("region", json!("hk")),
        ("region", json!("cn")),
        ("environment", json!("review")),
        ("platform", json!("Android")),
        ("client_version", json!("9.0.0")),
        ("protocol_sha256", json!("0".repeat(64))),
        ("contract_version", json!(2)),
    ] {
        let mut invalid = request.clone();
        invalid["identity"][key] = value;
        let response = body(peer_send(app.clone(), "peer", invalid).await).await;
        assert_eq!(response["outcome"]["kind"]["type"], "identity_mismatch");
    }
    for operation in [
        json!({"type":"whoami"}),
        json!({"type":"player_data"}),
        json!({"type":"rpc","path":VERSION}),
        json!({"type":"version","credentials":"SECRET"}),
        json!({"type":"event_ranking","event_id":1,"ranks":[1,1]}),
        json!({"type":"profile","profile_id":0}),
        json!({"type":"event_deck","event_id":1,"player_id":"../bad"}),
        json!({"type":"announcements","tab":3}),
    ] {
        let invalid = peer_request(c.identity().unwrap(), operation);
        assert!(peer_send(app.clone(), "peer", invalid)
            .await
            .status()
            .is_client_error());
    }
    let unsupported = peer_request(c.identity().unwrap(), json!({"type":"servers"}));
    assert_eq!(
        body(peer_send(app.clone(), "peer", unsupported).await).await["outcome"]["kind"]["type"],
        "unsupported_operation"
    );
    let mut oversized = request.clone();
    oversized["operation"]["padding"] = json!("X".repeat(17000));
    assert_eq!(peer_send(app, "peer", oversized).await.status(), 413);
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn peer_global_regions_share_schema_but_never_identity_or_capabilities() {
    let f = fixture(vec![]).await;
    let c = client(&f, global_config(Region::Hk));
    let app = peer::router(c.clone(), "/internal/v1/peer", "hk-peer".into());
    for region in [Region::En, Region::Kr] {
        let mut identity = c.identity().unwrap();
        assert_eq!(region.family(), identity.region.family());
        identity.region = region;
        let request = peer_request(identity, json!({"type":"version"}));
        let reply = body(peer_send(app.clone(), "hk-peer", request).await).await;
        assert_eq!(reply["outcome"]["kind"]["type"], "identity_mismatch");
    }
    let request = peer_request(
        c.identity().unwrap(),
        json!({"type":"profile","profile_id":1}),
    );
    let reply = body(peer_send(app, "hk-peer", request).await).await;
    // Profile is a Global operation now; without an account nothing is dispatched.
    assert_eq!(
        reply["outcome"]["kind"]["type"],
        "unavailable_before_dispatch"
    );
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn peer_executor_answers_200_for_every_dispatched_outcome() {
    let directory = tempfile::tempdir().unwrap();
    let mut game = Reply::version();
    game.trailers.insert("grpc-status", "14".parse().unwrap());
    game.trailers
        .insert("grpc-message", "SECRET_MUST_NOT_ESCAPE".parse().unwrap());
    let mut unavailable = Reply::version();
    unavailable.http_status = 503;
    let mut slow = Reply::version();
    slow.delay = Duration::from_secs(5);
    let cases = vec![
        (
            vec![Reply::version()],
            config(),
            json!({"type":"version"}),
            json!({"status":"success"}),
        ),
        (
            vec![game],
            config(),
            json!({"type":"version"}),
            json!({"type":"game","grpc_status":14}),
        ),
        (
            vec![maintenance_reply("2")],
            config(),
            json!({"type":"announcements","tab":0}),
            json!({"type":"game","grpc_status":2}),
        ),
        (
            vec![unavailable],
            config(),
            json!({"type":"version"}),
            json!({"type":"protocol"}),
        ),
        (
            vec![slow],
            config(),
            json!({"type":"version"}),
            json!({"type":"timeout"}),
        ),
        (
            vec![
                Reply::version(),
                application_error_reply("2", "PLAYER_NOT_FOUND"),
            ],
            strict_single_account_config(),
            json!({"type":"profile","profile_id":1}),
            json!({"type":"not_found"}),
        ),
    ];
    for (replies, cfg, operation, expected) in cases {
        let f = fixture(replies).await;
        let mut c = client(&f, cfg);
        // Only the slow reply may meet a deadline, and the call has time to reach the game first.
        if expected["type"] == "timeout" {
            GameClient::set_test_timeout(&mut c, Duration::from_secs(1));
        }
        let request = peer_request(c.identity().unwrap(), operation);
        let response = peer_send(peer_executor_app(c, directory.path()), "peer", request).await;
        assert_eq!(response.status(), 200, "{expected}");
        let reply = body(response).await;
        if expected["status"] == "success" {
            assert_eq!(reply["outcome"]["status"], "success");
        } else {
            assert_eq!(reply["outcome"]["kind"], expected);
        }
        assert!(!reply.to_string().contains("SECRET"));
        assert!(!reply.to_string().contains("must-not-leak"));
        assert!(!f.received.lock().unwrap().is_empty());
    } // A game endpoint that refuses the connection after dispatch began.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config();
    cfg.game.endpoint = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let c = GameClient::for_test(cfg.game);
    let request = peer_request(c.identity().unwrap(), json!({"type":"version"}));
    let response = peer_send(peer_executor_app(c, directory.path()), "peer", request).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body(response).await["outcome"]["kind"],
        json!({"type":"transport"})
    );
}

#[tokio::test]
async fn peer_transport_reaches_real_local_executor_with_exact_scope() {
    let f = fixture(vec![Reply::version()]).await;
    let game = client(&f, config());
    let request: Request = serde_json::from_value(peer_request(
        game.identity().unwrap(),
        json!({"type":"version"}),
    ))
    .unwrap();
    let app = peer::router(game, "/internal/v1/jp/peer", "fixture-peer-only".into());
    let (url, server) = peer_http_server(app).await;
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        true,
        true,
        Policy::default(),
    )
    .unwrap();
    let response = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(response.request_id, request.request_id);
    assert!(
        matches!(response.outcome, Outcome::Success { data } if data["version"] == "master-fixture")
    );
    let wrong = Client::new(
        &url,
        "wrong-peer",
        Region::Jp,
        true,
        true,
        Policy::default(),
    )
    .unwrap();
    assert!(matches!(
        wrong
            .call(
                &request,
                tokio::time::Instant::now() + Duration::from_secs(2)
            )
            .await,
        Err(Error::Status(401))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 1);
    assert!(f.received.lock().unwrap()[0]
        .1
        .get("authorization")
        .is_none());
    let mut other = outgoing_peer_request();
    other.identity.region = Region::Hk;
    assert!(matches!(
        transport
            .call(&other, tokio::time::Instant::now() + Duration::from_secs(2))
            .await,
        Err(Error::Config)
    ));
    server.abort();
}

#[tokio::test]
async fn peer_executor_mismatch_keeps_the_game_failure_wire_format() {
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
    ])
    .await;
    let c = client(&f, single_account_config());
    let app = peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(
        c.identity().unwrap(),
        json!({"type":"profile","profile_id":1}),
    );
    let reply = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        reply["outcome"],
        json!({"status":"failure","kind":{"type":"game","grpc_status":16}})
    );
    assert!(!reply.to_string().contains("SECRET"));
    assert!(matches!(
        sirius_routing::failure_error(Failure::Game { grpc_status: 16 }, false),
        AppError::Grpc(16)
    ));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["disabled"],
        false
    );
}

#[tokio::test]
async fn the_peer_route_offers_any_local_executor() {
    let node = Arc::new(FakeExecutor::new(Ok(json!({"answer": 42}))));
    let mut request = outgoing_peer_request();
    request.identity = node.identity().unwrap();
    let app = peer::router(node.clone(), "/internal/v1/peer", "peer".into());
    let request = serde_json::to_value(request).unwrap();
    let reply = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        reply["outcome"],
        json!({"status": "success", "data": {"answer": 42}})
    );
    assert_eq!(node.ran(), [Some("a".repeat(64))]);
}

/// An error that has a pre-dispatch status on every other route is no exception: a caller would
/// repeat the read on another node, although this one has already sent it.
#[tokio::test]
async fn an_execution_that_has_started_is_answered_with_200_whatever_its_error() {
    let node = Arc::new(FakeExecutor::new(Ok(json!({}))));
    let app = peer::router(node.clone(), "/internal/v1/peer", "peer".into());
    let mut request = outgoing_peer_request();
    request.identity = node.identity().unwrap();
    let request = serde_json::to_value(request).unwrap();
    let errors = [
        AppError::NodeUnavailable,
        AppError::PeerAccountUnavailable,
        AppError::PeerIdentityMismatch,
        AppError::UnsupportedRegionOperation,
        AppError::ProtocolDefinition,
        AppError::Config("synthetic"),
        AppError::InvalidRequest,
        AppError::Unauthorized,
        AppError::Forbidden,
        AppError::AuthUnavailable,
        AppError::NotFound,
        AppError::AccountUnavailable,
        AppError::UpstreamUnavailable,
        AppError::Timeout,
        AppError::Transport,
        AppError::Proxy,
        AppError::Protocol,
        AppError::Grpc(16),
        AppError::Maintenance(14),
        AppError::SnapshotUnavailable,
        AppError::MasterUnavailable,
    ];
    let mut elsewhere = BTreeSet::new();
    for (executed, error) in errors.into_iter().enumerate() {
        elsewhere.insert(ApiError(error.clone()).into_response().status().as_u16());
        node.set_answer(Err(error.clone()));
        let response = peer_send(app.clone(), "peer", request.clone()).await;
        assert_eq!(response.status(), 200, "{error}");
        let reply = body(response).await;
        assert_eq!(
            reply["outcome"],
            json!({"status": "failure", "kind": Failure::from(error.clone())}),
            "{error}"
        );
        let maintenance = matches!(error, AppError::Maintenance(_));
        assert_eq!(reply["observation"]["maintenance"], maintenance, "{error}");
        assert_eq!(node.ran().len(), executed + 1);
    }
    // Several of them do have such a status where the error itself is the answer.
    let refusals = elsewhere
        .iter()
        .filter(|s| PRE_DISPATCH_STATUSES.contains(s));
    assert_eq!(refusals.collect::<Vec<_>>(), [&400, &401, &404, &422]);
}
