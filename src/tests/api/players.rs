//! Player, private account and ranking routes.

use crate::{
    api,
    client::VERSION,
    error::AppError,
    tests::support::{
        account_config, api_region, application_error_reply, body, client, config,
        empty_profile_reply, fixture, framed, message, peer_request, peer_send, pool,
        strict_single_account_config, whoami_reply, Reply,
    },
};
use http_body_util::BodyExt;
use hyper::Request;
use prost_reflect::DynamicMessage;
use serde_json::{json, Value};
use sirius_internal::executor::LocalExecutor;
use tower::ServiceExt;

#[tokio::test]
async fn profile_uses_public_id_and_only_profile_receives_account_headers() {
    let id = format!("SIRIUS_TEST_ID_{}", uuid::Uuid::new_v4().simple());
    let key = format!("{id}_KEY");
    std::env::set_var(&id, "fixture-player");
    std::env::set_var(&key, "fixture-account-secret");
    let mut cfg = config();
    cfg.player_id_env = Some(id);
    cfg.player_credential_env = Some(key);
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.friend.FindByProfileIDResponse",
        json!({"playerProfile":{"id":"player-x","profileId":"9007199254740993","name":"Example"}}),
    ));
    let f = fixture(vec![Reply::version(), reply]).await;
    let app = api::router(api_region(&f, cfg), "api".into(), "internal".into());
    let response = app
        .oneshot(
            Request::get("/api/v1/players/by-profile-id/9007199254740993")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let v = body(response).await;
    assert_eq!(v["playerProfile"]["profileId"], "9007199254740993");
    let seen = f.received.lock().unwrap();
    assert!(!seen[0].1.contains_key("x-player-credential"));
    assert_eq!(seen[1].1["x-player-id"], "fixture-player");
    assert_eq!(seen[1].1["x-player-credential"], "fixture-account-secret");
    assert_eq!(seen[1].1["x-master-version"], "master-fixture");
    let request = DynamicMessage::decode(
        pool()
            .get_message_by_name("app.friend.FindByProfileIDRequest")
            .unwrap(),
        &seen[1].2[5..],
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(request).unwrap()["playerProfileId"],
        "9007199254740993"
    );
}

#[tokio::test]
async fn ranking_http_routes_encode_ids_and_strip_service_account_results() {
    for (path, response_name, response_json, request_name, request_json) in [
        (
            "/api/v1/events/9007199254740993/rankings?ranks=1,10,100",
            "app.event.GetRankingListResponse",
            json!({"ranking":[{"rank":10,"point":500}]}),
            "app.event.GetRankingListRequest",
            json!({"eventId":"9007199254740993","ranks":[1,10,100]}),
        ),
        (
            "/api/v1/events/1/players/player-42/deck",
            "app.event.GetDeckResponse",
            json!({}),
            "app.event.GetDeckRequest",
            json!({"eventId":"1","playerId":"player-42"}),
        ),
        (
            "/api/v1/songs/42/rankings",
            "app.livemusic.GetRankingResponse",
            json!({"myRank":123,"players":[{"score":456}]}),
            "app.livemusic.GetRankingRequest",
            json!({"musicId":"42"}),
        ),
        (
            "/api/v1/challenge-songs/43/rankings",
            "app.event.GetChallengeMusicRankingResponse",
            json!({"myRank":123,"myScore":456,"players":[{"score":789}]}),
            "app.event.GetChallengeMusicRankingRequest",
            json!({"challengeMusicId":"43"}),
        ),
    ] {
        let mut reply = Reply::version();
        reply.bytes = framed(message(response_name, response_json));
        let f = fixture(vec![Reply::version(), reply]).await;
        let app = api::router(
            api_region(&f, account_config()),
            "api".into(),
            "internal".into(),
        );
        let r = app
            .oneshot(
                Request::get(path)
                    .header("authorization", "Bearer api")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}");
        let v = body(r).await;
        assert!(v.get("myRank").is_none());
        assert!(v.get("myScore").is_none());
        let seen = f.received.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].1["x-player-credential"], "ranking-secret");
        let decoded = DynamicMessage::decode(
            pool().get_message_by_name(request_name).unwrap(),
            &seen[1].2[5..],
        )
        .unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), request_json);
    }
}

#[tokio::test]
async fn invalid_ranking_requests_never_reach_game() {
    let f = fixture(vec![]).await;
    let app = api::router(
        api_region(&f, account_config()),
        "api".into(),
        "internal".into(),
    );
    for query in [
        "ranks=",
        "ranks=0",
        "ranks=-1",
        "ranks=1,1",
        "ranks=2147483648",
        "ranks=a",
        "ranks=1&foo=2",
    ] {
        let r = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/events/1/rankings?{query}"))
                    .header("authorization", "Bearer api")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{query}");
    }
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn private_account_data_checks_identity_and_stays_internal() {
    use crate::client::{PLAYER_DATA, WHOAMI};
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.player.GetPlayerDataResponse",
        json!({
            "accountid":"9007199254740993", "worldRoomId":"9223372036854775807",
            "playerData":{"mainDeck":2}, "iapAppleAccountBinding":"private-binding"
        }),
    ));
    let f = fixture(vec![
        Reply::version(),
        whoami_reply("ranking-account"),
        reply,
    ])
    .await;
    let app = api::router(
        api_region(&f, account_config()),
        "api".into(),
        "internal".into(),
    );
    for (path, token, expected) in [
        ("/internal/v1/account", "api", 401),
        ("/internal/v1/account/player-data", "api", 401),
        ("/internal/other/account", "internal", 404),
        ("/api/v1/account/player-data", "api", 404),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
    }
    assert!(f.received.lock().unwrap().is_empty());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/internal/v1/account/player-data")
                .header("authorization", "Bearer internal")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let value = body(response).await;
    assert_eq!(value["accountid"], "9007199254740993");
    assert_eq!(value["worldRoomId"], "9223372036854775807");
    assert_eq!(value["playerData"]["mainDeck"], 2);
    let seen = f.received.lock().unwrap();
    assert_eq!(
        seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        [VERSION, WHOAMI, PLAYER_DATA]
    );
    assert!(!seen[0].1.contains_key("x-player-credential"));
    for request in &seen[1..] {
        assert_eq!(request.1["x-player-id"], "ranking-account");
        assert_eq!(request.1["x-master-version"], "master-fixture");
        assert_eq!(request.2, framed(vec![]));
    }
}

#[tokio::test]
async fn jp_looked_up_player_not_found_answers_404_and_keeps_the_account() {
    // Static evidence (iOS 1.0.3): FindByProfileID expects PLAYER_NOT_FOUND about the target,
    // and the client reads application codes only on gRPC 2 or 7.
    let f = fixture(vec![
        Reply::version(),
        application_error_reply("2", "PLAYER_NOT_FOUND"),
        application_error_reply("7", "PLAYER_NOT_FOUND"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, strict_single_account_config());
    c.call(VERSION, json!({})).await.unwrap();
    for _ in 0..2 {
        assert!(matches!(
            c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
                .await,
            Err(AppError::NotFound)
        ));
        let status = c.account_status().unwrap();
        assert_eq!(status["accounts"][0]["disabled"], false);
        assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    }
    // gRPC 7 with the code did not disable the account.
    c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();

    // Over HTTP: the plain 404 body, without the gRPC status or the upstream message.
    let f = fixture(vec![
        Reply::version(),
        application_error_reply("2", "PLAYER_NOT_FOUND"),
    ])
    .await;
    let app = api::router(
        api_region(&f, strict_single_account_config()),
        "api".into(),
        "internal".into(),
    );
    let r = app
        .oneshot(
            Request::get("/api/v1/players/by-profile-id/1")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert!(!format!("{:?}", r.headers()).contains("must-not-leak"));
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&bytes).contains("must-not-leak"));
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"error":"not found","code":"not_found"})
    );

    // A JP peer executor answers the typed, terminal not_found kind.
    let f = fixture(vec![
        Reply::version(),
        application_error_reply("2", "PLAYER_NOT_FOUND"),
    ])
    .await;
    let c = client(&f, strict_single_account_config());
    let app = crate::peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(
        c.identity().unwrap(),
        json!({"type":"profile","profile_id":1}),
    );
    let response = peer_send(app, "peer", request).await;
    assert_eq!(response.status(), 200);
    let reply = body(response).await;
    assert_eq!(
        reply["outcome"],
        json!({"status":"failure","kind":{"type":"not_found"}})
    );
    assert!(!reply.to_string().contains("must-not-leak"));
}
