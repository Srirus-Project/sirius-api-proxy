use crate::{
    api,
    client::{GameClient, ANNOUNCEMENT, VERSION},
    config::Config,
    error::AppError,
    resources,
};
use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    header::HeaderMap,
    Request, Response,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

fn config() -> Config {
    let key = format!("SIRIUS_TEST_CDN_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&key, "fixture-cdn-secret");
    Config {
        master_database: None,
        master_git: None,
        master_notify: None,
        master_sync: None,
        node_routing: None,
        peer_token_env: None,
        client_auth: None,
        asset_dispatch: None,
        logging: None,
        region: crate::region::Region::Jp,
        platform: None,
        protocol_directory: crate::config::default_protocol_directory(),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        tls: None,
        access_log: None,
        http_compression: None,
        environment: "release".into(),
        endpoint: "https://api.bang-dream-on.jp".into(),
        client_version: "1.0.3".into(),
        session_lock: true,
        upstream: Default::default(),
        response_cache: Default::default(),
        api_token_env: "unused".into(),
        internal_token_env: "unused".into(),
        accounts: Vec::new(),
        account_pool: Default::default(),
        global_login: None,
        player_id_env: None,
        player_credential_env: None,
        master_directory: None,
        master_retention: None,
        master_update: None,
        resource_snapshot: None,
        default_cdn_root: "https://static.bang-dream-on.jp".into(),
        cdn_credential_env: BTreeMap::from([("https://static.bang-dream-on.jp".into(), key)]),
    }
}
fn pool() -> DescriptorPool {
    DescriptorPool::decode(include_bytes!("../tests/fixtures/proxy-descriptors.pb").as_slice())
        .unwrap()
}
fn message(name: &str, value: Value) -> Vec<u8> {
    DynamicMessage::deserialize(pool().get_message_by_name(name).unwrap(), value)
        .unwrap()
        .encode_to_vec()
}
fn framed(bytes: Vec<u8>) -> Vec<u8> {
    let mut b = vec![0];
    b.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    b.extend(bytes);
    b
}
#[derive(Clone)]
struct Reply {
    bytes: Vec<u8>,
    headers: HeaderMap,
    trailers: HeaderMap,
    http_status: u16,
    delay: Duration,
    gate: Option<Arc<tokio::sync::Semaphore>>,
}
impl Reply {
    fn version() -> Self {
        Self {
            bytes: framed(message(
                "app.masterdata.VersionResponse",
                json!({"version":"master-fixture"}),
            )),
            headers: HeaderMap::new(),
            trailers: HeaderMap::from_iter([(
                "grpc-status".parse().unwrap(),
                "0".parse().unwrap(),
            )]),
            http_status: 200,
            delay: Duration::ZERO,
            gate: None,
        }
    }
    fn header(mut self, key: &'static str, value: &str) -> Self {
        self.headers.insert(key, value.parse().unwrap());
        self
    }
}
type ReceivedRequests = Arc<Mutex<Vec<(String, HeaderMap, Vec<u8>)>>>;
struct Fixture {
    url: String,
    received: ReceivedRequests,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn fixture(replies: Vec<Reply>) -> Fixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let seen = received.clone();
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            let replies = replies.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let seen = seen.clone();
                    let reply = replies.lock().unwrap().pop_front().expect("unexpected RPC");
                    async move {
                        let (parts, body) = request.into_parts();
                        let body = body.collect().await.unwrap().to_bytes();
                        seen.lock().unwrap().push((
                            parts.uri.path().into(),
                            parts.headers,
                            body.to_vec(),
                        ));
                        if let Some(gate) = &reply.gate {
                            gate.acquire().await.unwrap().forget();
                        }
                        tokio::time::sleep(reply.delay).await;
                        // Split the unary message across HTTP DATA frames; gRPC framing is independent.
                        let split = reply.bytes.len().min(3);
                        let frames = vec![
                            Ok::<_, Infallible>(Frame::data(Bytes::copy_from_slice(
                                &reply.bytes[..split],
                            ))),
                            Ok(Frame::data(Bytes::copy_from_slice(&reply.bytes[split..]))),
                            Ok(Frame::trailers(reply.trailers)),
                        ];
                        let mut response = Response::builder()
                            .status(reply.http_status)
                            .header("content-type", "application/grpc+proto")
                            .body(StreamBody::new(stream::iter(frames)))
                            .unwrap();
                        response.headers_mut().extend(reply.headers);
                        Ok::<_, Infallible>(response)
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(socket), service)
                    .await;
            });
        }
    });
    Fixture {
        url,
        received,
        task,
    }
}
fn client(f: &Fixture, mut cfg: Config) -> Arc<GameClient> {
    cfg.endpoint = f.url.clone();
    GameClient::for_test(cfg)
}
async fn body(response: axum::response::Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[test]
fn proxy_descriptor_and_int64_json_are_lossless() {
    let p = pool();
    assert_eq!(p.services().count(), 6);
    let m = DynamicMessage::deserialize(
        p.get_message_by_name("app.friend.FindByProfileIDRequest")
            .unwrap(),
        json!({"playerProfileId":"9223372036854775807"}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(m).unwrap()["playerProfileId"],
        "9223372036854775807"
    );
}
#[test]
fn version_selection_is_numeric_and_rejects_unsafe_or_inapplicable_paths() {
    let raw = r#"{"live":[{"minClientVersion":"1.0.10","version":"future","iOS":"h10"},{"minClientVersion":"1.0.2","version":"v2","iOS":"h2"},{"minClientVersion":"1.0.3","version":"v3","iOS":"h3"}]}"#;
    assert_eq!(
        resources::select(raw, "1.0.3").unwrap(),
        ("v3".into(), "h3".into())
    );
    assert!(resources::select(raw, "1.0.1").is_err());
    assert!(resources::select(r#"{"version":"../escape","iOS":"abc"}"#, "1.0.3").is_err());
    assert!(resources::select(r#"{"live":[],"version":"fallback","iOS":"abc"}"#, "1.0.3").is_err());
    assert_eq!(
        resources::select(r#"{"version":"v1","iOS":"abc"}"#, "1.0.3").unwrap(),
        ("v1".into(), "abc".into())
    );
}
#[test]
fn config_rejects_insecure_urls_credentials_paths_and_partial_accounts() {
    let c = config();
    assert!(c.validate().is_ok());
    for endpoint in [
        "http://example.com",
        "https://user:pass@example.com",
        "https://example.com/path",
        "https://example.com?x=1",
    ] {
        let mut c = c.clone();
        c.endpoint = endpoint.into();
        assert!(c.validate().is_err());
    }
    let mut c = c;
    c.player_id_env = Some("id".into());
    assert!(c.validate().is_err());
}
#[tokio::test]
async fn h2_unary_reads_trailers_and_sends_only_anonymous_headers() {
    let f = fixture(vec![Reply::version()]).await;
    let c = client(&f, config());
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["version"],
        "master-fixture"
    );
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[0].0, VERSION);
    assert_eq!(seen[0].1["x-platform"], "ios");
    assert!(seen[0].1.contains_key("x-request-id"));
    assert!(!seen[0].1.contains_key("x-player-credential"));
    assert_eq!(seen[0].2, [0, 0, 0, 0, 0]);
}
#[tokio::test]
async fn trailer_only_maintenance_is_observed_without_secret_or_message_leak() {
    let mut reply = Reply::version().header("x-sirius-cred", "must-not-leak");
    reply.bytes.clear();
    reply.trailers.insert("grpc-status", "2".parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "secret%20must-not-leak".parse().unwrap());
    reply
        .trailers
        .insert("x-sirius-error-code", "UNDER_MAINTENANCE".parse().unwrap());
    let f = fixture(vec![reply]).await;
    let c = client(&f, config());
    let app = api::router(c, "api".into(), "internal".into());
    let r = app
        .oneshot(
            Request::get("/api/v1/system")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let value = body(r).await;
    assert_eq!(value["status"], "unavailable");
    assert_eq!(value["observation"]["maintenance"], true);
    assert!(!value.to_string().contains("must-not-leak"));
}
#[tokio::test]
async fn malformed_or_missing_grpc_status_is_not_success() {
    let mut missing = Reply::version();
    missing.trailers.clear();
    let mut malformed = Reply::version();
    malformed.bytes[4] = 255;
    let mut compressed = Reply::version();
    compressed.bytes[0] = 1;
    let mut http_error = Reply::version();
    http_error.http_status = 403;
    for reply in [missing, malformed, compressed, http_error] {
        let f = fixture(vec![reply]).await;
        let c = client(&f, config());
        assert!(matches!(
            c.call(VERSION, json!({})).await,
            Err(AppError::Protocol)
        ));
    }
}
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
    let c = client(&f, cfg);
    let app = api::router(c, "api".into(), "internal".into());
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
async fn snapshot_is_version_pinned_and_invalid_rotation_marks_previous_stale() {
    let first = Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret");
    let second = Reply::version()
        .header("x-asset-version", r#"{"version":"r2","iOS":"hash2"}"#)
        .header("x-sirius-cred", "rotated-secret");
    let f = fixture(vec![first, second]).await;
    let c = client(&f, config());
    c.call(VERSION, json!({})).await.unwrap();
    let v = c.snapshot().await.unwrap();
    assert_eq!(v["stale"], false);
    assert_eq!(v["snapshot"]["resource_version"], "r1");
    assert_eq!(v["snapshot"]["master_version"], "master-fixture");
    assert!(!v.to_string().contains("fixture-cdn-secret"));
    c.call(VERSION, json!({})).await.unwrap();
    let v = c.snapshot().await.unwrap();
    assert_eq!(v["stale"], true);
    assert_eq!(v["snapshot"]["resource_version"], "r1");
}
#[tokio::test]
async fn unknown_cdn_never_produces_a_ready_snapshot() {
    let f = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"h1"}"#)
        .header("x-sirius-env", "https://unconfigured.example")])
    .await;
    let c = client(&f, config());
    c.call(VERSION, json!({})).await.unwrap();
    assert!(c.snapshot().await.is_err());
}
#[tokio::test]
async fn http_auth_scope_validation_and_rpc_allowlist_block_before_upstream() {
    let f = fixture(vec![]).await;
    let c = client(&f, config());
    let app = api::router(c.clone(), "api".into(), "internal".into());
    for (path, token, expected) in [
        ("/health", "", 200),
        ("/api/v1/system", "", 401),
        ("/internal/v1/resources/snapshot", "api", 401),
        ("/api/cbt/system", "api", 404),
        ("/api/release/system", "api", 404),
        ("/internal/release/resource-snapshot", "internal", 404),
        ("/api/v2/system", "api", 404),
        ("/internal/v2/resources/snapshot", "internal", 404),
        ("/api/v1/profiles/1", "api", 404),
        ("/api/v1/music/1/ranking", "api", 404),
        ("/api/v1/players/by-profile-id/0", "api", 400),
        ("/api/v1/players/by-profile-id/1", "internal", 401),
        ("/api/v1/system", "internal", 401),
        ("/api/v1/announcements?tab=99", "api", 400),
        ("/api/v1/players/by-profile-id/1", "api", 503),
        ("/internal/v1/resources/snapshot", "internal", 503),
    ] {
        let request = Request::get(path)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request)
                .await
                .unwrap()
                .status()
                .as_u16(),
            expected,
            "{path}"
        );
    }
    let health = app
        .clone()
        .oneshot(
            Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let health: Value =
        serde_json::from_slice(&health.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "sirius-api-proxy");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert!(health["uptime_secs"].is_u64());
    // Liveness only: no readiness, account, Master or upstream data joins the body.
    let mut keys: Vec<_> = health.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["service", "status", "uptime_secs", "version"]);
    assert!(matches!(
        c.call("/app.player.PlayerService/Register", json!({}))
            .await,
        Err(AppError::InvalidRequest)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}
#[tokio::test]
async fn announcement_serializes_nested_int64_and_enums() {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.announcement.GetResponse",
        json!({"announcement":{"id":"9007199254740993","category":"MAINTENANCE","title":"Maintenance"}}),
    ));
    let f = fixture(vec![reply]).await;
    let c = client(&f, config());
    let v = c
        .call(ANNOUNCEMENT, json!({"id":"9007199254740993"}))
        .await
        .unwrap();
    assert_eq!(v["announcement"]["id"], "9007199254740993");
    assert_eq!(v["announcement"]["category"], "MAINTENANCE");
}

#[tokio::test]
async fn deadline_bounds_stalled_body_and_marks_snapshot_stale() {
    let mut reply = Reply::version();
    reply.delay = Duration::from_millis(300);
    let f = fixture(vec![reply]).await;
    let mut c = client(&f, config());
    GameClient::set_test_timeout(&mut c, Duration::from_millis(50));
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(c.observation().await.grpc_status, None);
}

#[tokio::test]
async fn oversized_response_is_rejected_before_protobuf_decode() {
    let mut reply = Reply::version();
    reply.bytes = vec![0; 8 * 1024 * 1024 + 1];
    let f = fixture(vec![reply]).await;
    let c = client(&f, config());
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Protocol)
    ));
}

fn account_config() -> Config {
    let mut c = config();
    let id = format!("SIRIUS_RANK_ID_{}", uuid::Uuid::new_v4().simple());
    let credential = format!("{id}_SECRET");
    std::env::set_var(&id, "ranking-account");
    std::env::set_var(&credential, "ranking-secret");
    c.player_id_env = Some(id);
    c.player_credential_env = Some(credential);
    c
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
            client(&f, account_config()),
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
        client(&f, account_config()),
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

fn whoami_reply(id: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message("app.player.WhoamiResponse", json!({"playerId":id})));
    reply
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
        client(&f, account_config()),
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
async fn identity_mismatch_or_failed_auth_never_fetches_private_data() {
    use crate::client::PLAYER_DATA;
    for mut reply in [whoami_reply("wrong-account"), whoami_reply("")] {
        let f = fixture(vec![Reply::version(), reply.clone()]).await;
        assert!(matches!(
            client(&f, account_config())
                .call(PLAYER_DATA, json!({}))
                .await,
            Err(AppError::Protocol)
        ));
        assert_eq!(f.received.lock().unwrap().len(), 2);
        reply.trailers.insert("grpc-status", "16".parse().unwrap());
        let f = fixture(vec![Reply::version(), reply]).await;
        assert!(matches!(
            client(&f, account_config())
                .call(PLAYER_DATA, json!({}))
                .await,
            Err(AppError::Grpc(16))
        ));
        assert_eq!(f.received.lock().unwrap().len(), 2);
    }
    let f = fixture(vec![]).await;
    assert!(matches!(
        client(&f, config()).call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}

fn master_fixture() -> (
    crate::master::Manifest,
    crate::master::MasterDecoder,
    &'static [u8],
) {
    use crate::master::{Entry, Manifest, MasterDecoder};
    let manifest = Manifest {
        version: "fixture-v1".into(),
        release_version: None,
        files: vec![Entry {
            name: "MasterFixture.bin".into(),
            size: 160,
            hash: "2ab094c0a35d383567fc5582498aae73593d341b0ccb304826d07850c0498def".into(),
        }],
    };
    let decoder = MasterDecoder::new(
        &std::array::from_fn(|i| i as u8),
        std::array::from_fn(|i| (i + 32) as u8),
    );
    (
        manifest,
        decoder,
        include_bytes!("../tests/fixtures/master-synthetic.bin"),
    )
}

#[test]
fn master_decryption_matches_independent_reference_and_rejects_corruption() {
    use crate::master::{key_from_hex, MasterDecoder, MasterError};
    let (manifest, decoder, data) = master_fixture();
    assert_eq!(
        decoder.decode(&manifest.files[0], data).unwrap(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    let mut corrupt = data.to_vec();
    corrupt[33] ^= 1;
    assert!(matches!(
        decoder.decode(&manifest.files[0], &corrupt),
        Err(MasterError::Integrity)
    ));
    assert!(matches!(
        decoder.decode(&manifest.files[0], &data[..data.len() - 1]),
        Err(MasterError::Integrity)
    ));
    assert!(matches!(
        MasterDecoder::new(&[0; 32], [0; 32]).decode(&manifest.files[0], data),
        Err(MasterError::Cipher)
    ));
    assert!(key_from_hex("1234").is_err());
    assert!(key_from_hex(&"é".repeat(32)).is_err());
    assert_eq!(key_from_hex(&"00".repeat(32)).unwrap(), [0; 32]);
}

#[test]
fn master_manifest_rejects_traversal_duplicates_bad_hash_and_unbounded_files() {
    use crate::master::Manifest;
    let (manifest, _, _) = master_fixture();
    let original = serde_json::to_value(manifest).unwrap();
    for changes in [
        json!({"name":"../MasterFixture.bin"}),
        json!({"name":"Master/Other.bin"}),
        json!({"name":"MasterFixture.json"}),
        json!({"size":33554464}),
        json!({"size":0}),
        json!({"size":65}),
        json!({"hash":"0"}),
    ] {
        let mut value = original.clone();
        value["files"][0]
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        assert!(Manifest::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    for version in ["../escape", "", "x/y", "x?y"] {
        let mut value = original.clone();
        value["version"] = json!(version);
        assert!(Manifest::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    let mut duplicate = original.clone();
    duplicate["files"]
        .as_array_mut()
        .unwrap()
        .push(original["files"][0].clone());
    assert!(Manifest::parse(&serde_json::to_vec(&duplicate).unwrap()).is_err());
}

#[test]
fn master_manifest_keeps_the_optional_release_version_and_stays_strict() {
    use crate::master::Manifest;
    let (manifest, _, _) = master_fixture();
    // Manifests from before client 1.3 serialize to the same bytes, so content hashes hold.
    let original = serde_json::to_value(manifest).unwrap();
    assert!(original.get("releaseVersion").is_none());
    let mut value = original.clone();
    value["releaseVersion"] = json!("1.3.0.300");
    let parsed = Manifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(parsed.release_version.as_deref(), Some("1.3.0.300"));
    assert_eq!(serde_json::to_value(parsed).unwrap(), value);
    for invalid in [json!("../escape"), json!(""), json!("1.3 0"), json!(1.3)] {
        value["releaseVersion"] = invalid;
        assert!(Manifest::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    let mut unknown = original;
    unknown["other"] = json!("x");
    assert!(Manifest::parse(&serde_json::to_vec(&unknown).unwrap()).is_err());
}

#[test]
fn master_import_publishes_complete_snapshot_and_preserves_previous_on_failure() {
    use crate::master::import_directory;
    let (mut manifest, decoder, data) = master_fixture();
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    let output = root.path().join("output");
    std::fs::create_dir(&input).unwrap();
    let write_manifest = |manifest: &crate::master::Manifest| {
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap()
    };
    write_manifest(&manifest);
    std::fs::write(input.join("MasterFixture.bin"), data).unwrap();
    let receipt = import_directory(&input, &output, &decoder).unwrap();
    assert_eq!(receipt.tables, 1);
    assert_eq!(
        std::fs::read_to_string(output.join("CURRENT")).unwrap(),
        receipt.snapshot
    );
    assert_eq!(
        std::fs::read(output.join(&receipt.snapshot).join("MasterFixture.json")).unwrap(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    // A late failure must not replace CURRENT or expose a partial second snapshot.
    let mut absent = manifest.files[0].clone();
    absent.name = "MasterAbsent.bin".into();
    manifest.files.push(absent);
    manifest.version = "fixture-v2".into();
    write_manifest(&manifest);
    assert!(import_directory(&input, &output, &decoder).is_err());
    assert_eq!(
        std::fs::read_to_string(output.join("CURRENT")).unwrap(),
        receipt.snapshot
    );
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), 3);
}

#[tokio::test]
async fn master_http_serves_imported_raw_json_with_version_without_game_calls() {
    let (manifest, decoder, data) = master_fixture();
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    let output = root.path().join("output");
    std::fs::create_dir(&input).unwrap();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.join("MasterFixture.bin"), data).unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let f = fixture(vec![]).await;
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    for (path, token, status) in [
        ("/api/v1/master-data", "internal", 401),
        ("/api/other/master", "api", 404),
        ("/api/v1/master-data/tables/MasterMissing", "api", 404),
        ("/api/v1/master-data", "api", 200),
        ("/api/v1/master-data/tables/MasterFixture", "api", 200),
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
        assert_eq!(response.status().as_u16(), status);
        if status == 200 {
            assert_eq!(response.headers()["x-master-version"], "fixture-v1");
            assert_eq!(response.headers()["cache-control"], "private, no-cache");
            let etag = response.headers()["etag"].to_str().unwrap().to_owned();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                etag,
                format!("\"{}\"", crate::master_registry::digest(&bytes))
            );
            if path.ends_with("MasterFixture") {
                assert_eq!(
                    bytes.as_ref(),
                    include_bytes!("../tests/fixtures/master-synthetic.json")
                );
            } else {
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap()["tables"],
                    json!(["MasterFixture"])
                );
            }
        }
    }
    std::fs::write(output.join("CURRENT"), "../escape").unwrap();
    assert!(crate::master::read_current(&output, None).is_err());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/master-data")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert!(f.received.lock().unwrap().is_empty());
}

async fn cdn_fixture(replies: Vec<Reply>) -> Fixture {
    use axum::{extract::State, routing::any, Router};
    type CdnState = (
        Arc<Mutex<std::collections::VecDeque<Reply>>>,
        ReceivedRequests,
    );
    async fn serve(
        State((replies, seen)): State<CdnState>,
        request: axum::extract::Request,
    ) -> axum::response::Response {
        let (parts, body) = request.into_parts();
        let body = body.collect().await.unwrap().to_bytes().to_vec();
        seen.lock()
            .unwrap()
            .push((parts.uri.path().into(), parts.headers, body));
        let reply = replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected CDN request");
        tokio::time::sleep(reply.delay).await;
        let mut response = axum::response::Response::builder()
            .status(reply.http_status)
            .body(axum::body::Body::from(reply.bytes))
            .unwrap();
        response.headers_mut().extend(reply.headers);
        response
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .fallback(any(serve))
        .with_state((Arc::new(Mutex::new(replies.into())), received.clone()));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Fixture {
        url,
        received,
        task,
    }
}
fn cdn_reply(bytes: Vec<u8>) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = bytes;
    reply
}
fn remote_master_config(cdn: &Fixture, directory: &std::path::Path) -> Config {
    remote_master_config_at(&cdn.url, directory)
}
fn remote_master_config_at(root: &str, directory: &std::path::Path) -> Config {
    let mut cfg = config();
    let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
    cfg.default_cdn_root = root.into();
    cfg.cdn_credential_env = BTreeMap::from([(root.into(), reference)]);
    cfg.master_directory = Some(directory.into());
    let name = format!("SIRIUS_UPDATE_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(format!("{name}_USER"), "fixture-user");
    std::env::set_var(
        format!("{name}_KEY"),
        (0..32).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    std::env::set_var(
        format!("{name}_IV"),
        (32..64).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    cfg.master_update = Some(crate::config::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: Default::default(),
        username_env: Some(format!("{name}_USER")),
        key_hex_env: format!("{name}_KEY"),
        iv_hex_env: format!("{name}_IV"),
        interval_seconds: 60,
    });
    cfg
}
fn remote_master_manifest() -> Vec<u8> {
    let (mut manifest, _, _) = master_fixture();
    manifest.version = "master-fixture".into();
    manifest.release_version = Some("1.3.0.300".into());
    serde_json::to_vec(&manifest).unwrap()
}

#[tokio::test]
async fn remote_master_flow_downloads_verifies_publishes_and_skips_unchanged_version() {
    use crate::master_update::MasterUpdater;
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = client(&game, cfg.clone());
    let updater = MasterUpdater::new(&cfg, c.clone()).unwrap();
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["receipt"]["source"], "remote");
    let table = crate::master::read_current(root.path(), Some("MasterFixture")).unwrap();
    assert_eq!(
        table.bytes,
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(table.version, "master-fixture");
    let pointer = std::fs::read(root.path().join("CURRENT")).unwrap();
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(std::fs::read(root.path().join("CURRENT")).unwrap(), pointer);
    let status = c.master_update_status().await;
    assert_eq!(status["status"], "ready");
    assert!(!status.to_string().contains("fixture-cdn-secret"));
    let seen = cdn.received.lock().unwrap();
    assert_eq!(
        seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        [
            "/master/master-fixture/MasterManifest.json",
            "/master/master-fixture/MasterFixture.bin"
        ]
    );
    for (_, headers, _) in seen.iter() {
        assert_eq!(
            headers["user-agent"],
            concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            headers["authorization"],
            "Basic Zml4dHVyZS11c2VyOmZpeHR1cmUtY2RuLXNlY3JldA=="
        );
        assert!(!headers.contains_key("x-player-credential"));
        assert!(!headers.contains_key("x-player-id"));
        // Server-side compression must not turn on reqwest decoding (CDN fingerprint).
        assert!(!headers.contains_key("accept-encoding"));
    }
    assert_eq!(game.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn remote_master_errors_preserve_installed_snapshot_and_clean_staging() {
    use crate::master_update::MasterUpdater;
    for mode in [
        "corrupt",
        "manifest-version",
        "version-changed",
        "credential-changed",
        "redirect",
        "oversized",
        "unknown-cdn",
        "maintenance",
    ] {
        let root = tempfile::tempdir().unwrap();
        let input = tempfile::tempdir().unwrap();
        let (manifest, decoder, bytes) = master_fixture();
        std::fs::write(
            input.path().join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
        let original =
            crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
        let mut first = Reply::version();
        if mode == "unknown-cdn" {
            first = first.header("x-sirius-env", "https://unconfigured.example");
        }
        if mode == "maintenance" {
            first.trailers.insert("grpc-status", "2".parse().unwrap());
            first = first.header("x-sirius-error-code", "UNDER_MAINTENANCE");
        }
        let mut second = Reply::version();
        if mode == "version-changed" {
            second.bytes = framed(message(
                "app.masterdata.VersionResponse",
                json!({"version":"new-version"}),
            ));
        }
        if mode == "credential-changed" {
            second = second.header("x-sirius-cred", "rotated-unconfigured-password");
        }
        let mut cdn_replies = Vec::new();
        if !matches!(mode, "unknown-cdn" | "maintenance") {
            let mut reply = cdn_reply(if mode == "manifest-version" {
                serde_json::to_vec(&manifest).unwrap()
            } else {
                remote_master_manifest()
            });
            if mode == "redirect" {
                reply.http_status = 302;
                reply = reply.header("location", "/must-not-follow");
            }
            if mode == "oversized" {
                reply.bytes = vec![b' '; 1024 * 1024 + 1];
            }
            cdn_replies.push(reply);
            if matches!(mode, "corrupt" | "version-changed" | "credential-changed") {
                let mut bytes = bytes.to_vec();
                if mode == "corrupt" {
                    bytes[33] ^= 1;
                }
                cdn_replies.push(cdn_reply(bytes));
            }
        }
        let cdn = cdn_fixture(cdn_replies).await;
        let game = fixture(vec![first, second]).await;
        let cfg = remote_master_config(&cdn, root.path());
        let c = client(&game, cfg.clone());
        assert!(
            MasterUpdater::new(&cfg, c.clone())
                .unwrap()
                .update_once()
                .await
                .is_err(),
            "{mode}"
        );
        assert_eq!(c.master_update_status().await["status"], "failed");
        assert_eq!(
            std::fs::read_to_string(root.path().join("CURRENT")).unwrap(),
            original.snapshot,
            "{mode}"
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 3, "{mode}");
        if matches!(mode, "maintenance" | "unknown-cdn") {
            assert!(cdn.received.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn master_writer_lock_excludes_concurrent_imports_and_releases_on_drop() {
    let root = tempfile::tempdir().unwrap();
    let lock = crate::master::WriterLock::acquire(root.path()).unwrap();
    assert!(crate::master::WriterLock::acquire(root.path()).is_err());
    drop(lock);
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
}

#[tokio::test]
async fn remote_master_deadline_releases_writer_and_never_publishes() {
    use crate::master_update::{MasterUpdater, UpdateError};
    let root = tempfile::tempdir().unwrap();
    let mut delayed = cdn_reply(remote_master_manifest());
    delayed.delay = Duration::from_secs(1);
    let cdn = cdn_fixture(vec![delayed]).await;
    let game = fixture(vec![Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = client(&game, cfg.clone());
    let mut updater = MasterUpdater::new(&cfg, c.clone()).unwrap();
    MasterUpdater::test_timing(
        &mut updater,
        Duration::from_millis(100),
        Duration::from_secs(60),
    );
    assert!(matches!(
        updater.update_once().await,
        Err(UpdateError::Timeout)
    ));
    assert!(!root.path().join("CURRENT").exists());
    assert_eq!(c.master_update_status().await["status"], "failed");
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
}

#[tokio::test]
async fn master_scheduler_runs_checks_then_stops_without_overlapping_writers() {
    use crate::master_update::MasterUpdater;
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = client(&game, cfg.clone());
    let mut updater = MasterUpdater::new(&cfg, c.clone()).unwrap();
    MasterUpdater::test_timing(
        &mut updater,
        Duration::from_secs(5),
        Duration::from_millis(100),
    );
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(updater.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if c.master_update_status().await["result"]["action"] == "unchanged" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(game.received.lock().unwrap().len(), 3);
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
    let app = api::router(c, "api".into(), "internal".into());
    for (token, status) in [("api", 401), ("internal", 200)] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/internal/v1/master-data/updater")
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
    }
}

#[test]
fn updater_configuration_requires_output_and_bounded_interval() {
    let mut cfg = config();
    cfg.master_update = Some(crate::config::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: Default::default(),
        username_env: Some("U".into()),
        key_hex_env: "K".into(),
        iv_hex_env: "I".into(),
        interval_seconds: 300,
    });
    assert!(cfg.validate().is_err());
    cfg.master_directory = Some("master-data".into());
    assert!(cfg.validate().is_ok());
    for seconds in [0, 59, 86401, u64::MAX] {
        cfg.master_update.as_mut().unwrap().interval_seconds = seconds;
        assert!(cfg.validate().is_err());
    }
}

#[tokio::test]
async fn remote_master_repairs_missing_table_in_matching_version() {
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (_, decoder, bytes) = master_fixture();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        remote_master_manifest(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let original = crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
    std::fs::remove_file(
        root.path()
            .join(&original.snapshot)
            .join("MasterFixture.json"),
    )
    .unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = client(&game, cfg.clone());
    let result = crate::master_update::MasterUpdater::new(&cfg, c)
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert_eq!(result["action"], "updated");
    assert_ne!(result["receipt"]["snapshot"], original.snapshot);
    let status = crate::master::read_current(root.path(), None).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&status.bytes).unwrap()["source"],
        "remote"
    );
    assert_eq!(
        crate::master::read_current(root.path(), Some("MasterFixture"))
            .unwrap()
            .bytes,
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
}

fn copy_tree(source: &std::path::Path, target: &std::path::Path) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
}
fn copy_protocol_bundle() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    copy_tree(
        &crate::config::default_protocol_directory().join("proto"),
        &temp.path().join("proto"),
    );
    std::fs::copy(
        crate::config::default_protocol_directory().join("bundle.json"),
        temp.path().join("bundle.json"),
    )
    .unwrap();
    temp
}
fn edit_version_proto(bundle: &std::path::Path, old: &str, new: &str) {
    let file = bundle.join("proto/app/masterdata/masterdata_service.proto");
    let source = std::fs::read_to_string(&file).unwrap();
    assert!(source.contains(old));
    std::fs::write(file, source.replace(old, new)).unwrap();
}

#[test]
fn proto_sources_compile_against_independent_proxy_descriptor_baseline() {
    let loaded =
        crate::protocol::ProtocolBundle::load(&crate::config::default_protocol_directory())
            .unwrap();
    let original = pool();
    assert_eq!(loaded.pool.files().len(), 47);
    assert_eq!(loaded.pool.services().len(), 6);
    assert_eq!(
        loaded.pool.all_messages().len(),
        original.all_messages().len()
    );
    assert_eq!(loaded.pool.all_enums().len(), original.all_enums().len());
    crate::protocol::compatible(&original, &loaded.pool).unwrap();
    crate::protocol::compatible(&loaded.pool, &original).unwrap();
    let msg = DynamicMessage::deserialize(
        loaded
            .pool
            .get_message_by_name("app.friend.FindByProfileIDRequest")
            .unwrap(),
        json!({"playerProfileId":"9007199254740993"}),
    )
    .unwrap();
    assert_eq!(
        msg.encode_to_vec(),
        message(
            "app.friend.FindByProfileIDRequest",
            json!({"playerProfileId":"9007199254740993"})
        )
    );
}

#[tokio::test]
async fn proto_reload_switches_whole_bundle_after_inflight_call_and_invalidates_snapshot() {
    for session_lock in [true, false] {
        check_reload_with_inflight_call(session_lock).await;
    }
}

async fn check_reload_with_inflight_call(session_lock: bool) {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.session_lock = session_lock;
    cfg.protocol_directory = directory.path().into();
    // Client starts with the original source schema.
    let mut first = Reply::version().header("x-asset-version", r#"{"version":"v1","iOS":"h1"}"#);
    first.delay = Duration::from_millis(500);
    // The server already emits an additive field, unknown to the initial client.
    let mut extended = message(
        "app.masterdata.VersionResponse",
        json!({"version":"master-fixture"}),
    );
    extended.extend_from_slice(&[0x12, 0x03, b'n', b'e', b'w']); // string field 2
    first.bytes = framed(extended.clone());
    let mut second = Reply::version().header("x-asset-version", r#"{"version":"v2","iOS":"h2"}"#);
    second.bytes = framed(extended);
    let f = fixture(vec![first, second]).await;
    let c = client(&f, cfg);
    let old_status = c.protocol_status().unwrap();
    assert_eq!(old_status.codec, "native");
    let inflight = c.clone();
    let request = tokio::spawn(async move { inflight.call(VERSION, json!({})).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.received.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    std::fs::write(
        directory.path().join("bundle.json"),
        r#"{"version":"1.0.4"}"#,
    )
    .unwrap();
    let reloaded = c.reload_protocol().await.unwrap();
    assert_eq!(reloaded.generation, 2);
    assert_eq!(reloaded.codec, "dynamic");
    assert_eq!(reloaded.version, "1.0.4");
    assert_ne!(old_status.sha256, reloaded.sha256);
    assert!(request.await.unwrap().get("extra").is_none());
    assert_eq!(c.snapshot().await.unwrap()["stale"], true);
    assert!(c.observation().await.master_version.is_none());
    assert_eq!(c.call(VERSION, json!({})).await.unwrap()["extra"], "new");
    assert_eq!(
        c.snapshot().await.unwrap()["snapshot"]["protocol_version"],
        "1.0.4"
    );
    assert_eq!(c.reload_protocol().await.unwrap().generation, 2); // unchanged is idempotent
}

#[tokio::test]
async fn proto_reload_errors_keep_previous_schema_and_auth_is_internal_only() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.protocol_directory = directory.path().into();
    let f = fixture(vec![Reply::version()]).await;
    let c = client(&f, cfg);
    let original = c.protocol_status().unwrap();
    let file = directory
        .path()
        .join("proto/app/masterdata/masterdata_service.proto");
    let source = std::fs::read_to_string(&file).unwrap();
    for candidate in [
        "not valid protobuf".into(),
        source.replace("string version = 1;", "string version = 9;"),
        source.replace("string version = 1;", "int64 version = 1;"),
        source.replace(
            "skip_authentication) = true",
            "skip_authentication) = false",
        ),
        source.replace(
            "returns (.app.masterdata.VersionResponse)",
            "returns (stream .app.masterdata.VersionResponse)",
        ),
        source.replace("rpc Version (", "rpc Renamed ("),
        format!("{source}\nimport \"../private.proto\";"),
    ] {
        std::fs::write(&file, candidate).unwrap();
        assert!(c.reload_protocol().await.is_err());
        assert_eq!(c.protocol_status().unwrap().sha256, original.sha256);
        assert_eq!(c.protocol_status().unwrap().codec, "native");
    }
    // Nested response fields are part of the compatibility boundary too.
    std::fs::write(&file, &source).unwrap();
    let nested = directory.path().join("proto/entity/player_profile.proto");
    let nested_source = std::fs::read_to_string(&nested).unwrap();
    std::fs::write(
        &nested,
        nested_source.replace("int64 profile_id = 6;", "string profile_id = 6;"),
    )
    .unwrap();
    assert!(c.reload_protocol().await.is_err());
    assert_eq!(c.protocol_status().unwrap().sha256, original.sha256);
    assert_eq!(c.protocol_status().unwrap().codec, "native");
    std::fs::write(&nested, nested_source).unwrap();
    std::fs::write(&file, "invalid protobuf").unwrap();
    // Runtime continues to use the old in-memory schema even with invalid files on disk.
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["version"],
        "master-fixture"
    );
    let app = api::router(c, "api".into(), "internal".into());
    for (path, method, token, status) in [
        ("/internal/v1/protocol", "GET", "internal", 200),
        ("/internal/v1/protocol/reload", "POST", "api", 401),
        ("/internal/other/protocol/reload", "POST", "internal", 404),
        ("/internal/v1/protocol/reload", "GET", "internal", 405),
        ("/internal/v1/protocol/reload", "POST", "internal", 422),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 422 {
            let value = body(response).await;
            assert!(!value.to_string().contains("private.proto"));
        }
    }
    assert_eq!(f.received.lock().unwrap().len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn proto_bundle_symlink_deployment_reloads_but_nested_symlinks_are_rejected() {
    use std::os::unix::fs::symlink;
    let original = copy_protocol_bundle();
    let replacement = copy_protocol_bundle();
    let deployment = tempfile::tempdir().unwrap();
    let active = deployment.path().join("current");
    symlink(original.path(), &active).unwrap();
    let mut cfg = config();
    cfg.protocol_directory = active.clone();
    let f = fixture(vec![]).await;
    let c = client(&f, cfg);
    edit_version_proto(
        replacement.path(),
        "string version = 1;",
        "string version = 1;\n string extra = 2;",
    );
    let link = deployment.path().join("next");
    symlink(replacement.path(), &link).unwrap();
    std::fs::rename(link, &active).unwrap();
    assert_eq!(c.reload_protocol().await.unwrap().generation, 2);
    symlink(
        original.path().join("proto/entity/player.proto"),
        replacement.path().join("proto/escape.proto"),
    )
    .unwrap();
    assert!(c.reload_protocol().await.is_err());
    assert_eq!(c.protocol_status().unwrap().generation, 2);
    assert!(f.received.lock().unwrap().is_empty());
}

// Exercise every exposed response tree, including optional presence, enum names /
// unknown enum numbers, repeated messages and 64-bit values beyond JS precision.
fn populated_proto(desc: prost_reflect::MessageDescriptor, depth: usize, unknown: bool) -> Value {
    use prost_reflect::Kind;
    let mut object = serde_json::Map::new();
    if depth == 0 {
        return Value::Object(object);
    }
    for field in desc.fields() {
        assert!(
            !field.is_map(),
            "add map fixture when the exposed schema gains maps"
        );
        let value = match field.kind() {
            Kind::Message(child) => populated_proto(child, depth - 1, unknown),
            Kind::Enum(e) => {
                if unknown {
                    json!(123456)
                } else {
                    json!(e.values().last().unwrap().name())
                }
            }
            Kind::Bool => json!(true),
            Kind::String => json!("fixture 中文"),
            Kind::Bytes => json!("AAH+/w=="),
            Kind::Double | Kind::Float => json!(1.5),
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => json!("-9007199254740993"),
            Kind::Uint64 | Kind::Fixed64 => json!("18446744073709551615"),
            _ => json!(123),
        };
        object.insert(
            field.json_name().into(),
            if field.is_list() {
                json!([value])
            } else {
                value
            },
        );
    }
    Value::Object(object)
}

#[test]
fn native_codecs_match_independent_wire_and_dynamic_json_for_all_exposed_routes() {
    let loaded =
        crate::protocol::ProtocolBundle::load(&crate::config::default_protocol_directory())
            .unwrap();
    assert_eq!(loaded.status.codec, "native");
    assert_eq!(loaded.status.sha256, crate::native::SHA256);
    let original = pool();
    for route in crate::protocol::ROUTES {
        let method = crate::protocol::method(&original, route).unwrap();
        for unknown in [false, true] {
            for input in [json!({}), populated_proto(method.input(), 6, unknown)] {
                let expected = DynamicMessage::deserialize(method.input(), input.clone()).unwrap();
                if !unknown {
                    assert!(
                        crate::native::encode("jp", route, &input)
                            .unwrap()
                            .is_some(),
                        "native encode {route}"
                    );
                }
                let encoded = loaded.encode(route, input).unwrap();
                assert_eq!(
                    DynamicMessage::decode(method.input(), encoded.as_slice()).unwrap(),
                    expected,
                    "{route}"
                );
            }
            for output in [json!({}), populated_proto(method.output(), 6, unknown)] {
                let message = DynamicMessage::deserialize(method.output(), output).unwrap();
                let expected = serde_json::to_value(&message).unwrap();
                if !unknown {
                    assert!(
                        crate::native::decode("jp", route, &message.encode_to_vec())
                            .unwrap()
                            .is_some(),
                        "native decode {route}"
                    );
                }
                assert_eq!(
                    loaded.decode(route, &message.encode_to_vec()).unwrap(),
                    expected,
                    "{route}"
                );
            }
        }
        assert!(loaded.decode(route, &[0xff]).is_err());
        assert!(loaded.encode(route, json!({"notAField": true})).is_err());
    }
}

#[test]
fn jp_1_0_4_fields_decode_natively_and_dynamically() {
    let loaded =
        crate::protocol::ProtocolBundle::load(&crate::config::default_protocol_directory())
            .unwrap();
    assert_eq!(loaded.status.version, "1.0.4");
    assert_eq!(loaded.status.codec, "native");
    let cases = [
        (
            crate::client::ANNOUNCEMENT,
            "app.announcement.GetResponse",
            json!({"announcement":{"title":"t","platform":"ANNOUNCEMENT_PLATFORM_ANDROID"}}),
            "/announcement/platform",
            json!("ANNOUNCEMENT_PLATFORM_ANDROID"),
        ),
        (
            crate::client::PLAYER_DATA,
            "app.player.GetPlayerDataResponse",
            json!({"playerData":{"characterCurrentCostumes":[{"characterId":"7","costumeTarget":2,"costumeGroupId":"9"}],
                "characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]},
                "notification":{"characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]}}),
            "/playerData/characterCurrentCostumes/0/costumeGroupId",
            json!("9"),
        ),
    ];
    for (route, name, value, pointer, expected) in cases {
        let bytes = message(name, value);
        let dynamic = loaded.decode(route, &bytes).unwrap();
        assert_eq!(dynamic.pointer(pointer), Some(&expected), "{route}");
        let native = crate::native::decode("jp", route, &bytes).unwrap().unwrap();
        assert_eq!(native, dynamic, "{route}");
    }
}
#[test]
fn native_selection_uses_content_not_path_and_dynamic_startup_supports_new_fields() {
    let directory = copy_protocol_bundle();
    let load = || crate::protocol::ProtocolBundle::load(directory.path()).unwrap();
    assert_eq!(load().status.codec, "native");
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "// comment only\n  string version = 1;",
    );
    assert_eq!(load().status.codec, "native");
    // Same version tag, changed schema: must never select the old native codec.
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    let updated = load();
    assert_eq!(updated.status.codec, "dynamic");
    assert_eq!(
        updated.decode(VERSION, &[0x12, 0x01, b'x']).unwrap()["extra"],
        "x"
    );
    // Restoring a complete built-in bundle and restarting returns to native.
    edit_version_proto(directory.path(), "\n  string extra = 2;", "");
    assert_eq!(load().status.codec, "native");
}

#[test]
fn shipped_protocol_and_fixture_contain_only_proxy_dependency_closure() {
    use prost_reflect::Kind;
    use std::collections::BTreeSet;
    let source =
        crate::protocol::ProtocolBundle::load(&crate::config::default_protocol_directory())
            .unwrap();
    for p in [source.pool, pool()] {
        let actual_routes: BTreeSet<_> = p
            .services()
            .flat_map(|service| {
                service
                    .methods()
                    .map(|method| format!("/{}/{}", service.full_name(), method.name()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let expected_routes = crate::protocol::ROUTES
            .iter()
            .map(|route| route.to_string())
            .collect();
        assert_eq!(actual_routes, expected_routes);
        let mut reachable = BTreeSet::new();
        let mut pending = Vec::new();
        for route in crate::protocol::ROUTES {
            let method = crate::protocol::method(&p, route).unwrap();
            pending.extend([
                Kind::Message(method.input()),
                Kind::Message(method.output()),
            ]);
        }
        while let Some(kind) = pending.pop() {
            match kind {
                Kind::Message(message) => {
                    if reachable.insert(message.full_name().to_owned()) {
                        pending.extend(message.fields().map(|field| field.kind()));
                    }
                }
                Kind::Enum(enumeration) => {
                    reachable.insert(enumeration.full_name().to_owned());
                }
                _ => {}
            }
        }
        let shipped: BTreeSet<_> = p
            .all_messages()
            .map(|m| m.full_name().to_owned())
            .chain(p.all_enums().map(|e| e.full_name().to_owned()))
            .filter(|name| !name.starts_with("google.protobuf."))
            .collect();
        assert_eq!(shipped, reachable, "no unused game types may be shipped");
        assert_eq!(
            p.all_extensions()
                .map(|e| e.full_name().to_owned())
                .collect::<Vec<_>>(),
            ["entity.method_options.skip_authentication"]
        );
        assert_eq!(
            p.files()
                .filter(|f| f.name().starts_with("google/"))
                .map(|f| f.name().to_owned())
                .collect::<Vec<_>>(),
            ["google/protobuf/descriptor.proto"]
        );
    }
}

#[test]
fn dotted_resource_versions_remain_single_safe_path_components() {
    assert_eq!(
        resources::select(r#"{"version":"2.3.4.567","iOS":"hash"}"#, "1.0.3")
            .unwrap()
            .0,
        "2.3.4.567"
    );
    for value in [".", "..", "../x", "x/y", "%2e%2e", "x?y", "x#y"] {
        let raw = json!({"version": value, "iOS": "hash"}).to_string();
        assert!(resources::select(&raw, "1.0.3").is_err());
    }
}

#[test]
fn master_versions_accept_version_hash_without_allowing_arbitrary_paths() {
    for version in [
        "fixture",
        "2.3.4.567",
        "2.3.4.567/0123456789abcdef0123456789abcdef",
    ] {
        assert!(crate::master::safe_version(version));
        let input = json!({"version":version,"files":[{"name":"MasterFixture.bin","hash":"a".repeat(64),"size":96}]}).to_string();
        assert!(crate::master::Manifest::parse(input.as_bytes()).is_ok());
    }
    for version in [
        "",
        ".",
        "..",
        "/hash",
        "version/",
        "version/../hash",
        "../hash",
        "version/..",
        "a/b/c",
        "a/%2e%2e",
        "a?x/b",
        "a#b",
    ] {
        assert!(!crate::master::safe_version(version));
    }
    assert!(!crate::master::safe_component("version/hash"));
}

#[test]
fn session_lock_defaults_on_and_accepts_explicit_opt_out() {
    let source = include_str!("../sirius-api-config.example.yaml");
    let omitted = source.replace("session_lock: true", "");
    assert!(
        yaml_serde::from_str::<Config>(&omitted)
            .unwrap()
            .session_lock
    );
    let opted_out = source.replace("session_lock: true", "session_lock: false");
    assert!(
        !yaml_serde::from_str::<Config>(&opted_out)
            .unwrap()
            .session_lock
    );
}

async fn wait_for_requests(f: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.received.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn session_lock_controls_overlap_of_different_authenticated_apis() {
    use crate::client::{PROFILE, WHOAMI};
    for locked in [true, false] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut identity = whoami_reply("ranking-account");
        identity.gate = Some(gate.clone());
        let mut profile = Reply::version();
        profile.bytes = framed(message("app.friend.FindByProfileIDResponse", json!({})));
        let f = fixture(vec![Reply::version(), identity, profile]).await;
        let mut cfg = account_config();
        cfg.session_lock = locked;
        let c = client(&f, cfg);
        c.call(VERSION, json!({})).await.unwrap();
        let first_client = c.clone();
        let first = tokio::spawn(async move { first_client.call(WHOAMI, json!({})).await });
        wait_for_requests(&f, 2).await;
        let second_client = c.clone();
        let second = tokio::spawn(async move {
            second_client
                .call(PROFILE, json!({"playerProfileId":"123"}))
                .await
        });
        if locked {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(f.received.lock().unwrap().len(), 2);
            assert!(!second.is_finished());
        } else {
            wait_for_requests(&f, 3).await;
            // The second request reached the server while Whoami is still blocked.
            assert!(!first.is_finished());
        }
        gate.add_permits(1);
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(f.received.lock().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn unlocked_authenticated_bootstrap_is_single_flight() {
    use crate::client::WHOAMI;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut version = Reply::version();
    version.gate = Some(gate.clone());
    let f = fixture(vec![
        version,
        whoami_reply("ranking-account"),
        whoami_reply("ranking-account"),
    ])
    .await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    let c = client(&f, cfg);
    let a = c.clone();
    let first = tokio::spawn(async move { a.call(WHOAMI, json!({})).await });
    wait_for_requests(&f, 1).await;
    let b = c.clone();
    let second = tokio::spawn(async move { b.call(WHOAMI, json!({})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.received.lock().unwrap().len(), 1);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    let received = f.received.lock().unwrap();
    assert_eq!(received.len(), 3);
    assert_eq!(received.iter().filter(|r| r.0 == VERSION).count(), 1);
}

#[test]
fn region_config_defaults_and_reserved_cn_fail_closed() {
    use crate::region::{Platform, Region};
    let mut cfg = config();
    assert_eq!(cfg.region, Region::Jp);
    assert_eq!(cfg.platform(), Platform::Ios);
    cfg.region = Region::En;
    cfg.endpoint = "https://l14-prod-va-all-gs-sirius.bilibiligame.net".into();
    cfg.default_cdn_root = "https://cdn.example/prod/en_fixture".into();
    cfg.cdn_credential_env =
        BTreeMap::from([(cfg.default_cdn_root.clone(), "UNSET_EN_CDN".into())]);
    assert_eq!(cfg.platform(), Platform::Android);
    assert!(cfg.validate().is_ok());
    assert_eq!(
        cfg.protocol_path(),
        crate::config::default_global_protocol_directory()
    );
    cfg.region = Region::Cn;
    assert!(matches!(cfg.validate(), Err(AppError::Config(_))));
    assert!(yaml_serde::from_str::<crate::region::Region>("global").is_err());
    for bad in [
        "https://cdn.example/prod/../en",
        "https://cdn.example/prod/%2e%2e/en",
        "https://cdn.example/prod/en?token=x",
        "https://cdn.example/prod/en/",
        "https://cdn.example/a\\b",
    ] {
        assert!(!crate::config::cdn_root(bad), "{bad}");
    }
}
#[test]
fn global_1_0_3_fields_decode_natively_and_dynamically() {
    let loaded =
        crate::protocol::ProtocolBundle::load(&crate::config::default_global_protocol_directory())
            .unwrap();
    assert_eq!(loaded.status.version, "1.0.3");
    assert_eq!(loaded.status.family, "global");
    assert_eq!(loaded.status.codec, "native");
    let dynamic = crate::protocol::ProtocolBundle {
        pool: loaded.pool.clone(),
        status: crate::protocol::ProtocolStatus {
            codec: "dynamic",
            ..loaded.status.clone()
        },
    };
    // 1.0.1 stays loadable for a restart-based rollback; it has its own fingerprint, so it runs
    // with dynamic codecs and drops the 1.0.3 fields.
    let rollback =
        crate::protocol::ProtocolBundle::load(std::path::Path::new("protocol/global/1.0.1"))
            .unwrap();
    assert_eq!(rollback.status.version, "1.0.1");
    assert_eq!(rollback.status.family, "global");
    assert_eq!(rollback.status.codec, "dynamic");
    let cases = [
        (
            crate::routes::ANNOUNCEMENT,
            json!({"announcement":{"title":"t","platform":"ANNOUNCEMENT_PLATFORM_ANDROID"}}),
            "/announcement/platform",
            json!("ANNOUNCEMENT_PLATFORM_ANDROID"),
        ),
        (
            crate::routes::PLAYER_DATA,
            json!({"playerData":{"characterCurrentCostumes":[{"characterId":"7","costumeTarget":2,"costumeGroupId":"9"}],
                "characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]},
                "notification":{"characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]}}),
            "/playerData/characterCurrentCostumes/0/costumeGroupId",
            json!("9"),
        ),
    ];
    for (route, value, pointer, expected) in cases {
        let method = crate::protocol::method(&loaded.pool, route).unwrap();
        let bytes = DynamicMessage::deserialize(method.output(), value)
            .unwrap()
            .encode_to_vec();
        let native = loaded.decode(route, &bytes).unwrap();
        assert_eq!(native.pointer(pointer), Some(&expected), "{route}");
        assert_eq!(native, dynamic.decode(route, &bytes).unwrap(), "{route}");
        let old = rollback.decode(route, &bytes).unwrap();
        assert_eq!(old.pointer(pointer), None, "{route}");
    }
}
#[test]
fn global_native_codec_and_protocol_family_are_independent() {
    let bundle =
        crate::protocol::ProtocolBundle::load(&crate::config::default_global_protocol_directory())
            .unwrap();
    assert_eq!(bundle.status.codec, "native");
    assert_eq!(bundle.status.family, "global");
    assert_ne!(bundle.status.sha256, crate::native::SHA256);
    let wire = vec![0x0a, 1, b'm', 0x12, 1, b'r'];
    assert_eq!(
        bundle.decode(VERSION, &wire).unwrap(),
        json!({"version":"m","resourceVersion":"r"})
    );
    // The client's descriptor names ServerInfo field 8 `areaID`; the proxy publishes `areaId`.
    let servers = json!({"servers":[{"name":"EN Region","areaID":"3","cdnRoot":"https://cdn.example/prod/en_fixture","apiServerRoot":"https://api.example"}]});
    let method = crate::protocol::method(&bundle.pool, crate::routes::SERVER_LIST).unwrap();
    let bytes = DynamicMessage::deserialize(method.output(), servers.clone())
        .unwrap()
        .encode_to_vec();
    let mut decoded = bundle.decode(crate::routes::SERVER_LIST, &bytes).unwrap();
    assert_eq!(decoded, servers);
    crate::protocol::normalize_servers(&bundle.pool, &mut decoded);
    assert_eq!(
        decoded,
        json!({"servers":[{"name":"EN Region","areaId":"3","cdnRoot":"https://cdn.example/prod/en_fixture","apiServerRoot":"https://api.example"}]})
    );
    assert_eq!(
        crate::protocol::server_area_json_name(&bundle.pool).as_deref(),
        Some("areaID")
    );
    assert!(bundle
        .encode(crate::routes::SERVER_LIST, json!({}))
        .unwrap()
        .is_empty());
    let mut cfg = config();
    cfg.region = crate::region::Region::En;
    cfg.endpoint = "https://api.example".into();
    cfg.default_cdn_root = "https://cdn.example".into();
    cfg.cdn_credential_env =
        BTreeMap::from([(cfg.default_cdn_root.clone(), "UNSET_GLOBAL_CDN".into())]);
    cfg.protocol_directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("protocol/sirius/1.0.3");
    assert!(matches!(
        GameClient::new(cfg),
        Err(AppError::ProtocolDefinition)
    ));
}
#[tokio::test]
async fn global_sends_android_headers_and_needs_an_account_for_player_routes() {
    let mut reply = Reply::version();
    reply.bytes = framed(vec![0x0a, 1, b'm', 0x12, 1, b'r']);
    let f = fixture(vec![reply]).await;
    let mut cfg = config();
    cfg.region = crate::region::Region::En;
    cfg.client_version = "1.0.1".into();
    cfg.endpoint = f.url.clone();
    let c = GameClient::for_test(cfg);
    assert!(matches!(
        c.call(crate::routes::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::AccountUnavailable)
    ));
    assert!(f.received.lock().unwrap().is_empty());
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["resourceVersion"],
        "r"
    );
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[0].1["x-platform"], "android");
    assert_eq!(seen[0].1["x-client-version"], "1.0.1");
    assert!(!seen[0].1.contains_key("x-player-credential"));
}
#[test]
fn resource_selector_uses_requested_platform_and_never_substitutes_ios() {
    use crate::region::Platform;
    let raw = r#"{"version":"r1","iOS":"ios-hash","Android":"android-hash"}"#;
    assert_eq!(
        resources::select_platform(raw, "1.0.1", Platform::Android).unwrap(),
        ("r1".into(), "android-hash".into())
    );
    assert!(resources::select_platform(
        r#"{"version":"r1","iOS":"ios-hash"}"#,
        "1.0.1",
        Platform::Android
    )
    .is_err());
    assert!(resources::select_platform("unknown", "1.0.1", Platform::Android).is_err());
}

#[test]
fn known_region_endpoints_cannot_be_relabelled() {
    use crate::region::Region;
    for (host, path, region) in [
        ("api.bang-dream-on.jp", "/", Region::Jp),
        (
            "l14-prod-hk-all-gs-sirius.gamerfusiontech.com",
            "/",
            Region::Hk,
        ),
        (
            "l14-prod-va-all-gs-sirius.bilibiligame.net",
            "/",
            Region::En,
        ),
        (
            "l14-prod-kr-all-gs-sirius.bilibiligame.net",
            "/",
            Region::Kr,
        ),
        (
            "l14-prod-sg-patch-sirius.bilibiligame.net",
            "/prod/en_fixture",
            Region::En,
        ),
        (
            "l14-prod-sg-patch-sirius.bilibiligame.net",
            "/prod/kr_fixture",
            Region::Kr,
        ),
    ] {
        for candidate in [Region::Jp, Region::Hk, Region::En, Region::Kr, Region::Cn] {
            assert_eq!(
                candidate.matches_known_service(host, path),
                candidate == region
            );
        }
    }
    let mut cfg = config();
    cfg.region = Region::Hk;
    assert!(matches!(cfg.validate(), Err(AppError::Config(_))));
}
#[tokio::test]
async fn global_hot_reload_preserves_family_and_returns_to_native_on_restore() {
    let temp = tempfile::tempdir().unwrap();
    let source = crate::config::default_global_protocol_directory();
    let source = source.as_path();
    copy_tree(source, temp.path());
    let mut cfg = config();
    cfg.region = crate::region::Region::En;
    cfg.protocol_directory = temp.path().into();
    let c = GameClient::for_test(cfg);
    let original = c.protocol_status().unwrap();
    assert_eq!(original.codec, "native");
    edit_version_proto(
        temp.path(),
        "string resource_version = 2;",
        "string resource_version = 2; string fixture_field = 99;",
    );
    let changed = c.reload_protocol().await.unwrap();
    assert_eq!(changed.codec, "dynamic");
    assert_eq!(changed.family, "global");
    std::fs::write(
        temp.path().join("bundle.json"),
        r#"{"version":"1.0.3","family":"jp"}"#,
    )
    .unwrap();
    assert!(c.reload_protocol().await.is_err());
    assert_eq!(c.protocol_status().unwrap().sha256, changed.sha256);
    std::fs::copy(source.join("bundle.json"), temp.path().join("bundle.json")).unwrap();
    std::fs::copy(
        source.join("proto/app/masterdata/masterdata_service.proto"),
        temp.path()
            .join("proto/app/masterdata/masterdata_service.proto"),
    )
    .unwrap();
    // Removing a field after activation is intentionally incompatible: restart restores native.
    assert!(c.reload_protocol().await.is_err());
    let restored = crate::protocol::ProtocolBundle::load(temp.path()).unwrap();
    assert_eq!(restored.status.codec, "native");
    assert_eq!(restored.status.sha256, original.sha256);
}

fn regional_config(region: crate::region::Region) -> Config {
    let mut c = config();
    c.listen = None;
    c.region = region;
    if region != crate::region::Region::Jp {
        c.endpoint = "https://api.example".into();
        c.default_cdn_root = "https://cdn.example".into();
        c.cdn_credential_env =
            BTreeMap::from([("https://cdn.example".into(), "UNSET_FIXTURE_CDN".into())]);
        c.client_version = "1.0.1".into();
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    c.api_token_env = format!("SIRIUS_TEST_API_{id}");
    c.internal_token_env = format!("SIRIUS_TEST_INTERNAL_{id}");
    std::env::set_var(&c.api_token_env, format!("public-{}", region.name()));
    std::env::set_var(&c.internal_token_env, format!("internal-{}", region.name()));
    c
}

#[test]
fn deployment_rejects_ambiguous_region_and_token_scope() {
    use crate::{
        deployment::{DeploymentConfig, MultiConfig},
        region::Region,
    };
    let mut m = MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        regions: BTreeMap::new(),
    };
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.insert("en".into(), regional_config(Region::Jp));
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.clear();
    m.regions.insert("cn".into(), regional_config(Region::Cn));
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.clear();
    let jp = regional_config(Region::Jp);
    let en = regional_config(Region::En);
    // Even across regions, an external bearer cannot gain internal privileges.
    std::env::set_var(&en.internal_token_env, "public-jp");
    m.regions.insert("jp".into(), jp);
    m.regions.insert("en".into(), en);
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .prepare()
        .is_err());
    m.regions.get_mut("jp").unwrap().access_log = Some(Default::default());
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.get_mut("jp").unwrap().access_log = None;
    m.regions.get_mut("jp").unwrap().listen = Some(m.listen);
    assert!(DeploymentConfig::Multi(Box::new(m)).validate().is_err());
    assert!(DeploymentConfig::parse(
        "listen: 127.0.0.1:9999\nregions: {}\nendpoint: https://example.com"
    )
    .is_err());
    let single =
        DeploymentConfig::parse(include_str!("../sirius-api-config.example.yaml")).unwrap();
    assert_eq!(single.single().unwrap().region, Region::Jp);
}

#[tokio::test]
async fn regional_routes_isolate_authorization_protocol_reload_and_capabilities() {
    use crate::{
        deployment::{DeploymentConfig, MultiConfig},
        region::Region,
    };
    let bundle = copy_protocol_bundle();
    let dispatch_state = tempfile::tempdir().unwrap();
    let mut configs = BTreeMap::new();
    for region in [Region::Jp, Region::Hk, Region::En, Region::Kr] {
        let mut c = regional_config(region);
        if region == Region::Jp {
            c.protocol_directory = bundle.path().into();
            let token_env = format!("SIRIUS_DISPATCH_TEST_{}", uuid::Uuid::new_v4().simple());
            std::env::set_var(&token_env, "dispatch-only-token");
            c.asset_dispatch = Some(crate::asset_dispatch::Config {
                state_directory: dispatch_state.path().join("jp"),
                interval_seconds: 10,
                request_timeout_ms: 1000,
                history_capacity: 10,
                targets: vec![crate::asset_dispatch::Target {
                    user_agent: None,
                    origin: "http://127.0.0.1:9".into(),
                    token_env,
                    allow_http: true,
                    profile: "full".into(),
                    profile_revision: "1".into(),
                    require_full_catalog: true,
                    require_full_export: true,
                    require_publication: false,
                }],
            });
        }
        configs.insert(region.name().into(), c);
    }
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        regions: configs,
    }));
    assert!(deployment.single().is_err());
    // Keep the prepared (not yet running) dispatch worker alive: its status is `pending`.
    let prepared = deployment.prepare().unwrap();
    let app = prepared.router.clone();
    async fn request(app: &axum::Router, path: &str, token: &str, method: &str) -> (u16, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    let (status, health) = request(&app, "/health", "", "GET").await;
    assert_eq!(status, 200);
    assert_eq!(health["service"], "sirius-api-proxy");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    let (_, again) = request(&app, "/health", "", "GET").await;
    assert!(again["uptime_secs"].as_u64().unwrap() >= health["uptime_secs"].as_u64().unwrap());
    for region in [Region::Jp, Region::Hk, Region::En, Region::Kr] {
        let n = region.name();
        let (status, body) = request(
            &app,
            &format!("/api/v1/{n}/regions"),
            &format!("public-{n}"),
            "GET",
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["selected"], n);
        for entry in body["regions"].as_array().unwrap() {
            assert_eq!(entry["master_data"], entry["region"] != "cn");
        }
        let (status, body) = request(
            &app,
            &format!("/internal/v1/{n}/protocol"),
            &format!("internal-{n}"),
            "GET",
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["family"], region.family());
        assert_eq!(body["generation"], 1);
        assert_eq!(
            request(
                &app,
                &format!("/internal/v1/{n}/protocol"),
                &format!("public-{n}"),
                "GET"
            )
            .await
            .0,
            401
        );
        if region != Region::Jp {
            assert_eq!(
                request(&app, &format!("/api/v1/{n}/regions"), "public-jp", "GET")
                    .await
                    .0,
                401
            );
            assert_eq!(
                request(
                    &app,
                    &format!("/internal/v1/{n}/protocol"),
                    "internal-jp",
                    "GET"
                )
                .await
                .0,
                401
            );
            assert_eq!(
                request(
                    &app,
                    &format!("/api/v1/{n}/players/by-profile-id/123"),
                    &format!("public-{n}"),
                    "GET"
                )
                .await
                .0,
                // Supported on Global, but this region has no account configured.
                503
            );
        }
    }
    for path in [
        "/api/v1/regions",
        "/api/v1/cn/regions",
        "/api/v1/global/regions",
    ] {
        assert_eq!(request(&app, path, "public-jp", "GET").await.0, 404);
    }
    edit_version_proto(
        bundle.path(),
        "string version = 1;",
        "string version = 1;\n string extra = 2;",
    );
    let (status, body) = request(
        &app,
        "/internal/v1/jp/protocol/reload",
        "internal-jp",
        "POST",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["generation"], 2);
    assert_eq!(body["codec"], "dynamic");
    for region in ["hk", "en", "kr"] {
        let (_, body) = request(
            &app,
            &format!("/internal/v1/{region}/protocol"),
            &format!("internal-{region}"),
            "GET",
        )
        .await;
        assert_eq!(body["generation"], 1);
        assert_eq!(body["codec"], "native");
    }
    let path = "/internal/v1/jp/asset-dispatch/status";
    let (status, body) = request(&app, path, "internal-jp", "GET").await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "pending");
    for token in ["public-jp", "internal-hk"] {
        assert_eq!(request(&app, path, token, "GET").await.0, 401);
    }
    let (status, _) = request(
        &app,
        "/internal/v1/hk/asset-dispatch/status",
        "internal-hk",
        "GET",
    )
    .await;
    assert_eq!(status, 404);
    drop(prepared);
}

fn pool_config() -> Config {
    let mut c = config();
    for name in ["one", "two"] {
        let id = format!("SIRIUS_POOL_{}", uuid::Uuid::new_v4().simple());
        let key = format!("{id}_KEY");
        std::env::set_var(&id, format!("player-{name}"));
        std::env::set_var(&key, format!("secret-{name}"));
        c.accounts.push(crate::accounts::AccountConfig {
            name: name.into(),
            player_id_env: Some(id),
            credential_env: Some(key),
            credentials_file: None,
            global_identity_file: None,
        });
    }
    c
}
fn empty_profile_reply() -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message("app.friend.FindByProfileIDResponse", json!({})));
    reply
}

#[tokio::test]
async fn pool_balances_accounts_and_keeps_each_session_serialized() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        blocked,
        empty_profile_reply(),
        whoami_reply("player-one"),
    ])
    .await;
    let c = client(&f, pool_config());
    c.call(VERSION, json!({})).await.unwrap();
    let a = c.clone();
    let first = tokio::spawn(async move {
        a.call(crate::client::PROFILE, json!({"playerProfileId":"123"}))
            .await
    });
    wait_for_requests(&f, 2).await;
    // A different account can complete while account one is blocked.
    tokio::time::timeout(
        Duration::from_secs(2),
        c.call(crate::client::PROFILE, json!({"playerProfileId":"456"})),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!first.is_finished());
    let a = c.clone();
    let same = tokio::spawn(async move { a.call_account("one", crate::client::WHOAMI).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.received.lock().unwrap().len(), 3);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    same.await.unwrap().unwrap();
    let seen = f.received.lock().unwrap();
    assert!(!seen[0].1.contains_key("x-player-id"));
    assert_eq!(seen[1].1["x-player-id"], "player-one");
    assert_eq!(seen[2].1["x-player-id"], "player-two");
    assert_eq!(seen[3].1["x-player-id"], "player-one");
    let status = c.account_status().unwrap().to_string();
    assert!(!status.contains("player-one"));
    assert!(!status.contains("secret-one"));
}

#[tokio::test]
async fn pool_disables_failed_auth_without_replaying_request_or_changing_private_identity() {
    let mut denied = empty_profile_reply();
    denied.trailers.insert("grpc-status", "16".parse().unwrap());
    let f = fixture(vec![Reply::version(), denied, empty_profile_reply()]).await;
    let c = client(&f, pool_config());
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(16))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2); // no failover retry
    assert_eq!(c.account_status().unwrap()["accounts"][0]["disabled"], true);
    assert!(matches!(
        c.call(crate::client::WHOAMI, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    c.call(crate::client::PROFILE, json!({"playerProfileId":"2"}))
        .await
        .unwrap();
    assert_eq!(f.received.lock().unwrap()[2].1["x-player-id"], "player-two");
    assert!(matches!(
        c.call_account("missing", crate::client::WHOAMI).await,
        Err(AppError::NotFound)
    ));
    let app = api::router(c, "public".into(), "private".into());
    for (path, method, token, expected) in [
        ("/internal/v1/accounts", "GET", "public", 401),
        ("/internal/v1/accounts/reload", "POST", "public", 401),
        (
            "/internal/v1/accounts/one/player-data",
            "GET",
            "public",
            401,
        ),
        ("/internal/v1/accounts", "GET", "private", 200),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

fn write_account_file(path: &std::path::Path, player: &str, key: &str) {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
    use std::io::Write;
    write!(temp, "{}", json!({"player_id":player,"credential":key})).unwrap();
    temp.persist(path).unwrap();
}

#[tokio::test]
async fn pool_reload_drains_active_calls_and_rolls_back_invalid_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("account.json");
    write_account_file(&path, "old-player", "old-key");
    let mut cfg = config();
    cfg.accounts.push(crate::accounts::AccountConfig {
        name: "primary".into(),
        player_id_env: None,
        credential_env: None,
        credentials_file: Some(path.clone()),
        global_identity_file: None,
    });
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut identity = whoami_reply("old-player");
    identity.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        identity,
        whoami_reply("new-player"),
        whoami_reply("new-player"),
    ])
    .await;
    let c = client(&f, cfg);
    let a = c.clone();
    let first = tokio::spawn(async move { a.call_account("primary", crate::client::WHOAMI).await });
    wait_for_requests(&f, 2).await;
    write_account_file(&path, "new-player", "new-key");
    let a = c.clone();
    let reload = tokio::spawn(async move { a.reload_accounts().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!reload.is_finished());
    assert_eq!(c.account_status().unwrap()["generation"], 1);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert_eq!(reload.await.unwrap().unwrap()["generation"], 2);
    c.call_account("primary", crate::client::WHOAMI)
        .await
        .unwrap();
    std::fs::write(&path, "invalid-secret-file").unwrap();
    assert!(c.reload_accounts().await.is_err());
    assert_eq!(c.account_status().unwrap()["generation"], 2);
    c.call_account("primary", crate::client::WHOAMI)
        .await
        .unwrap();
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[1].1["x-player-credential"], "old-key");
    assert_eq!(seen[2].1["x-player-credential"], "new-key");
    assert_eq!(seen[3].1["x-player-credential"], "new-key");
}

#[tokio::test]
async fn pool_timeout_cools_down_and_recovers_without_losing_reservations() {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg.account_pool.failure_threshold = 1;
    cfg.account_pool.cooldown_seconds = 1;
    let mut slow = empty_profile_reply();
    slow.delay = Duration::from_millis(500);
    let f = fixture(vec![Reply::version(), slow, empty_profile_reply()]).await;
    let mut c = client(&f, cfg);
    GameClient::set_test_timeout(&mut c, Duration::from_millis(100));
    c.call(VERSION, json!({})).await.unwrap();
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Timeout)
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["active_calls"], 0);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 1);
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::AccountUnavailable)
    ));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        0
    );
}

#[test]
fn pool_rejects_duplicate_identity_mixed_sources_and_unsafe_credentials_files() {
    let mut cfg = pool_config();
    cfg.player_id_env = Some("legacy".into());
    assert!(cfg.validate().is_err());
    cfg.player_id_env = None;
    cfg.accounts[1].name = "one".into();
    assert!(cfg.validate().is_err());
    cfg.accounts[1].name = "two".into();
    std::env::set_var(
        cfg.accounts[1].player_id_env.as_ref().unwrap(),
        "player-one",
    );
    assert!(crate::accounts::Pool::load(&cfg, 1).is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    write_account_file(&path, "file-player", "file-key");
    cfg.accounts.truncate(1);
    cfg.accounts[0].credentials_file = Some(path.clone());
    assert!(cfg.validate().is_err());
    cfg.accounts[0].player_id_env = None;
    cfg.accounts[0].credential_env = None;
    assert!(crate::accounts::Pool::load(&cfg, 1).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(crate::accounts::Pool::load(&cfg, 1).is_err());
    }
}

#[tokio::test]
async fn pool_bootstrap_failure_and_caller_cancellation_do_not_poison_health() {
    let mut failed_version = Reply::version();
    failed_version
        .trailers
        .insert("grpc-status", "16".parse().unwrap());
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![failed_version, Reply::version(), blocked]).await;
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    let c = client(&f, cfg);
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(16))
    ));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["disabled"],
        false
    );
    let a = c.clone();
    let task = tokio::spawn(async move {
        a.call(crate::client::PROFILE, json!({"playerProfileId":"2"}))
            .await
    });
    wait_for_requests(&f, 3).await;
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        1
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["active_calls"], 0);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    tokio::time::timeout(Duration::from_secs(2), c.reload_accounts())
        .await
        .unwrap()
        .unwrap();
    gate.add_permits(1);
}

fn maintenance_reply(grpc_status: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-status", grpc_status.parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "secret%20must-not-leak".parse().unwrap());
    reply
        .trailers
        .insert("x-sirius-error-code", "UNDER_MAINTENANCE".parse().unwrap());
    reply
}
#[tokio::test]
async fn maintenance_answers_503_with_a_code_and_never_penalizes_accounts() {
    let f = fixture(vec![maintenance_reply("2")]).await;
    let app = api::router(client(&f, config()), "api".into(), "internal".into());
    let r = app
        .oneshot(
            Request::get("/api/v1/announcements")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    let value = body(r).await;
    assert_eq!(
        value,
        json!({"error":"game is under maintenance","code":"maintenance","grpc_status":2})
    );
    assert_eq!(f.received.lock().unwrap().len(), 1);

    // gRPC 14 with the maintenance code does not count toward the cooldown threshold.
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg.account_pool.failure_threshold = 1;
    cfg.account_pool.cooldown_seconds = 60;
    let f = fixture(vec![
        Reply::version(),
        maintenance_reply("14"),
        empty_profile_reply(),
        unavailable_reply(),
    ])
    .await;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Maintenance(14))
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    // Plain gRPC 14 still cools the account down.
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        1
    );
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::AccountUnavailable)
    ));
}
/// A trailers-only JP error with an application code and a grpc-message that must not leak.
fn application_error_reply(grpc_status: &str, code: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-status", grpc_status.parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "secret%20must-not-leak".parse().unwrap());
    if !code.is_empty() {
        reply
            .trailers
            .insert("x-sirius-error-code", code.parse().unwrap());
    }
    reply
}
fn strict_single_account_config() -> Config {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg.account_pool.failure_threshold = 1;
    cfg.account_pool.cooldown_seconds = 60;
    cfg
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
        client(&f, strict_single_account_config()),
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
        c.peer_identity().unwrap(),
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
#[tokio::test]
async fn jp_player_not_found_outside_the_proven_case_is_unchanged() {
    let f = fixture(vec![
        Reply::version(),
        application_error_reply("5", "PLAYER_NOT_FOUND"),
        application_error_reply("2", "PLAYER_NOT_EXISTS"),
        application_error_reply("2", ""),
        application_error_reply("2", "PLAYER_NOT_FOUND"),
        application_error_reply("13", "PLAYER_NOT_FOUND"),
    ])
    .await;
    let c = client(&f, strict_single_account_config());
    c.call(VERSION, json!({})).await.unwrap();
    let profile = || c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}));
    assert!(matches!(profile().await, Err(AppError::Grpc(5))));
    assert!(matches!(profile().await, Err(AppError::Grpc(2))));
    assert!(matches!(profile().await, Err(AppError::Grpc(2))));
    // JP event_deck: the client expects no application code there, so it stays 502.
    assert!(matches!(
        c.call(
            crate::client::EVENT_DECK,
            json!({"eventId":"1","playerId":"player-42"})
        )
        .await,
        Err(AppError::Grpc(2))
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["disabled"], false);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    // Other statuses keep today's account handling.
    assert!(matches!(profile().await, Err(AppError::Grpc(13))));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        1
    );
}
#[test]
fn target_not_found_is_region_route_status_and_code_specific() {
    use crate::client::{target_not_found, EVENT_DECK, PLAYER_DATA, PROFILE, WHOAMI};
    let grpc = |status| Err(AppError::Grpc(status));
    let code = Some("PLAYER_NOT_FOUND");
    for route in [PROFILE, EVENT_DECK] {
        for status in [2, 5, 7] {
            assert!(target_not_found(true, route, &grpc(status), code));
        }
    }
    assert!(target_not_found(false, PROFILE, &grpc(2), code));
    assert!(target_not_found(false, PROFILE, &grpc(7), code));
    for status in [3, 5, 13, 14, 16] {
        assert!(!target_not_found(false, PROFILE, &grpc(status), code));
    }
    assert!(!target_not_found(false, EVENT_DECK, &grpc(2), code));
    for global in [true, false] {
        for route in [PROFILE, EVENT_DECK, WHOAMI, PLAYER_DATA] {
            for response in [
                Err(AppError::Maintenance(2)),
                Err(AppError::Timeout),
                Ok(json!({})),
            ] {
                assert!(!target_not_found(global, route, &response, code));
            }
            for other in [None, Some("PLAYER_NOT_EXISTS")] {
                assert!(!target_not_found(global, route, &grpc(2), other));
            }
        }
        for route in [WHOAMI, PLAYER_DATA] {
            assert!(!target_not_found(global, route, &grpc(2), code));
        }
    }
}
#[test]
fn every_error_has_a_stable_code_and_json_body() {
    use axum::response::IntoResponse;
    let cases = [
        (AppError::NotFound, 404, "not_found"),
        (AppError::InvalidRequest, 400, "invalid_request"),
        (AppError::AccountUnavailable, 503, "account_unavailable"),
        (AppError::UpstreamUnavailable, 503, "upstream_unavailable"),
        (AppError::Maintenance(2), 503, "maintenance"),
        (AppError::Grpc(2), 502, "upstream_grpc"),
        (AppError::Grpc(14), 503, "upstream_grpc"),
        (AppError::Timeout, 504, "upstream_timeout"),
        (AppError::Config("x"), 502, "invalid_configuration"),
    ];
    for (error, status, code) in cases {
        let response = error.into_response();
        assert_eq!(response.status(), status);
        let bytes = futures::executor::block_on(response.into_body().collect())
            .unwrap()
            .to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], code);
        assert!(value["error"].is_string());
        assert_eq!(
            value.get("grpc_status").is_some(),
            code.starts_with("upstream_grpc") || code == "maintenance"
        );
    }
}
#[test]
fn peer_maintenance_round_trips_through_the_observation() {
    let failure: crate::peer::Failure = AppError::Maintenance(2).into();
    assert!(matches!(
        failure,
        crate::peer::Failure::Game { grpc_status: 2 }
    ));
    assert!(matches!(
        crate::node_routing::failure_error(crate::peer::Failure::Game { grpc_status: 2 }, true),
        AppError::Maintenance(2)
    ));
    assert!(matches!(
        crate::node_routing::failure_error(crate::peer::Failure::Game { grpc_status: 2 }, false),
        AppError::Grpc(2)
    ));
}
#[test]
fn node_health_reports_each_transition_once() {
    let config = crate::node_routing::Config {
        failure_threshold: 2,
        ..Default::default()
    };
    assert_eq!(
        crate::node_routing::test_transitions(&config, &[true, true, true, false, true, false]),
        [
            "None",
            "CooldownStarted",
            "ProbeFailed",
            "Recovered",
            "None",
            "None"
        ]
    );
}
#[test]
fn path_health_attributes_streaks_and_admits_one_probe_at_a_time() {
    use crate::{
        accounts::Charge,
        path_health::{Outcome, PathHealth, Transition},
    };
    let policy = crate::accounts::PoolPolicy {
        failure_threshold: 2,
        cooldown_seconds: 60,
    };
    let fault = Outcome::Fault("upstream_timeout");
    let path = PathHealth::new(&policy, true);
    assert_eq!(path.interval(), Duration::from_secs(5));
    // Faults seen by one account alone stay that account's.
    for _ in 0..3 {
        let change = path.record(Some("a"), fault);
        assert_eq!(change.transition, Transition::None);
        assert!(change.attributed.is_none());
    }
    assert_eq!(path.charge(), Charge::Account { streak: Some(1) });
    assert_eq!(path.status()["state"], "closed");
    assert!(path.admit().is_some());
    // A second account attributes the streak to the path, which opens at the threshold.
    let change = path.record(Some("b"), fault);
    assert_eq!(change.transition, Transition::Opened);
    assert_eq!(change.attributed, Some(1));
    assert!(path.attributed(1));
    assert_eq!(path.charge(), Charge::Path);
    assert_eq!(path.status()["state"], "open");
    assert!(path.status()["cooldown_remaining_ms"].as_u64().unwrap() > 4000);
    assert!(path.admit().is_none());
    // Exactly one probe once the interval has passed; its failure restarts the interval.
    path.expire_for_test();
    let probe = path.admit().expect("probe");
    assert!(path.admit().is_none());
    assert_eq!(path.status()["state"], "probing");
    assert_eq!(path.record(None, fault).transition, Transition::ProbeFailed);
    drop(probe);
    assert!(path.admit().is_none());
    // A probe dropped without an outcome releases its slot.
    path.expire_for_test();
    drop(path.admit().expect("probe"));
    let probe = path.admit().expect("probe after release");
    assert_eq!(
        path.record(Some("a"), Outcome::Healthy).transition,
        Transition::Recovered
    );
    drop(probe);
    assert_eq!(
        path.status(),
        json!({"state":"closed","failures":0,"attributed":false,"cooldown_remaining_ms":0})
    );
    assert_eq!(path.charge(), Charge::Account { streak: None });
    // The next streak has a new number; an anonymous fault attributes it at once.
    let change = path.record(None, fault);
    assert_eq!(change.transition, Transition::None);
    assert_eq!(change.attributed, Some(2));
    assert!(!path.attributed(1) && path.attributed(2));
    assert_eq!(path.record(Some("a"), fault).transition, Transition::Opened);
    // A fault while open without a probe only extends the interval.
    assert_eq!(path.record(Some("a"), fault).transition, Transition::None);
    // The SDK path attributes every fault, whatever its source.
    let sdk = PathHealth::new(
        &crate::accounts::PoolPolicy {
            failure_threshold: 2,
            cooldown_seconds: 1,
        },
        false,
    );
    assert_eq!(sdk.interval(), Duration::from_secs(1));
    assert_eq!(sdk.record(Some("a"), fault).attributed, Some(1));
    assert_eq!(sdk.record(Some("a"), fault).transition, Transition::Opened);
}
#[test]
fn account_path_charges_are_withdrawn_only_for_their_streak() {
    use crate::accounts::{Charge, PoolPolicy};
    let policy = PoolPolicy {
        failure_threshold: 2,
        cooldown_seconds: 60,
    };
    let mut pool = crate::accounts::Pool::load(&pool_config(), 1).unwrap();
    let lease = pool.select(Some("one"), false).unwrap();
    let report = |error: AppError, charge: Charge| {
        lease.report(&Err(error), None, &policy, None, charge);
    };
    let one = |pool: &crate::accounts::Pool| {
        let status = serde_json::to_value(pool.status()).unwrap()[0].clone();
        (
            status["consecutive_failures"].as_u64().unwrap(),
            status["cooldown_remaining_seconds"].as_u64().unwrap() > 0,
            status["disabled"].as_bool().unwrap(),
        )
    };
    // gRPC 13 is always the account's; the timeout belongs to path streak 1.
    report(AppError::Grpc(13), Charge::Account { streak: Some(1) });
    report(AppError::Timeout, Charge::Account { streak: Some(1) });
    assert_eq!(one(&pool), (2, true, false));
    pool.revoke_path_failures(2, &policy);
    assert_eq!(one(&pool), (2, true, false));
    pool.revoke_path_failures(1, &policy);
    assert_eq!(one(&pool), (1, false, false));
    assert!(lease.account.available());
    // Nothing is charged while the path pays; charges outside a streak are never withdrawn.
    report(AppError::Transport, Charge::Path);
    assert_eq!(one(&pool), (1, false, false));
    report(AppError::Protocol, Charge::Account { streak: None });
    pool.revoke_path_failures(1, &policy);
    assert_eq!(one(&pool), (2, true, false));
    // Signal cooldowns and disabling are never lifted.
    lease.report(&Ok(json!({})), None, &policy, None, Charge::Path);
    assert_eq!(one(&pool), (0, false, false));
    lease
        .account
        .cool_down(std::time::Instant::now() + Duration::from_secs(60));
    report(AppError::Grpc(14), Charge::Account { streak: Some(3) });
    pool.revoke_path_failures(3, &policy);
    assert_eq!(one(&pool), (0, true, false));
    report(AppError::Grpc(16), Charge::Account { streak: Some(3) });
    report(AppError::Timeout, Charge::Account { streak: Some(3) });
    pool.revoke_path_failures(3, &policy);
    assert_eq!(one(&pool), (1, true, true));
}
/// An application log file subscriber made the thread default for the returned guard.
fn capture_application_log(
    path: &std::path::Path,
) -> (
    tracing::subscriber::DefaultGuard,
    tracing_appender::non_blocking::WorkerGuard,
    tracing::Dispatch,
) {
    let config = crate::application_log::Config {
        level: crate::application_log::Level::Info,
        format: crate::access_log::Format::Json,
        output: crate::access_log::Output::File {
            path: path.to_path_buf(),
            rotation: crate::access_log::Rotation::Never,
            max_files: 1,
        },
        queue_capacity: 128,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    // A second live dispatcher keeps callsite interest from being cached by parallel tests.
    let second = tracing::Dispatch::new(tracing_subscriber::registry());
    (tracing::subscriber::set_default(subscriber), guard, second)
}
#[tokio::test]
async fn path_faults_from_two_accounts_open_the_path_and_leave_accounts_healthy() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("application.log");
    let (default, guard, second) = capture_application_log(&log);
    let mut cfg = pool_config();
    cfg.account_pool.failure_threshold = 2;
    cfg.account_pool.cooldown_seconds = 1;
    let mut slow = empty_profile_reply();
    slow.delay = Duration::from_millis(500);
    let f = fixture(vec![
        Reply::version(),
        slow.clone(),
        slow,
        empty_profile_reply(),
    ])
    .await;
    let mut c = client(&f, cfg);
    GameClient::set_test_timeout(&mut c, Duration::from_millis(100));
    c.call(VERSION, json!({})).await.unwrap();
    let profile = || c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}));
    assert!(matches!(profile().await, Err(AppError::Timeout)));
    // A single account's timeout is still charged to it.
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 1);
    assert_eq!(status["path"]["state"], "closed");
    assert_eq!(status["path"]["attributed"], false);
    assert!(matches!(profile().await, Err(AppError::Timeout)));
    // The second account's timeout makes it the path's: both accounts stay healthy.
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["consecutive_failures"], 0);
        assert_eq!(account["cooldown_remaining_seconds"], 0);
    }
    assert_eq!(status["path"]["state"], "open");
    assert_eq!(status["path"]["failures"], 2);
    assert_eq!(status["path"]["attributed"], true);
    assert!(status.get("sdk_path").is_none());
    // New calls are refused before any upstream contact.
    assert!(matches!(
        profile().await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
    let app = api::router(c.clone(), "api".into(), "internal".into());
    let get = |path: &'static str, token: &'static str| {
        app.clone().oneshot(
            Request::get(path)
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    let response = get("/api/v1/system", "api").await.unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(
        body(response).await,
        json!({"error":"game upstream is temporarily unreachable","code":"upstream_unavailable"})
    );
    let response = get("/internal/v1/accounts", "internal").await.unwrap();
    assert_eq!(response.status(), 200);
    let accounts = body(response).await;
    let path = accounts["path"].as_object().unwrap();
    assert_eq!(
        path.keys().collect::<Vec<_>>(),
        ["attributed", "cooldown_remaining_ms", "failures", "state"]
    );
    assert!(!accounts.to_string().contains("player-"));
    assert!(!accounts.to_string().contains("secret-"));
    assert_eq!(f.received.lock().unwrap().len(), 3);
    // After the probe interval one call goes out; its answer closes the path.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    profile().await.unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 4);
    assert_eq!(c.account_status().unwrap()["path"]["state"], "closed");
    drop((default, second));
    drop(guard);
    let text = std::fs::read_to_string(&log).unwrap();
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let opened = rows
        .iter()
        .find(|row| row["fields"]["event"] == "upstream_path_opened")
        .expect("opened event");
    assert_eq!(opened["level"], "WARN");
    assert_eq!(opened["fields"]["region"], "jp");
    assert_eq!(opened["fields"]["error_code"], "upstream_timeout");
    assert_eq!(opened["fields"]["cooldown_ms"], 1000);
    assert!(rows
        .iter()
        .any(|row| row["fields"]["event"] == "upstream_path_recovered"));
    assert!(!text.contains("\"one\"") && !text.contains("\"two\""));
    assert!(!text.contains("player-") && !text.contains("secret-"));
}
fn grpc_reply(status: &str) -> Reply {
    let mut reply = empty_profile_reply();
    reply
        .trailers
        .insert("grpc-status", status.parse().unwrap());
    reply
}
fn protocol_failure_reply() -> Reply {
    let mut reply = Reply::version();
    reply.http_status = 502;
    reply
}
#[tokio::test]
async fn single_account_path_faults_cool_only_that_account() {
    let mut cfg = pool_config();
    cfg.account_pool.cooldown_seconds = 60;
    let f = fixture(vec![
        Reply::version(),
        grpc_reply("14"),
        empty_profile_reply(),
        grpc_reply("14"),
    ])
    .await;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    for expected in [Err(AppError::Grpc(14)), Ok(()), Err(AppError::Grpc(14))] {
        let result = c
            .call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await
            .map(|_| ());
        assert_eq!(format!("{result:?}"), format!("{expected:?}"));
    }
    let status = c.account_status().unwrap();
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[1].1["x-player-id"], "player-one");
    assert_eq!(seen[2].1["x-player-id"], "player-two");
    assert_eq!(seen[3].1["x-player-id"], "player-one");
    assert_eq!(status["accounts"][0]["consecutive_failures"], 2);
    assert!(
        status["accounts"][0]["cooldown_remaining_seconds"]
            .as_u64()
            .unwrap()
            > 50
    );
    assert_eq!(status["accounts"][1]["consecutive_failures"], 0);
    assert_eq!(status["path"]["state"], "closed");
    assert_eq!(status["path"]["failures"], 1);
}
#[tokio::test]
async fn grpc_8_and_13_stay_account_faults_and_never_open_the_path() {
    let mut cfg = pool_config();
    cfg.account_pool.failure_threshold = 1;
    let f = fixture(vec![Reply::version(), grpc_reply("13"), grpc_reply("8")]).await;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    for status in [13, 8] {
        let result = c
            .call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await;
        assert!(matches!(result, Err(AppError::Grpc(s)) if s == status));
    }
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["consecutive_failures"], 1);
        assert!(account["cooldown_remaining_seconds"].as_u64().unwrap() > 0);
    }
    assert_eq!(status["path"]["state"], "closed");
    assert_eq!(status["path"]["failures"], 0);
}
#[tokio::test]
async fn anonymous_path_faults_open_the_path_without_touching_accounts() {
    let f = fixture(vec![protocol_failure_reply(), protocol_failure_reply()]).await;
    let c = client(&f, pool_config());
    for _ in 0..2 {
        assert!(matches!(
            c.call(VERSION, json!({})).await,
            Err(AppError::Protocol)
        ));
    }
    let status = c.account_status().unwrap();
    assert_eq!(status["path"]["state"], "open");
    // The bootstrap Version of an authenticated call is refused before contact.
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["consecutive_failures"], 0);
        assert_eq!(account["active_calls"], 0);
    }
}
#[tokio::test]
async fn application_codes_on_grpc_14_are_answers_not_path_faults() {
    let f = fixture(vec![
        unavailable_reply(),
        unavailable_reply().header("x-sirius-error-code", "AEGIS_SERVER_FULL"),
        unavailable_reply(),
        maintenance_reply("14"),
    ])
    .await;
    let c = client(&f, config());
    let path = || c.account_status().unwrap()["path"].clone();
    assert!(c.call(VERSION, json!({})).await.is_err());
    assert_eq!(path()["failures"], 1);
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(path()["failures"], 0);
    assert!(c.call(VERSION, json!({})).await.is_err());
    assert_eq!(path()["failures"], 1);
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Maintenance(14))
    ));
    assert_eq!(path()["failures"], 0);
    assert_eq!(path()["state"], "closed");
}
#[tokio::test]
async fn cancelled_calls_and_queue_timeouts_record_no_path_fault() {
    // A probe cancelled before its deadline records nothing and releases the probe slot.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = Reply::version();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        protocol_failure_reply(),
        protocol_failure_reply(),
        blocked,
        Reply::version(),
    ])
    .await;
    let c = client(&f, config());
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    c.test_path(false).expire_for_test();
    let a = c.clone();
    let probe = tokio::spawn(async move { a.call(VERSION, json!({})).await });
    wait_for_requests(&f, 3).await;
    assert_eq!(c.account_status().unwrap()["path"]["state"], "probing");
    probe.abort();
    assert!(probe.await.unwrap_err().is_cancelled());
    let path = c.account_status().unwrap()["path"].clone();
    assert_eq!(
        (path["state"].as_str(), path["failures"].as_u64()),
        (Some("open"), Some(2))
    );
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(c.account_status().unwrap()["path"]["state"], "closed");
    gate.add_permits(1);

    // A call that waits for the account's session lock until its (routed) deadline never
    // reached the upstream: it is not a path fault.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![Reply::version(), blocked]).await;
    let mut cfg = account_config();
    cfg.node_routing = Some(crate::node_routing::Config {
        timeout_ms: 200,
        ..Default::default()
    });
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    let a = c.clone();
    let first = tokio::spawn(async move {
        a.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await
    });
    wait_for_requests(&f, 2).await;
    assert!(matches!(
        c.public_call(crate::peer::Operation::Profile { profile_id: 2 })
            .await,
        Err(AppError::Timeout)
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["path"]["failures"], 0);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 2);
}
#[tokio::test]
async fn cache_hits_are_served_while_the_path_is_open() {
    let f = fixture(vec![
        announcements_reply(),
        protocol_failure_reply(),
        protocol_failure_reply(),
    ])
    .await;
    let mut cfg = config();
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    let cached = c
        .call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    assert_eq!(c.account_status().unwrap()["path"]["state"], "open");
    assert_eq!(
        c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await
            .unwrap(),
        cached
    );
    assert!(matches!(
        c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":1}))
            .await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
}
#[tokio::test]
async fn open_path_answers_peers_unavailable_before_dispatch_and_routing_fails_over() {
    assert!(matches!(
        crate::peer::Failure::from(AppError::UpstreamUnavailable),
        crate::peer::Failure::UnavailableBeforeDispatch {}
    ));
    let f = fixture(vec![protocol_failure_reply(), protocol_failure_reply()]).await;
    let c = client(&f, config());
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    let sha = c.protocol_status().unwrap().sha256;
    assert!(matches!(
        c.call_peer(VERSION, json!({}), &sha).await,
        Err(AppError::PeerAccountUnavailable)
    ));
    let app = crate::peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(c.peer_identity().unwrap(), json!({"type":"version"}));
    let reply = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        reply["outcome"],
        json!({"status":"failure","kind":{"type":"unavailable_before_dispatch"}})
    );
    assert_eq!(f.received.lock().unwrap().len(), 2);

    // A router whose local path is open fails an authenticated read over to the remote.
    let upstream = fixture(vec![Reply::version(), empty_profile_reply()]).await;
    let remote = client(&upstream, account_config());
    let (url, server) = peer_http_server(crate::peer::router(
        remote,
        "/internal/v1/peer",
        "node-secret".into(),
    ))
    .await;
    let local = fixture(vec![protocol_failure_reply(), protocol_failure_reply()]).await;
    let mut cfg = account_config();
    cfg.node_routing = Some(crate::node_routing::Config {
        targets: vec![routing_target("remote", url, 10)],
        ..Default::default()
    });
    let front = client(&local, cfg);
    for _ in 0..2 {
        assert!(front.call(VERSION, json!({})).await.is_err());
    }
    assert!(front
        .public_call(crate::peer::Operation::Profile { profile_id: 1 })
        .await
        .is_ok());
    assert_eq!(local.received.lock().unwrap().len(), 2);
    assert_eq!(upstream.received.lock().unwrap().len(), 2);
    assert_eq!(
        front.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        0
    );
    server.abort();
}
#[tokio::test]
async fn framework_client_errors_are_json_without_echoing_input() {
    let f = fixture(vec![]).await;
    let app = crate::error::json_client_errors(api::router(
        client(&f, config()),
        "api".into(),
        "internal".into(),
    ));
    let send = |request: Request<axum::body::Body>| app.clone().oneshot(request);
    let r = send(
        Request::get("/api/v1/no-such-route")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(
        body(r).await,
        json!({"error":"not found","code":"not_found"})
    );
    let r = send(
        Request::post("/api/v1/system")
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 405);
    assert!(r.headers().contains_key("allow"));
    assert_eq!(body(r).await["code"], "method_not_allowed");
    let r = send(
        Request::get("/api/v1/announcements?tab=secret-echo")
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 400);
    let value = body(r).await;
    assert_eq!(
        value,
        json!({"error":"invalid request","code":"invalid_request"})
    );
    // Handler errors are already JSON and pass through unchanged.
    let r = send(
        Request::get("/api/v1/system")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 401);
    assert_eq!(body(r).await["code"], "unauthorized");
}
fn announcements_reply() -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message("app.announcement.GetListResponse", json!({})));
    reply
}
fn unavailable_reply() -> Reply {
    let mut reply = Reply::version();
    reply.trailers.insert("grpc-status", "14".parse().unwrap());
    reply
}
#[tokio::test]
async fn anonymous_retry_policy_is_bounded_and_preserves_one_deadline() {
    let f = fixture(vec![
        unavailable_reply(),
        unavailable_reply(),
        Reply::version(),
    ])
    .await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 3;
    cfg.upstream.retry_delay_ms = 20;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    {
        let seen = f.received.lock().unwrap();
        assert_eq!(seen.len(), 3);
        let budgets: Vec<u64> = seen
            .iter()
            .map(|r| {
                r.1["grpc-timeout"]
                    .to_str()
                    .unwrap()
                    .strip_suffix('m')
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect();
        assert!(budgets[0] <= 20_000 && budgets[0] > budgets[1] && budgets[1] > budgets[2]);
        assert!(seen
            .iter()
            .all(|r| !r.1.contains_key("x-player-credential")));
        assert_ne!(seen[0].1["x-request-id"], seen[1].1["x-request-id"]);
    }
    let f = fixture(vec![unavailable_reply(), unavailable_reply()]).await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 2;
    cfg.upstream.retry_delay_ms = 1;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
    let f = fixture(vec![unavailable_reply()]).await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 5;
    cfg.upstream.retry_delay_ms = 1000;
    cfg.upstream.timeout_ms = 100;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn retry_policy_never_replays_maintenance_or_authenticated_calls() {
    let f = fixture(vec![
        unavailable_reply().header("x-sirius-error-code", "UNDER_MAINTENANCE")
    ])
    .await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 5;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Maintenance(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 1);
    let f = fixture(vec![Reply::version(), unavailable_reply()]).await;
    let mut cfg = account_config();
    cfg.upstream.anonymous_attempts = 5;
    assert!(matches!(
        client(&f, cfg)
            .call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn inflight_limit_queues_calls_inside_their_deadline_and_returns_permits() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut first_reply = Reply::version();
    first_reply.gate = Some(gate.clone());
    // A different key: identical concurrent Version calls would share one execution instead.
    let mut slow = announcements_reply();
    slow.delay = Duration::from_millis(400);
    let f = fixture(vec![first_reply, slow, Reply::version()]).await;
    let mut cfg = config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 300;
    let c = client(&f, cfg);
    let a = c.clone();
    let first = tokio::spawn(async move { a.call(VERSION, json!({})).await });
    wait_for_requests(&f, 1).await;
    let a = c.clone();
    let second = tokio::spawn(async move {
        a.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.received.lock().unwrap().len(), 1);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert!(matches!(second.await.unwrap(), Err(AppError::Timeout)));
    let budget: u64 = f.received.lock().unwrap()[1].1["grpc-timeout"]
        .to_str()
        .unwrap()
        .strip_suffix('m')
        .unwrap()
        .parse()
        .unwrap();
    assert!(budget < 250); // queue time was not reset before sending
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn single_flight_shares_one_execution_and_its_errors() {
    use crate::single_flight::SingleFlight;
    use std::sync::atomic::{AtomicUsize, Ordering};
    for outcome in [Ok(7), Err(AppError::Grpc(14))] {
        let flight = Arc::new(SingleFlight::<Result<u32, AppError>>::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let tasks = (0..20)
            .map(|_| {
                let (flight, runs, gate) = (flight.clone(), runs.clone(), gate.clone());
                let outcome = outcome.clone();
                tokio::spawn(async move {
                    flight
                        .run([1; 32], deadline, Err(AppError::Timeout), || async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            gate.acquire().await.unwrap().forget();
                            outcome
                        })
                        .await
                })
            })
            .collect::<Vec<_>>();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(flight.len(), 1);
        gate.add_permits(1);
        for task in tasks {
            match (task.await.unwrap(), &outcome) {
                (Ok(value), Ok(expected)) => assert_eq!(value, *expected),
                (Err(AppError::Grpc(14)), Err(_)) => {}
                (other, _) => panic!("unexpected outcome {other:?}"),
            }
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(flight.len(), 0);
    }
}

#[tokio::test]
async fn single_flight_hands_over_on_cancellation_and_bounds_joined_waits() {
    use crate::single_flight::SingleFlight;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let flight = Arc::new(SingleFlight::<Result<u32, AppError>>::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let spawn = |gate: Option<Arc<tokio::sync::Semaphore>>, value: u32| {
        let (flight, runs) = (flight.clone(), runs.clone());
        tokio::spawn(async move {
            flight
                .run([2; 32], deadline, Err(AppError::Timeout), || async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    if let Some(gate) = gate {
                        gate.acquire().await.unwrap().forget();
                    }
                    Ok(value)
                })
                .await
        })
    };
    let wait_runs = |count: usize| {
        let runs = runs.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(2), async {
                while runs.load(Ordering::SeqCst) < count {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap()
        }
    };
    let never = Arc::new(tokio::sync::Semaphore::new(0));
    let leader = spawn(Some(never.clone()), 1);
    wait_runs(1).await;
    let follower_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let follower = spawn(Some(follower_gate.clone()), 2);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    leader.abort();
    assert!(leader.await.unwrap_err().is_cancelled());
    // One joined caller runs its own call; it is not registered, so a newcomer starts afresh.
    wait_runs(2).await;
    assert_eq!(flight.len(), 0);
    assert_eq!(spawn(None, 3).await.unwrap().unwrap(), 3);
    follower_gate.add_permits(1);
    assert_eq!(follower.await.unwrap().unwrap(), 2);
    assert_eq!(runs.load(Ordering::SeqCst), 3);
    assert_eq!(flight.len(), 0);

    // A joined caller stops at its own deadline; the running call still completes.
    let flight = SingleFlight::<Result<u32, AppError>>::new();
    let leader = flight.run(
        [3; 32],
        tokio::time::Instant::now() + Duration::from_secs(5),
        Err(AppError::Timeout),
        || async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(1)
        },
    );
    let started = tokio::time::Instant::now();
    let follower = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        flight
            .run(
                [3; 32],
                started + Duration::from_millis(60),
                Err(AppError::Timeout),
                || async { Ok(2) },
            )
            .await
    };
    let (leader, follower) = tokio::join!(leader, follower);
    assert_eq!(leader.unwrap(), 1);
    assert!(matches!(follower, Err(AppError::Timeout)));
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(flight.len(), 0);
    // A completed outcome is never handed to a later caller.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let fetch = |value| move || async move { Ok(value) };
    assert_eq!(
        flight
            .run([3; 32], deadline, Err(AppError::Timeout), fetch(4))
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        flight
            .run([3; 32], deadline, Err(AppError::Timeout), fetch(5))
            .await
            .unwrap(),
        5
    );
}

#[tokio::test]
async fn identical_anonymous_reads_share_one_rpc_without_response_cache() {
    // Success and failure are both shared; the cache is disabled (the default).
    for failed in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut reply = if failed {
            unavailable_reply()
        } else {
            Reply::version()
        };
        reply.gate = Some(gate.clone());
        let f = fixture(vec![reply]).await;
        let cfg = config();
        assert!(matches!(
            cfg.response_cache,
            crate::response_cache::Config::Disabled
        ));
        let c = client(&f, cfg);
        let calls = (0..20)
            .map(|n| {
                let c = c.clone();
                tokio::spawn(async move {
                    if n % 2 == 0 {
                        c.call(VERSION, json!({})).await
                    } else {
                        c.public_call(crate::peer::Operation::Version {}).await
                    }
                })
            })
            .collect::<Vec<_>>();
        wait_for_requests(&f, 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.add_permits(1);
        for call in calls {
            match call.await.unwrap() {
                Ok(value) if !failed => assert_eq!(value["version"], "master-fixture"),
                Err(AppError::Grpc(14)) if failed => {}
                other => panic!("unexpected outcome {other:?}"),
            }
        }
        assert_eq!(f.received.lock().unwrap().len(), 1);
        let observation = c.observation().await;
        assert_eq!(observation.grpc_status, Some(if failed { 14 } else { 0 }));
    }
}

#[tokio::test]
async fn ranking_coalescing_is_opt_in_and_private_routes_never_coalesce() {
    use crate::client::{MUSIC_RANKING, PROFILE, WHOAMI};
    for coalesce in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut replies = vec![Reply::version()];
        for _ in 0..2 {
            let mut reply = ranking_reply(1);
            reply.gate = Some(gate.clone());
            replies.push(reply);
        }
        let f = fixture(replies).await;
        let mut cfg = account_config();
        cfg.session_lock = false;
        cfg.upstream.coalesce_public_reads = coalesce;
        let c = client(&f, cfg);
        c.call(VERSION, json!({})).await.unwrap();
        let calls = (0..2)
            .map(|_| {
                let c = c.clone();
                tokio::spawn(async move { c.call(MUSIC_RANKING, json!({"musicId":"1"})).await })
            })
            .collect::<Vec<_>>();
        wait_for_requests(&f, if coalesce { 2 } else { 3 }).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            f.received.lock().unwrap().len(),
            if coalesce { 2 } else { 3 }
        );
        gate.add_permits(2);
        for call in calls {
            let value = call.await.unwrap().unwrap();
            assert_eq!(value["players"][0]["score"], 1);
            // A shared ranking never carries the account-relative fields.
            assert_eq!(value.get("myRank").is_none(), coalesce);
        }
    }
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut replies = vec![Reply::version()];
    for _ in 0..2 {
        let mut reply = empty_profile_reply();
        reply.gate = Some(gate.clone());
        replies.push(reply);
    }
    for _ in 0..2 {
        let mut reply = whoami_reply("ranking-account");
        reply.gate = Some(gate.clone());
        replies.push(reply);
    }
    let f = fixture(replies).await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.coalesce_public_reads = true;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    let mut calls = Vec::new();
    for _ in 0..2 {
        let a = c.clone();
        calls.push(tokio::spawn(async move {
            a.call(PROFILE, json!({"playerProfileId":"1"})).await
        }));
    }
    wait_for_requests(&f, 3).await;
    for _ in 0..2 {
        let a = c.clone();
        calls.push(tokio::spawn(async move {
            a.call_account("default", WHOAMI).await
        }));
    }
    wait_for_requests(&f, 5).await;
    gate.add_permits(4);
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(f.received.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn anonymous_slots_let_a_slow_version_overlap_other_anonymous_reads() {
    use crate::client::ANNOUNCEMENTS;
    for (session_lock, slots, overlaps) in [
        (true, None, true),
        (true, Some(1), false),
        // Without session_lock only max_inflight bounds anonymous calls, as before.
        (false, Some(1), true),
    ] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut version = Reply::version();
        version.gate = Some(gate.clone());
        let f = fixture(vec![version, announcements_reply()]).await;
        let mut cfg = config();
        cfg.session_lock = session_lock;
        cfg.upstream.anonymous_max_inflight = slots;
        let c = client(&f, cfg);
        let a = c.clone();
        let slow = tokio::spawn(async move { a.call(VERSION, json!({})).await });
        wait_for_requests(&f, 1).await;
        let a = c.clone();
        let list =
            tokio::spawn(async move { a.call(ANNOUNCEMENTS, json!({"selectedTab":0})).await });
        if overlaps {
            tokio::time::timeout(Duration::from_secs(2), list)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(!slow.is_finished());
            gate.add_permits(1);
        } else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(f.received.lock().unwrap().len(), 1);
            gate.add_permits(1);
            list.await.unwrap().unwrap();
        }
        slow.await.unwrap().unwrap();
        assert_eq!(f.received.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn flight_key_covers_protocol_generation_and_asserted_protocol() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.protocol_directory = directory.path().into();
    let c = GameClient::for_test(cfg);
    let sha = c.protocol_status().unwrap().sha256;
    let before = c.test_flight_key(VERSION, None);
    assert_eq!(before, c.test_flight_key(VERSION, None));
    assert_ne!(before, c.test_flight_key(VERSION, Some(&sha)));
    assert_ne!(before, c.test_flight_key(ANNOUNCEMENT, None));
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    assert_eq!(c.reload_protocol().await.unwrap().generation, 2);
    assert_ne!(before, c.test_flight_key(VERSION, None));
}

#[tokio::test]
async fn configured_response_limit_is_enforced_on_valid_wire_data() {
    let mut payload = message(
        "app.masterdata.VersionResponse",
        json!({"version":"fixture"}),
    );
    // An unknown length-delimited field is legal Protobuf; independent of decoder support.
    payload.extend_from_slice(&[0x12, 0x80, 0x10]);
    payload.extend(vec![b'x'; 2048]);
    for (limit, success) in [(1024, false), (4096, true)] {
        let mut reply = Reply::version();
        reply.bytes = framed(payload.clone());
        let f = fixture(vec![reply]).await;
        let mut cfg = config();
        cfg.upstream.max_response_bytes = limit;
        let result = client(&f, cfg).call(VERSION, json!({})).await;
        if success {
            assert_eq!(result.unwrap()["version"], "fixture");
        } else {
            assert!(matches!(result, Err(AppError::Protocol)));
        }
    }
}

#[test]
fn upstream_policy_defaults_and_bounds_are_validated() {
    let c = config();
    assert!(c.upstream.validate().is_ok());
    assert_eq!(c.upstream.anonymous_attempts, 1);
    for field in [
        "timeout_ms",
        "max_response_bytes",
        "max_inflight",
        "anonymous_attempts",
        "retry_delay_ms",
        "anonymous_max_inflight",
        "http2_keepalive_timeout_ms",
    ] {
        let input = format!("{field}: 0");
        let policy: crate::config::UpstreamConfig = yaml_serde::from_str(&input).unwrap();
        assert!(policy.validate().is_err(), "{field}");
    }
    assert!(yaml_serde::from_str::<crate::config::UpstreamConfig>("ignored_option: true").is_err());
    assert_eq!(c.upstream.anonymous_max_inflight, None);
    assert!(!c.upstream.coalesce_public_reads);
    assert_eq!(c.upstream.anonymous_slots(), 4);
    let parse = |input: &str| yaml_serde::from_str::<crate::config::UpstreamConfig>(input).unwrap();
    for rejected in [
        "anonymous_max_inflight: 65",
        "anonymous_max_inflight: 65\nmax_inflight: 128",
        "anonymous_max_inflight: 3\nmax_inflight: 2",
    ] {
        assert!(parse(rejected).validate().is_err(), "{rejected}");
    }
    // Omitted, the slot count follows a smaller max_inflight instead of failing validation.
    let small = parse("max_inflight: 1");
    assert!(small.validate().is_ok());
    assert_eq!(small.anonymous_slots(), 1);
    let serialized = parse("anonymous_max_inflight: 1\ncoalesce_public_reads: true");
    assert!(serialized.validate().is_ok());
    assert_eq!(serialized.anonymous_slots(), 1);
    assert!(serialized.coalesce_public_reads);
    assert_eq!(parse("anonymous_max_inflight: 64").anonymous_slots(), 64);
    // HTTP/2 keepalive: derived from timeout_ms, off below a 1 s acknowledgement unless set.
    let seconds = |a: u64, b: u64| Some((Duration::from_secs(a), Duration::from_secs(b)));
    assert_eq!(c.upstream.http2_keepalive(), seconds(10, 5));
    assert_eq!(c.upstream.http2_keepalive_interval_ms, None);
    assert_eq!(c.upstream.http2_keepalive_timeout_ms, None);
    let tight = parse("timeout_ms: 3000");
    assert!(tight.validate().is_ok());
    assert_eq!(tight.http2_keepalive(), None);
    assert_eq!(parse("timeout_ms: 8000").http2_keepalive(), seconds(4, 2));
    assert_eq!(
        parse("timeout_ms: 300000").http2_keepalive(),
        seconds(10, 5)
    );
    for rejected in [
        "http2_keepalive_interval_ms: 999",
        "http2_keepalive_interval_ms: 300001",
        "http2_keepalive_timeout_ms: 999",
        "http2_keepalive_timeout_ms: 60001",
        "http2_keepalive_interval_ms: 10000\ntimeout_ms: 12000",
        "http2_keepalive_timeout_ms: 1000\ntimeout_ms: 2000",
        "http2_keepalive_interval_ms: 0\nhttp2_keepalive_timeout_ms: 2000",
        "http2_keepalive_interval_ms: 300000\ntimeout_ms: 300000",
    ] {
        assert!(parse(rejected).validate().is_err(), "{rejected}");
    }
    for (accepted, expected) in [
        ("http2_keepalive_interval_ms: 0", None),
        ("http2_keepalive_interval_ms: 0\ntimeout_ms: 100", None),
        (
            "http2_keepalive_interval_ms: 5000\nhttp2_keepalive_timeout_ms: 2000",
            seconds(5, 2),
        ),
        (
            "http2_keepalive_interval_ms: 1000\nhttp2_keepalive_timeout_ms: 1000\ntimeout_ms: 2001",
            seconds(1, 1),
        ),
    ] {
        let policy = parse(accepted);
        assert!(policy.validate().is_ok(), "{accepted}");
        assert_eq!(policy.http2_keepalive(), expected, "{accepted}");
    }
}

fn memory_cache(ttl_ms: u64) -> crate::response_cache::Config {
    crate::response_cache::Config::Memory {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        ttl_ms,
        max_entries: 4,
        max_bytes: 8192,
        max_entry_bytes: 4096,
    }
}
fn ranking_reply(score: i32) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.livemusic.GetRankingResponse",
        json!({"myRank":123,"players":[{"score":score}]}),
    ));
    reply
}
#[tokio::test]
async fn response_cache_hits_are_public_and_account_protocol_reload_invalidate() {
    let bundle = copy_protocol_bundle();
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        ranking_reply(2),
        Reply::version(),
        ranking_reply(3),
        whoami_reply("ranking-account"),
        whoami_reply("ranking-account"),
        empty_profile_reply(),
        empty_profile_reply(),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(5000);
    cfg.protocol_directory = bundle.path().into();
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    for _ in 0..2 {
        let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
        assert!(value.get("myRank").is_none());
        assert_eq!(value["players"][0]["score"], 1);
    }
    assert_eq!(f.received.lock().unwrap().len(), 2);
    c.reload_accounts().await.unwrap();
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        2
    );
    edit_version_proto(
        bundle.path(),
        "string version = 1;",
        "string version = 1;\n string extra = 2;",
    );
    c.reload_protocol().await.unwrap();
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        3
    );
    for _ in 0..2 {
        c.call(crate::client::WHOAMI, json!({})).await.unwrap();
    }
    for _ in 0..2 {
        c.call(crate::client::PROFILE, json!({"playerProfileId":"2"}))
            .await
            .unwrap();
    }
    assert_eq!(f.received.lock().unwrap().len(), 9);
}

#[tokio::test]
async fn response_cache_does_not_store_failures_or_reuse_different_inputs() {
    let f = fixture(vec![
        Reply::version(),
        unavailable_reply(),
        ranking_reply(1),
        ranking_reply(2),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(5000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    assert!(c.call(route, json!({"musicId":"1"})).await.is_err());
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    assert_eq!(
        c.call(route, json!({"musicId":"2"})).await.unwrap()["players"][0]["score"],
        2
    );
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    assert_eq!(f.received.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn memory_response_cache_enforces_ttl_entry_and_total_bounds() {
    use crate::response_cache::{Cache, Config};
    let c = Cache::new(Config::Memory {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        ttl_ms: 30,
        max_entries: 1,
        max_bytes: 1024,
        max_entry_bytes: 512,
    })
    .unwrap();
    c.put("first".into(), &json!({"value":1})).await;
    assert_eq!(c.get("first").await.unwrap()["value"], 1);
    c.put("second".into(), &json!({"value":2})).await;
    assert!(c.get("first").await.is_none());
    assert_eq!(c.get("second").await.unwrap()["value"], 2);
    c.put("oversized".into(), &json!({"value":"x".repeat(1024)}))
        .await;
    assert!(c.get("oversized").await.is_none());
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(c.get("second").await.is_none());
    assert!(Config::Memory {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        ttl_ms: 0,
        max_entries: 1,
        max_bytes: 1024,
        max_entry_bytes: 512
    }
    .validate()
    .is_err());
}

#[tokio::test]
#[ignore = "requires SIRIUS_TEST_REDIS_SERVER to run an isolated local Redis instance"]
async fn redis_response_cache_bounds_reads_expires_and_fails_open_on_outage() {
    use crate::response_cache::{Cache, Config};
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut server = Child(
        std::process::Command::new(std::env::var("SIRIUS_TEST_REDIS_SERVER").unwrap())
            .args([
                "--bind",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--save",
                "",
                "--appendonly",
                "no",
                "--dir",
                root.path().to_str().unwrap(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let url = format!("redis://127.0.0.1:{port}/");
    let raw = redis::Client::open(url.clone()).unwrap();
    let mut ready = None;
    for _ in 0..50 {
        if let Ok(c) = raw.get_multiplexed_async_connection().await {
            ready = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut connection = ready.expect("Redis became ready");
    let env = format!("SIRIUS_REDIS_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&env, url);
    let c = Cache::new(Config::Redis {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::from([(crate::response_cache::Route::SongRankings, 2000)]),
        url_env: env.clone(),
        namespace: "test".into(),
        ttl_ms: 100,
        max_entry_bytes: 1024,
        operation_timeout_ms: 100,
    })
    .unwrap();
    c.put("safe".into(), &json!({"value":42})).await;
    assert_eq!(c.get("safe").await.unwrap()["value"], 42);
    c.put_route(
        crate::client::MUSIC_RANKING,
        "override".into(),
        &json!({"value":43}),
    )
    .await;
    let _: () = redis::cmd("SET")
        .arg("test:oversized")
        .arg("x".repeat(100_000))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(c.get("oversized").await.is_none());
    // Probing several scopes skips the oversized value and spans more than one pipeline.
    c.put("any-last".into(), &json!({"value":44})).await;
    let keys = ["oversized", "any-1", "any-2", "any-3", "any-4", "any-last"].map(String::from);
    let found = c.get_any_with_state(&keys).await.unwrap();
    assert_eq!(found.value["value"], 44);
    assert!(!found.stale);
    let pair = ["oversized".to_string(), "any-last".to_string()];
    assert_eq!(
        c.get_any_with_state(&pair).await.unwrap().value["value"],
        44
    );
    assert!(c.get_any_with_state(&keys[..5]).await.is_none());
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(c.get("safe").await.is_none());
    assert_eq!(c.get("override").await.unwrap()["value"], 43);
    let remaining: i64 = redis::cmd("PTTL")
        .arg("test:override")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((100..=2000).contains(&remaining));

    let f = fixture(vec![
        Reply::version(),
        ranking_reply(10),
        Reply::version(),
        ranking_reply(20),
    ])
    .await;
    let stale = Cache::new(Config::Redis {
        stale_while_revalidate_ms: 200,
        route_ttl_ms: BTreeMap::new(),
        url_env: env.clone(),
        namespace: "stale-test".into(),
        ttl_ms: 20,
        max_entry_bytes: 4096,
        operation_timeout_ms: 100,
    })
    .unwrap();
    stale.put("value".into(), &json!({"value":1})).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(stale.get("value").await.is_none());
    assert!(stale.get_with_state("value").await.unwrap().stale);
    let remaining: i64 = redis::cmd("PTTL")
        .arg("stale-test:value")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((1..=200).contains(&remaining));
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(stale.get_with_state("value").await.is_none());
    let mut first_config = account_config();
    first_config.response_cache = Config::Redis {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        url_env: env,
        namespace: "client-test".into(),
        ttl_ms: 5000,
        max_entry_bytes: 4096,
        operation_timeout_ms: 100,
    };
    let mut second_config = account_config();
    second_config.response_cache = first_config.response_cache.clone();
    std::env::set_var(
        second_config.player_id_env.as_ref().unwrap(),
        "other-fixture-account",
    );
    std::env::set_var(
        second_config.player_credential_env.as_ref().unwrap(),
        "other-fixture-credential",
    );
    let first = client(&f, first_config);
    let second = client(&f, second_config);
    let route = crate::client::MUSIC_RANKING;
    for _ in 0..2 {
        let result = first.call(route, json!({"musicId":"1"})).await.unwrap();
        assert_eq!(result["players"][0]["score"], 10);
        assert!(result.get("myRank").is_none());
    }
    assert_eq!(
        second.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        20
    );
    assert_eq!(f.received.lock().unwrap().len(), 4);
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        assert!(c.get("outage").await.is_none());
        assert!(c.get_any_with_state(&keys).await.is_none());
        c.put("outage".into(), &json!({"value":1})).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn route_cache_ttls_expire_independently_and_zero_bypasses_rpc_cache() {
    use crate::response_cache::{Cache, Config, Route};
    let cache = Cache::new(Config::Memory {
        stale_while_revalidate_ms: 0,
        ttl_ms: 5000,
        max_entries: 10,
        max_bytes: 8192,
        max_entry_bytes: 4096,
        route_ttl_ms: BTreeMap::from([(Route::Announcement, 20), (Route::EventRankings, 0)]),
    })
    .unwrap();
    cache
        .put_route(ANNOUNCEMENT, "short".into(), &json!({"value":1}))
        .await;
    cache
        .put_route(
            crate::client::MUSIC_RANKING,
            "long".into(),
            &json!({"value":2}),
        )
        .await;
    cache
        .put_route(
            crate::client::EVENT_RANKING,
            "disabled".into(),
            &json!({"value":3}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(cache.get("short").await.is_none());
    assert!(cache.get("disabled").await.is_none());
    assert_eq!(cache.get("long").await.unwrap()["value"], 2);
    assert!(cache.ttl(crate::client::PROFILE).is_none());
    assert!(cache.ttl(crate::client::PLAYER_DATA).is_none());
    let f = fixture(vec![Reply::version(), ranking_reply(1), ranking_reply(2)]).await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(5000);
    if let Config::Memory { route_ttl_ms, .. } = &mut cfg.response_cache {
        route_ttl_ms.insert(Route::SongRankings, 0);
    }
    let c = client(&f, cfg);
    for score in [1, 2] {
        assert_eq!(
            c.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}))
                .await
                .unwrap()["players"][0]["score"],
            score
        );
    }
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn concurrent_cache_misses_coalesce_and_cancelled_fill_releases_waiters() {
    for cancel_first in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut blocked = ranking_reply(1);
        blocked.gate = Some(gate.clone());
        let mut replies = vec![Reply::version(), blocked];
        if cancel_first {
            replies.push(ranking_reply(2));
        }
        let f = fixture(replies).await;
        let mut cfg = account_config();
        cfg.session_lock = false;
        cfg.response_cache = memory_cache(5000);
        let c = client(&f, cfg);
        c.call(VERSION, json!({})).await.unwrap();
        let a = c.clone();
        let first = tokio::spawn(async move {
            a.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}))
                .await
        });
        wait_for_requests(&f, 2).await;
        let a = c.clone();
        let second = tokio::spawn(async move {
            a.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(f.received.lock().unwrap().len(), 2);
        assert!(!second.is_finished());
        if cancel_first {
            first.abort();
            assert!(first.await.unwrap_err().is_cancelled());
        } else {
            gate.add_permits(1);
            first.await.unwrap().unwrap();
        }
        let value = tokio::time::timeout(Duration::from_secs(2), second)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            value["players"][0]["score"],
            if cancel_first { 2 } else { 1 }
        );
        assert_eq!(
            f.received.lock().unwrap().len(),
            if cancel_first { 3 } else { 2 }
        );
        gate.add_permits(1);
    }
}

#[test]
fn pool_peek_matches_select_without_rotating_or_counting() {
    let mut pool = crate::accounts::Pool::load(&pool_config(), 1).unwrap();
    let names = |accounts: Vec<Arc<crate::accounts::Account>>| {
        accounts.iter().map(|a| a.name.clone()).collect::<Vec<_>>()
    };
    let active = |pool: &crate::accounts::Pool| {
        serde_json::to_value(pool.status()).unwrap()[0]["active_calls"]
            .as_u64()
            .unwrap()
    };
    for _ in 0..2 {
        assert_eq!(pool.peek_public().unwrap().name, "one");
    }
    assert_eq!(active(&pool), 0);
    assert_eq!(names(pool.rotation()), ["one", "two"]);
    let first = pool.select(None, false).unwrap();
    assert_eq!(first.account.name, "one");
    assert_eq!(active(&pool), 1);
    // The next lease rotates to the idle account; peek agrees and still leases nothing.
    assert_eq!(pool.peek_public().unwrap().name, "two");
    assert_eq!(names(pool.rotation()), ["two", "one"]);
    let second = pool.select(None, false).unwrap();
    assert_eq!(second.account.name, "two");
    drop(second);
    // Fewest active calls wins over rotation order.
    assert_eq!(pool.peek_public().unwrap().name, "two");
    assert_eq!(pool.select(None, false).unwrap().account.name, "two");
    drop(first);
    pool.find("two")
        .unwrap()
        .cool_down(std::time::Instant::now() + Duration::from_secs(60));
    assert_eq!(pool.peek_public().unwrap().name, "one");
    pool.cool_down_all_for_test(Duration::from_secs(60));
    assert!(pool.peek_public().is_none());
    assert!(matches!(
        pool.select(None, false),
        Err(AppError::AccountUnavailable)
    ));
    // Retained entries do not depend on health: the rotation still lists every account.
    assert_eq!(names(pool.rotation()).len(), 2);
    let empty = crate::accounts::Pool::load(&config(), 1).unwrap();
    assert!(empty.peek_public().is_none());
    assert!(empty.rotation().is_empty());
}

#[tokio::test]
async fn cache_hits_skip_admission_and_account_lease() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        announcements_reply(),
        blocked,
        ranking_reply(2),
    ])
    .await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 5000;
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    // The ranking bootstraps the Master version first, which anonymous keys include too.
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    let announcements = c
        .call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
        .await
        .unwrap();
    let a = c.clone();
    let held = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 4).await;
    // The only permit is held: hits are answered without waiting for it.
    tokio::time::timeout(Duration::from_secs(1), async {
        assert_eq!(
            c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
                .await
                .unwrap(),
            announcements
        );
        let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
        assert_eq!(value["players"][0]["score"], 1);
        assert!(value.get("myRank").is_none());
    })
    .await
    .expect("cache hits must not wait for admission");
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        1
    );
    // A miss is still admitted and queues behind the held permit.
    let a = c.clone();
    let miss = tokio::spawn(async move { a.call(route, json!({"musicId":"2"})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!miss.is_finished());
    assert_eq!(f.received.lock().unwrap().len(), 4);
    gate.add_permits(1);
    held.await.unwrap().unwrap();
    assert_eq!(miss.await.unwrap().unwrap()["players"][0]["score"], 2);
    assert_eq!(f.received.lock().unwrap().len(), 5);
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        0
    );
}

fn stale_cache(ttl_ms: u64, stale_ms: u64) -> crate::response_cache::Config {
    let mut cache = memory_cache(ttl_ms);
    if let crate::response_cache::Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cache
    {
        *stale_while_revalidate_ms = stale_ms;
    }
    cache
}
#[tokio::test]
async fn quarantined_accounts_serve_retained_entries_only_within_stale_window() {
    let f = fixture(vec![
        Reply::version(),
        empty_profile_reply(),
        ranking_reply(1),
    ])
    .await;
    let mut cfg = pool_config();
    cfg.response_cache = stale_cache(50, 400);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    // The first account serves the profile, so the second one fills the ranking entry.
    profile_call(&c).await.unwrap();
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    c.cool_down_accounts_for_test(Duration::from_secs(60));
    let before = c.account_status().unwrap()["accounts"].clone();
    let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
    assert_eq!(value["players"][0]["score"], 1);
    assert!(value.get("myRank").is_none());
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Stale inside the window: still answered, without a refresh.
    let sha = c.peer_identity().unwrap().protocol_sha256;
    assert_eq!(
        c.call_peer(route, json!({"musicId":"1"}), &sha)
            .await
            .unwrap()["players"][0]["score"],
        1
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.received.lock().unwrap().len(), 3);
    // A hit never re-enables or charges an account.
    assert_eq!(c.account_status().unwrap()["accounts"], before);
    assert!(matches!(
        c.call(route, json!({"musicId":"2"})).await,
        Err(AppError::AccountUnavailable)
    ));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(matches!(
        c.call(route, json!({"musicId":"1"})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert!(matches!(
        c.call_peer(route, json!({"musicId":"1"}), &sha).await,
        Err(AppError::PeerAccountUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);

    // Without a stale window a fresh entry does not outlive the quarantine.
    let f = fixture(vec![Reply::version(), ranking_reply(1)]).await;
    let mut cfg = single_account_config();
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    c.cool_down_accounts_for_test(Duration::from_secs(60));
    assert!(matches!(
        c.call(route, json!({"musicId":"1"})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn maintenance_bypasses_pre_admission_hits() {
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        maintenance_reply("14"),
        maintenance_reply("2"),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = stale_cache(60_000, 60_000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    assert!(matches!(
        profile_call(&c).await,
        Err(AppError::Maintenance(14))
    ));
    assert!(matches!(
        c.call(route, json!({"musicId":"1"})).await,
        Err(AppError::Maintenance(2))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn peer_cache_hit_requires_matching_schema() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![Reply::version(), ranking_reply(1), blocked]).await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 5000;
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    let sha = c.peer_identity().unwrap().protocol_sha256;
    c.call_peer(route, json!({"musicId":"1"}), &sha)
        .await
        .unwrap();
    let a = c.clone();
    let held = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 3).await;
    let value = tokio::time::timeout(
        Duration::from_secs(1),
        c.call_peer(route, json!({"musicId":"1"}), &sha),
    )
    .await
    .expect("a matching schema is answered before admission")
    .unwrap();
    assert_eq!(value["players"][0]["score"], 1);
    assert!(value.get("myRank").is_none());
    // Another schema never reads the entry: it is admitted and refused there.
    let a = c.clone();
    let mismatch = tokio::spawn(async move {
        a.call_peer(route, json!({"musicId":"1"}), &"0".repeat(64))
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!mismatch.is_finished());
    gate.add_permits(1);
    held.await.unwrap().unwrap();
    assert!(matches!(
        mismatch.await.unwrap(),
        Err(AppError::PeerIdentityMismatch)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn stale_hit_before_admission_spawns_one_pinned_refresh() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        blocked,
        ranking_reply(2),
    ])
    .await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 5000;
    cfg.response_cache = stale_cache(100, 5000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let a = c.clone();
    let held = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 3).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        for _ in 0..12 {
            let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
            assert_eq!(value["players"][0]["score"], 1);
            assert!(value.get("myRank").is_none());
        }
    })
    .await
    .expect("stale callers must not wait for admission");
    // The single background refresh is admitted like any call: it waits for the permit.
    assert_eq!(f.received.lock().unwrap().len(), 3);
    gate.add_permits(1);
    held.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
            if value["players"][0]["score"] == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 4);
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        0
    );
}

#[tokio::test]
async fn get_any_with_state_returns_first_retained_entry_in_order() {
    use crate::response_cache::{Cache, Config, Route};
    let cache = Cache::new(Config::Memory {
        stale_while_revalidate_ms: 200,
        route_ttl_ms: BTreeMap::from([(Route::Announcement, 20)]),
        ttl_ms: 5000,
        max_entries: 10,
        max_bytes: 8192,
        max_entry_bytes: 4096,
    })
    .unwrap();
    let keys = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    cache
        .put_route(ANNOUNCEMENT, "expired".into(), &json!({"value":1}))
        .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    cache
        .put_route(ANNOUNCEMENT, "stale".into(), &json!({"value":2}))
        .await;
    cache.put("fresh".into(), &json!({"value":3})).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let first = cache
        .get_any_with_state(&keys(&["missing", "expired", "stale", "fresh"]))
        .await
        .unwrap();
    assert!(first.stale);
    assert_eq!(first.value["value"], 2);
    let first = cache
        .get_any_with_state(&keys(&["missing", "expired", "fresh", "stale"]))
        .await
        .unwrap();
    assert!(!first.stale);
    assert_eq!(first.value["value"], 3);
    assert!(cache
        .get_any_with_state(&keys(&["missing", "expired"]))
        .await
        .is_none());
    assert!(cache.get_any_with_state(&[]).await.is_none());
    // The hard-expired entry was dropped; the key fills again normally.
    assert!(cache.get_with_state("expired").await.is_none());
    cache
        .put_route(ANNOUNCEMENT, "expired".into(), &json!({"value":4}))
        .await;
    assert_eq!(cache.get("expired").await.unwrap()["value"], 4);
}

#[test]
fn cache_route_policy_rejects_unknown_or_private_routes_and_excessive_ttls() {
    let prefix = "backend: memory\nttl_ms: 1000\nmax_entries: 4\nmax_bytes: 4096\nmax_entry_bytes: 1024\nroute_ttl_ms:\n";
    for route in ["profile", "player_data", "arbitrary_rpc"] {
        assert!(
            yaml_serde::from_str::<crate::response_cache::Config>(&format!(
                "{prefix}  {route}: 100"
            ))
            .is_err()
        );
    }
    let too_long: crate::response_cache::Config =
        yaml_serde::from_str(&format!("{prefix}  announcements: 300001")).unwrap();
    assert!(too_long.validate().is_err());
    let disabled: crate::response_cache::Config =
        yaml_serde::from_str(&format!("{prefix}  announcements: 0")).unwrap();
    disabled.validate().unwrap();
}

struct TunnelProxy {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for TunnelProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn tunnel_proxy(response: Vec<u8>, forward: bool, delay: Duration) -> TunnelProxy {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let response = response.clone();
            let requests = requests.clone();
            tokio::spawn(async move {
                let mut bytes = vec![];
                while bytes.len() < 16384 && !bytes.ends_with(b"\r\n\r\n") {
                    let Ok(byte) = stream.read_u8().await else {
                        return;
                    };
                    bytes.push(byte);
                }
                let header = String::from_utf8(bytes).unwrap();
                requests.lock().unwrap().push(header.clone());
                tokio::time::sleep(delay).await;
                if stream.write_all(&response).await.is_err() {
                    return;
                }
                if forward {
                    let address: std::net::SocketAddr =
                        header.split_whitespace().nth(1).unwrap().parse().unwrap();
                    assert!(address.ip().is_loopback());
                    let mut upstream = tokio::net::TcpStream::connect(address).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                }
            });
        }
    });
    TunnelProxy { url, seen, task }
}
/// A plain TCP relay whose open connections can be blackholed: `freeze` makes every connection
/// open at that moment drop bytes both ways without closing; later connections forward normally.
struct BlackholeRelay {
    url: String,
    accepts: Arc<std::sync::atomic::AtomicUsize>,
    /// Client-to-server bytes read, forwarded or not.
    sent: Arc<std::sync::atomic::AtomicUsize>,
    open: Arc<Mutex<Vec<Arc<std::sync::atomic::AtomicBool>>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for BlackholeRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl BlackholeRelay {
    fn freeze(&self) {
        for frozen in self.open.lock().unwrap().iter() {
            frozen.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    fn accepts(&self) -> usize {
        self.accepts.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn sent(&self) -> usize {
        self.sent.load(std::sync::atomic::Ordering::SeqCst)
    }
}
async fn blackhole_relay(target: &str) -> BlackholeRelay {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    async fn pump(
        mut from: impl AsyncRead + Unpin,
        mut to: impl AsyncWrite + Unpin,
        frozen: Arc<AtomicBool>,
        count: Option<Arc<AtomicUsize>>,
    ) {
        let mut buffer = vec![0; 16384];
        while let Ok(n @ 1..) = from.read(&mut buffer).await {
            if let Some(count) = &count {
                count.fetch_add(n, Ordering::SeqCst);
            }
            if !frozen.load(Ordering::SeqCst) && to.write_all(&buffer[..n]).await.is_err() {
                return;
            }
        }
    }
    let target: std::net::SocketAddr = target.strip_prefix("http://").unwrap().parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let sent = Arc::new(AtomicUsize::new(0));
    let open = Arc::new(Mutex::new(Vec::new()));
    let (accepted, counted, registered) = (accepts.clone(), sent.clone(), open.clone());
    let task = tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.unwrap();
            accepted.fetch_add(1, Ordering::SeqCst);
            let frozen = Arc::new(AtomicBool::new(false));
            registered.lock().unwrap().push(frozen.clone());
            let upstream = tokio::net::TcpStream::connect(target).await.unwrap();
            let (client_read, client_write) = client.into_split();
            let (upstream_read, upstream_write) = upstream.into_split();
            tokio::spawn(pump(
                client_read,
                upstream_write,
                frozen.clone(),
                Some(counted.clone()),
            ));
            tokio::spawn(pump(upstream_read, client_write, frozen, None));
        }
    });
    BlackholeRelay {
        url,
        accepts,
        sent,
        open,
        task,
    }
}
fn keepalive_config(target: &BlackholeRelay, interval_ms: u64, timeout_ms: u64) -> Config {
    let mut cfg = config();
    cfg.endpoint = target.url.clone();
    cfg.upstream.timeout_ms = timeout_ms;
    cfg.upstream.http2_keepalive_interval_ms = Some(interval_ms);
    if interval_ms != 0 {
        cfg.upstream.http2_keepalive_timeout_ms = Some(1_000);
    }
    cfg.upstream.validate().unwrap();
    cfg
}
#[tokio::test]
async fn upstream_http2_keepalive_detects_blackholed_connection_before_deadline() {
    let f = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let relay = blackhole_relay(&f.url).await;
    let c = GameClient::for_test(keepalive_config(&relay, 1_000, 10_000));
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 1);
    relay.freeze();
    let started = std::time::Instant::now();
    // A missed PING acknowledgement closes the connection: a transport failure (502), not the
    // deadline's 504.
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Transport)
    ));
    assert!(started.elapsed() < Duration::from_millis(3_500));
    // The dead connection left the pool; the next call reconnects.
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 2);
    assert_eq!(f.received.lock().unwrap().len(), 2);
}
#[tokio::test]
async fn keepalive_failure_retries_only_verified_anonymous_reads() {
    let f = fixture(vec![Reply::version(), Reply::version()]).await;
    let relay = blackhole_relay(&f.url).await;
    let mut cfg = keepalive_config(&relay, 1_000, 10_000);
    cfg.upstream.anonymous_attempts = 2;
    cfg.upstream.retry_delay_ms = 1;
    let c = GameClient::for_test(cfg);
    c.call(VERSION, json!({})).await.unwrap();
    relay.freeze();
    // The retry runs on a fresh connection inside the same logical call.
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 2);
    assert_eq!(f.received.lock().unwrap().len(), 2);

    let f = fixture(vec![Reply::version(), empty_profile_reply()]).await;
    let relay = blackhole_relay(&f.url).await;
    let mut cfg = account_config();
    cfg.endpoint = relay.url.clone();
    cfg.upstream = keepalive_config(&relay, 1_000, 10_000).upstream;
    cfg.upstream.anonymous_attempts = 2;
    let c = GameClient::for_test(cfg);
    let profile = || c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}));
    profile().await.unwrap();
    relay.freeze();
    assert!(matches!(profile().await, Err(AppError::Transport)));
    // Authenticated calls are never replayed.
    assert_eq!(relay.accepts(), 1);
    assert_eq!(f.received.lock().unwrap().len(), 2);
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 1);
    assert_eq!(status["accounts"][0]["disabled"], false);
}
#[tokio::test]
async fn keepalive_does_not_ping_idle_connections_or_kill_slow_live_replies() {
    let mut slow = Reply::version();
    slow.delay = Duration::from_millis(2_500);
    let f = fixture(vec![Reply::version(), slow]).await;
    let relay = blackhole_relay(&f.url).await;
    let c = GameClient::for_test(keepalive_config(&relay, 1_000, 10_000));
    c.call(VERSION, json!({})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = relay.sent();
    // Longer than interval + acknowledgement timeout: an idle connection is left alone.
    tokio::time::sleep(Duration::from_millis(3_000)).await;
    assert_eq!(relay.sent(), sent);
    // A live connection acknowledges PINGs, so a slow reply is not cut off.
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 1);
    assert!(relay.sent() > sent);
}
#[tokio::test]
async fn keepalive_disabled_keeps_previous_behaviour() {
    let f = fixture(vec![Reply::version()]).await;
    let relay = blackhole_relay(&f.url).await;
    let cfg = keepalive_config(&relay, 0, 1_500);
    assert!(cfg.upstream.http2_keepalive().is_none());
    let c = GameClient::for_test(cfg);
    c.call(VERSION, json!({})).await.unwrap();
    relay.freeze();
    let started = std::time::Instant::now();
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
    assert!(started.elapsed() >= Duration::from_millis(1_400));
}
#[tokio::test]
async fn default_keepalive_client_completes_calls() {
    // Guards the mandatory hyper timer: keepalive without one panics on the first connection.
    let cfg = config();
    assert_eq!(
        cfg.upstream.http2_keepalive(),
        Some((Duration::from_secs(10), Duration::from_secs(5)))
    );
    let f = fixture(vec![Reply::version()]).await;
    let c = client(&f, cfg);
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["version"],
        "master-fixture"
    );
}
fn proxy_policy(url: &str) -> crate::config::UpstreamConfig {
    let name = format!("TEST_PROXY_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, url);
    crate::config::UpstreamConfig {
        proxy_url_env: Some(name),
        ..Default::default()
    }
}
#[tokio::test]
async fn connect_proxy_preserves_http2_trailers_and_separates_proxy_and_account_headers() {
    let proxy = tunnel_proxy(
        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 Connection established\r\n\r\n".to_vec(),
        true,
        Duration::ZERO,
    )
    .await;
    let f = fixture(vec![
        Reply::version(),
        empty_profile_reply(),
        unavailable_reply(),
    ])
    .await;
    let mut cfg = config();
    cfg.upstream = proxy_policy(&proxy.url);
    let auth = format!("PROXY_AUTH_{}", uuid::Uuid::new_v4().simple());
    let id = format!("PROXY_PLAYER_{}", uuid::Uuid::new_v4().simple());
    let key = format!("{id}_KEY");
    std::env::set_var(&auth, "Basic synthetic-proxy-only");
    std::env::set_var(&id, "fixture-player");
    std::env::set_var(&key, "fixture-account-secret");
    cfg.upstream.proxy_authorization_env = Some(auth);
    cfg.player_id_env = Some(id);
    cfg.player_credential_env = Some(key);
    let c = client(&f, cfg);
    c.call(crate::routes::PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Grpc(14))
    ));
    let tunnels = proxy.seen.lock().unwrap();
    assert_eq!(tunnels.len(), 1, "HTTP/2 connection should be reused");
    assert!(tunnels[0].starts_with(&format!(
        "CONNECT {} HTTP/1.1\r\n",
        f.url.strip_prefix("http://").unwrap()
    )));
    assert!(tunnels[0].contains("Proxy-Authorization: Basic synthetic-proxy-only\r\n"));
    assert!(!tunnels[0].contains("fixture-account-secret"));
    let seen = f.received.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[1].1["x-player-credential"], "fixture-account-secret");
    assert!(seen
        .iter()
        .all(|r| !r.1.contains_key("proxy-authorization")));
}
#[tokio::test]
async fn failed_proxy_never_falls_back_to_origin_and_handshake_is_bounded() {
    for response in [
        b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n".to_vec(),
        b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1\r\n\r\n".to_vec(),
        b"HTTP/1.1 101 Switching Protocols\r\n\r\n".to_vec(),
        b"NOT HTTP\r\n\r\n".to_vec(),
        [
            b"HTTP/1.1 200 OK\r\nX: ".to_vec(),
            vec![b'x'; 16384],
            b"\r\n\r\n".to_vec(),
        ]
        .concat(),
    ] {
        let f = fixture(vec![]).await;
        let proxy = tunnel_proxy(response, false, Duration::ZERO).await;
        let mut cfg = config();
        cfg.upstream = proxy_policy(&proxy.url);
        cfg.upstream.anonymous_attempts = 3;
        assert!(matches!(
            client(&f, cfg).call(VERSION, json!({})).await,
            Err(AppError::Proxy)
        ));
        assert_eq!(proxy.seen.lock().unwrap().len(), 1);
        assert!(f.received.lock().unwrap().is_empty());
    }
    let f = fixture(vec![]).await;
    let proxy = tunnel_proxy(vec![], false, Duration::from_secs(1)).await;
    let mut cfg = config();
    cfg.upstream = proxy_policy(&proxy.url);
    cfg.upstream.connect_timeout_ms = 100;
    let result = tokio::time::timeout(
        Duration::from_millis(800),
        client(&f, cfg).call(VERSION, json!({})),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(AppError::Transport)));
    assert!(f.received.lock().unwrap().is_empty());
    let mut cfg = config();
    cfg.upstream = proxy_policy(&proxy.url);
    cfg.upstream.timeout_ms = 100;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
}
#[tokio::test]
async fn independent_clients_use_only_their_configured_proxy() {
    let first = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
    let second = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
    let f = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    for proxy in [Some(&first), Some(&second), None] {
        let mut cfg = config();
        if let Some(proxy) = proxy {
            cfg.upstream = proxy_policy(&proxy.url);
        }
        client(&f, cfg).call(VERSION, json!({})).await.unwrap();
    }
    assert_eq!(first.seen.lock().unwrap().len(), 1);
    assert_eq!(second.seen.lock().unwrap().len(), 1);
    assert_eq!(f.received.lock().unwrap().len(), 3);
}
#[test]
fn proxy_configuration_rejects_unsupported_urls_and_header_injection_without_echoing_secrets() {
    for value in [
        "socks5://127.0.0.1:1080",
        "http://user:secret@127.0.0.1",
        "http://localhost/path",
        "http://localhost?secret",
        "https://localhost#secret",
        " http://localhost",
        "http://localhost\\secret",
    ] {
        let error = match crate::transport::Connector::new(&proxy_policy(value)) {
            Ok(_) => panic!("invalid proxy accepted"),
            Err(e) => e,
        };
        assert!(!error.to_string().contains("secret"));
    }
    for url in [
        "http://127.0.0.1:8080",
        "https://localhost:8443",
        "http://[::1]:8080",
    ] {
        assert!(crate::transport::Connector::new(&proxy_policy(url)).is_ok());
    }
    let mut policy = crate::config::UpstreamConfig {
        proxy_authorization_env: Some("UNUSED".into()),
        ..Default::default()
    };
    assert!(policy.validate().is_err());
    policy = proxy_policy("http://127.0.0.1:8080");
    let name = format!("BAD_PROXY_AUTH_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, "Basic test\r\nX-Leak: secret");
    policy.proxy_authorization_env = Some(name);
    assert!(crate::transport::Connector::new(&policy).is_err());
}

async fn untrusted_tls_fixture() -> (String, tokio::task::JoinHandle<bool>) {
    let cert = rustls::pki_types::CertificateDer::from(
        include_bytes!("../tests/fixtures/untrusted-localhost.der").to_vec(),
    );
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(
        include_bytes!("../tests/fixtures/untrusted-localhost-key.der").to_vec(),
    );
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key.into())
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(server))
            .accept(stream)
            .await
            .is_err()
    });
    (url, task)
}
#[tokio::test]
async fn proxy_and_origin_tls_both_reject_untrusted_certificates() {
    // A proxy's TLS certificate must be checked before any CONNECT credentials.
    let (url, rejected) = untrusted_tls_fixture().await;
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.upstream = proxy_policy(&url);
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Transport)
    ));
    assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
        .await
        .unwrap()
        .unwrap());
    assert!(f.received.lock().unwrap().is_empty());
    // Origin TLS remains enabled after a successful plaintext proxy tunnel.
    let (url, rejected) = untrusted_tls_fixture().await;
    let proxy = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
    let mut cfg = config();
    cfg.endpoint = url;
    cfg.upstream = proxy_policy(&proxy.url);
    let c = GameClient::new(cfg).unwrap();
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Transport)
    ));
    assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
        .await
        .unwrap()
        .unwrap());
    assert_eq!(proxy.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn connect_authority_keeps_dns_remote_ipv6_ports_and_tunnel_bytes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower_service::Service;
    for (target, expected) in [
        (
            "https://not-resolvable.invalid",
            "not-resolvable.invalid:443",
        ),
        ("https://[::1]", "[::1]:443"),
        ("https://example.invalid:9443", "example.invalid:9443"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let policy = proxy_policy(&format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = vec![];
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
            }
            assert!(String::from_utf8(header)
                .unwrap()
                .starts_with(&format!("CONNECT {expected} HTTP/1.1\r\n")));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 123\r\n\r\ntunnel")
                .await
                .unwrap();
        });
        let stream = crate::transport::Connector::new(&policy)
            .unwrap()
            .call(target.parse().unwrap())
            .await
            .unwrap();
        let mut stream = TokioIo::new(stream);
        let mut bytes = [0; 6];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"tunnel");
        server.await.unwrap();
    }
}
#[tokio::test]
async fn origin_tls_handshake_obeys_connection_timeout() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config();
    cfg.endpoint = format!("https://{}", listener.local_addr().unwrap());
    cfg.upstream.connect_timeout_ms = 100;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 22); // TLS handshake record.
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let c = GameClient::new(cfg).unwrap();
    let result = tokio::time::timeout(Duration::from_millis(800), c.call(VERSION, json!({})))
        .await
        .unwrap();
    assert!(matches!(result, Err(AppError::Transport)));
    server.abort();
    let _ = server.await;
}

fn listener_tls_config(root: &std::path::Path) -> crate::server::TlsConfig {
    let cert = root.join("cert.pem");
    let key = root.join("key.pem");
    std::fs::write(&cert, include_bytes!("../tests/fixtures/listener-cert.pem")).unwrap();
    std::fs::write(&key, include_bytes!("../tests/fixtures/listener-key.pem")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    crate::server::TlsConfig {
        certificate_file: cert,
        private_key_file: key,
        handshake_timeout_ms: 100,
    }
}
#[test]
fn listener_tls_rejects_invalid_mismatched_oversized_and_unsafe_key_files() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = listener_tls_config(root.path());
    assert!(cfg.load().is_ok());
    cfg.handshake_timeout_ms = 0;
    assert!(cfg.load().is_err());
    cfg.handshake_timeout_ms = 100;
    std::fs::write(
        &cfg.certificate_file,
        include_bytes!("../tests/fixtures/listener-other-cert.pem"),
    )
    .unwrap();
    assert!(cfg.load().is_err()); // Valid PEM, but its public key does not match.
    std::fs::write(
        &cfg.certificate_file,
        include_bytes!("../tests/fixtures/listener-cert.pem"),
    )
    .unwrap();
    std::fs::write(&cfg.private_key_file, b"invalid private key").unwrap();
    let error = cfg.load().err().unwrap().to_string();
    assert!(
        !error.contains("invalid private key") && !error.contains(root.path().to_str().unwrap())
    );
    std::fs::write(&cfg.private_key_file, vec![b'x'; 128 * 1024 + 1]).unwrap();
    assert!(cfg.load().is_err());
    let cfg = listener_tls_config(root.path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &cfg.private_key_file,
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(cfg.load().is_err());
        std::fs::set_permissions(
            &cfg.private_key_file,
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        assert!(cfg.load().is_ok());
    }
    std::fs::remove_file(&cfg.private_key_file).unwrap();
    assert!(cfg.load().is_err());
}
#[tokio::test]
async fn https_listener_preserves_auth_http2_peer_address_and_graceful_shutdown() {
    use tokio::io::AsyncReadExt;
    let root = tempfile::tempdir().unwrap();
    let cfg = listener_tls_config(root.path());
    let tls = cfg.load().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let entered = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let release = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let handler_entered = entered.clone();
    let handler_release = release.clone();
    let router = axum::Router::new()
        .route(
            "/slow",
            axum::routing::get(move || {
                let entered = handler_entered.clone();
                let release = handler_release.clone();
                async move {
                    entered.add_permits(1);
                    release.acquire().await.unwrap().forget();
                    "drained"
                }
            }),
        )
        .route("/health", axum::routing::get(|| async { "ok" }))
        .route(
            "/private",
            axum::routing::get(
                |headers: axum::http::HeaderMap,
                 axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<
                    std::net::SocketAddr,
                >| async move {
                    if headers
                        .get("authorization")
                        .is_some_and(|v| v == "Bearer listener-test")
                    {
                        (axum::http::StatusCode::OK, peer.ip().to_string())
                    } else {
                        (axum::http::StatusCode::UNAUTHORIZED, "unauthorized".into())
                    }
                },
            ),
        );
    let log_path = root.path().join("listener-access.log");
    let access = crate::access_log::AccessLog::new(access_log_config(log_path.clone())).unwrap();
    let router = access.wrap(router);
    let (stop, signal) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(crate::server::serve(listener, router, Some(tls), async {
        let _ = signal.await;
    }));
    let certificate =
        reqwest::Certificate::from_pem(include_bytes!("../tests/fixtures/listener-cert.pem"))
            .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only([certificate])
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let url = format!("https://{address}");
    assert_eq!(
        client
            .get(format!("{url}/health"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ok"
    );
    assert_eq!(
        client
            .get(format!("{url}/private"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let response = client
        .get(format!("{url}/private"))
        .bearer_auth("listener-test")
        .header("x-forwarded-for", "198.51.100.44")
        .send()
        .await
        .unwrap();
    assert_eq!(response.version(), reqwest::Version::HTTP_2);
    assert_eq!(response.text().await.unwrap(), "127.0.0.1");
    let untrusted = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    assert!(untrusted.get(format!("{url}/health")).send().await.is_err());
    assert!(client
        .get(format!("http://{address}/health"))
        .send()
        .await
        .is_err());
    // A silent TCP peer cannot occupy a TLS handshake indefinitely.
    let mut stalled = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), stalled.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let request = client.get(format!("{url}/slow"));
    let pending = tokio::spawn(async move { request.send().await.unwrap().text().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(1), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    stop.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!task.is_finished(), "shutdown must drain an active request");
    release.add_permits(1);
    assert_eq!(pending.await.unwrap(), "drained");
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(tokio::net::TcpStream::connect(address).await.is_err());
    drop(access);
    let raw = std::fs::read_to_string(log_path).unwrap();
    let rows: Vec<AccessRecord> = raw
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    assert!(rows
        .iter()
        .all(|r| r.peer_ip.as_deref() == Some("127.0.0.1")));
    assert!(rows.iter().any(|r| r.status == Some(401)));
    assert!(rows
        .iter()
        .any(|r| r.client_ip.as_deref() == Some("198.51.100.44")));
    assert!(!raw.contains("listener-test"));
}
#[tokio::test]
async fn plain_listener_remains_available_without_tls_configuration() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, signal) = tokio::sync::oneshot::channel();
    let router = axum::Router::new().route("/health", axum::routing::get(|| async { "ok" }));
    let task = tokio::spawn(crate::server::serve(listener, router, None, async {
        let _ = signal.await;
    }));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    assert_eq!(
        client
            .get(format!("http://{address}/health"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ok"
    );
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[test]
fn deployment_tls_is_top_level_and_invalid_material_fails_preparation() {
    use crate::deployment::{DeploymentConfig, MultiConfig};
    let root = tempfile::tempdir().unwrap();
    let tls = listener_tls_config(root.path());
    let mut region = regional_config(crate::region::Region::Jp);
    region.tls = Some(tls.clone());
    let mut deployment = MultiConfig {
        logging: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        tls: None,
        access_log: None,
        http_compression: None,
        regions: BTreeMap::from([("jp".into(), region)]),
    };
    assert!(DeploymentConfig::Multi(Box::new(deployment.clone()))
        .validate()
        .is_err());
    deployment.regions.get_mut("jp").unwrap().tls = None;
    deployment.tls = Some(tls.clone());
    assert!(DeploymentConfig::Multi(Box::new(deployment.clone()))
        .prepare()
        .unwrap()
        .tls
        .is_some());
    std::fs::remove_file(tls.private_key_file).unwrap();
    assert!(DeploymentConfig::Multi(Box::new(deployment))
        .prepare()
        .is_err());
}

fn access_log_config(path: std::path::PathBuf) -> crate::access_log::Config {
    crate::access_log::Config {
        output: crate::access_log::Output::File {
            path,
            rotation: crate::access_log::Rotation::Never,
            max_files: 7,
        },
        trusted_proxies: vec![
            "127.0.0.0/8".into(),
            "10.0.0.0/8".into(),
            "::1/128".into(),
            "fd00::/8".into(),
        ],
        ..Default::default()
    }
}
#[derive(serde::Deserialize)]
struct AccessRecord {
    request_id: String,
    method: String,
    route: String,
    peer_ip: Option<String>,
    client_ip: Option<String>,
    status: Option<u16>,
    outcome: String,
}
#[tokio::test]
async fn access_log_redacts_identifiers_and_resolves_only_trusted_forwarding_chains() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("access.log");
    let log = crate::access_log::AccessLog::new(access_log_config(path.clone())).unwrap();
    let app = log.wrap(
        axum::Router::new()
            .route(
                "/players/{id}",
                axum::routing::get(
                    |axum::Extension(ip): axum::Extension<crate::access_log::ClientIp>| async move {
                        ip.0.map(|p| p.to_string()).unwrap_or_default()
                    },
                ),
            )
            .route(
                "/denied",
                axum::routing::get(|| async { axum::http::StatusCode::UNAUTHORIZED }),
            ),
    );
    let mut ids = vec![];
    for (peer, forwarded, expected) in [
        ("203.0.113.9:123", "198.51.100.1", "203.0.113.9"),
        ("127.0.0.1:123", "198.51.100.1, 10.0.0.2", "198.51.100.1"),
        (
            "127.0.0.1:123",
            "192.0.2.66, 203.0.113.7, 10.0.0.2",
            "203.0.113.7",
        ),
        ("127.0.0.1:123", "unknown, 10.0.0.2", "127.0.0.1"),
        ("[::ffff:127.0.0.1]:123", "198.51.100.1", "198.51.100.1"),
        ("[::1]:123", "2001:db8::2, fd00::1", "2001:db8::2"),
    ] {
        let mut request = axum::http::Request::get("/players/private-player-id?token=query-secret")
            .header("authorization", "Bearer secret-token")
            .header("cookie", "secret-cookie")
            .header("x-request-id", "attacker-request-id")
            .header("x-forwarded-for", forwarded)
            .body(axum::body::Body::from("secret-body"))
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            peer.parse::<std::net::SocketAddr>().unwrap(),
        ));
        let response = app.clone().oneshot(request).await.unwrap();
        ids.push(
            response.headers()["x-request-id"]
                .to_str()
                .unwrap()
                .to_owned(),
        );
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .as_ref(),
            expected.as_bytes()
        );
    }
    // Ambiguous repeated forwarding headers are ignored rather than concatenated.
    let mut request = axum::http::Request::get("/denied")
        .header("x-forwarded-for", "198.51.100.1")
        .body(axum::body::Body::empty())
        .unwrap();
    request
        .headers_mut()
        .append("x-forwarded-for", "192.0.2.1".parse().unwrap());
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:123".parse::<std::net::SocketAddr>().unwrap(),
    ));
    assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 401);
    let request = axum::http::Request::get("/unmatched-secret?token=query-secret")
        .header("x-forwarded-for", "198.51.100.1")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 404);
    drop(app);
    drop(log); // Worker guard flushes queued lines.
    let raw = std::fs::read_to_string(path).unwrap();
    for secret in [
        "private-player-id",
        "query-secret",
        "secret-token",
        "secret-cookie",
        "secret-body",
        "attacker-request-id",
        "unmatched-secret",
    ] {
        assert!(!raw.contains(secret));
    }
    let rows: Vec<AccessRecord> = raw
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 8);
    for (i, row) in rows[..6].iter().enumerate() {
        assert_eq!(row.request_id, ids[i]);
        assert!(uuid::Uuid::parse_str(&row.request_id).is_ok());
        assert_eq!(row.route, "/players/{id}");
        assert_eq!(row.method, "GET");
        assert_eq!(row.status, Some(200));
        assert_eq!(row.outcome, "response");
    }
    assert_eq!(rows[0].client_ip.as_deref(), Some("203.0.113.9"));
    assert_eq!(rows[2].client_ip.as_deref(), Some("203.0.113.7"));
    assert_eq!(rows[4].peer_ip.as_deref(), Some("127.0.0.1"));
    assert_eq!(rows[6].client_ip.as_deref(), Some("127.0.0.1"));
    assert_eq!(rows[7].route, "<unmatched>");
    assert!(rows[7].client_ip.is_none());
}
#[tokio::test]
async fn cancelled_access_request_is_recorded_and_text_files_append() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("access.log");
    std::fs::write(&path, "previous\n").unwrap();
    let mut config = access_log_config(path.clone());
    config.format = crate::access_log::Format::Text;
    let log = crate::access_log::AccessLog::new(config).unwrap();
    let entered = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let signal = entered.clone();
    let app = log.wrap(axum::Router::new().route(
        "/pending",
        axum::routing::get(move || {
            let signal = signal.clone();
            async move {
                signal.add_permits(1);
                std::future::pending::<()>().await;
                "unreachable"
            }
        }),
    ));
    let task = tokio::spawn(
        app.oneshot(
            axum::http::Request::get("/pending?ignored-secret")
                .body(axum::body::Body::empty())
                .unwrap(),
        ),
    );
    tokio::time::timeout(Duration::from_secs(1), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(log);
    let lines = std::fs::read_to_string(path).unwrap();
    assert!(lines.starts_with("previous\n"));
    assert_eq!(lines.lines().count(), 2);
    assert!(lines.contains("outcome=cancelled"));
    assert!(lines.contains("status=-"));
    assert!(!lines.contains("ignored-secret"));
}
#[test]
fn access_log_configuration_rejects_bad_trust_headers_and_unbounded_queues() {
    for text in [
        "queue_capacity: 0",
        "queue_capacity: 65537",
        "trusted_proxies: [not-a-cidr]",
        "proxy_header: authorization",
        "proxy_header: 'invalid header'",
        "output: {type: file, path: /, max_files: 7}",
        "output: {type: file, path: access.log, max_files: 0}",
    ] {
        let config: crate::access_log::Config = yaml_serde::from_str(text).unwrap();
        assert!(config.validate().is_err(), "{text}");
    }
    assert!(yaml_serde::from_str::<crate::access_log::Config>(
        "output: {type: stdout, path: ignored}"
    )
    .is_err());
}

#[tokio::test]
async fn master_network_retries_only_transient_downloads_and_keeps_integrity_failures_terminal() {
    use crate::master_update::MasterUpdater;
    for (status, retry) in [
        (429, true),
        (503, true),
        (403, false),
        (407, false),
        (302, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut failure = cdn_reply(vec![]);
        failure.http_status = status;
        let replies = if retry {
            vec![
                failure,
                cdn_reply(remote_master_manifest()),
                cdn_reply(master_fixture().2.to_vec()),
            ]
        } else {
            vec![failure]
        };
        let cdn = cdn_fixture(replies).await;
        let game = fixture(vec![Reply::version(), Reply::version()]).await;
        let mut cfg = remote_master_config(&cdn, root.path());
        let network = &mut cfg.master_update.as_mut().unwrap().network;
        network.attempts = 3;
        network.retry_delay_ms = 1;
        let result = MasterUpdater::new(&cfg, client(&game, cfg.clone()))
            .unwrap()
            .update_once()
            .await;
        assert_eq!(result.is_ok(), retry, "status {status}");
        assert_eq!(
            cdn.received.lock().unwrap().len(),
            if retry { 3 } else { 1 }
        );
        assert_eq!(root.path().join("CURRENT").exists(), retry);
    }
    let root = tempfile::tempdir().unwrap();
    let mut bad = master_fixture().2.to_vec();
    bad[33] ^= 1;
    let cdn = cdn_fixture(vec![cdn_reply(remote_master_manifest()), cdn_reply(bad)]).await;
    let game = fixture(vec![Reply::version()]).await;
    let mut cfg = remote_master_config(&cdn, root.path());
    cfg.master_update.as_mut().unwrap().network.attempts = 3;
    assert!(MasterUpdater::new(&cfg, client(&game, cfg.clone()))
        .unwrap()
        .update_once()
        .await
        .is_err());
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
    assert!(!root.path().join("CURRENT").exists());
}

#[tokio::test]
async fn master_proxy_is_independent_of_game_transport_and_never_falls_back() {
    use crate::master_update::MasterUpdater;
    for reject in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let direct = cdn_fixture(vec![]).await;
        let replies = if reject {
            let mut reply = cdn_reply(vec![]);
            reply.http_status = 407;
            vec![reply]
        } else {
            vec![
                cdn_reply(remote_master_manifest()),
                cdn_reply(master_fixture().2.to_vec()),
            ]
        };
        // An HTTP forward-proxy fixture answers absolute-form requests itself.
        let proxy = cdn_fixture(replies).await;
        let game = fixture(vec![Reply::version(), Reply::version()]).await;
        let mut cfg = remote_master_config(&direct, root.path());
        let url_env = format!("MASTER_PROXY_URL_{}", uuid::Uuid::new_v4().simple());
        let auth_env = format!("MASTER_PROXY_AUTH_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&url_env, &proxy.url);
        std::env::set_var(&auth_env, "Bearer proxy-only");
        let network = &mut cfg.master_update.as_mut().unwrap().network;
        network.proxy_url_env = Some(url_env.clone());
        network.proxy_authorization_env = Some(auth_env.clone());
        network.attempts = 3;
        let result = MasterUpdater::new(&cfg, client(&game, cfg.clone()))
            .unwrap()
            .update_once()
            .await;
        assert_eq!(result.is_ok(), !reject);
        assert!(direct.received.lock().unwrap().is_empty());
        for (_, headers, _) in proxy.received.lock().unwrap().iter() {
            assert_eq!(headers["proxy-authorization"], "Bearer proxy-only");
            assert_eq!(
                headers["authorization"],
                "Basic Zml4dHVyZS11c2VyOmZpeHR1cmUtY2RuLXNlY3JldA=="
            );
            assert!(
                !headers.contains_key("x-player-id")
                    && !headers.contains_key("x-player-credential")
            );
        }
        for (_, headers, _) in game.received.lock().unwrap().iter() {
            assert!(!headers.contains_key("proxy-authorization"));
        }
        assert_eq!(
            proxy.received.lock().unwrap().len(),
            if reject { 1 } else { 2 }
        );
        std::env::remove_var(url_env);
        std::env::remove_var(auth_env);
    }
}

#[tokio::test]
async fn master_request_timeout_retries_but_whole_update_deadline_bounds_backoff() {
    use crate::master_update::{MasterUpdater, UpdateError};
    for whole_deadline in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut delayed = cdn_reply(remote_master_manifest());
        delayed.delay = Duration::from_secs(2);
        let mut unavailable = cdn_reply(vec![]);
        unavailable.http_status = 503;
        let cdn = cdn_fixture(if whole_deadline {
            vec![unavailable]
        } else {
            vec![
                delayed,
                cdn_reply(remote_master_manifest()),
                cdn_reply(master_fixture().2.to_vec()),
            ]
        })
        .await;
        let game = fixture(vec![Reply::version(), Reply::version()]).await;
        let mut cfg = remote_master_config(&cdn, root.path());
        let network = &mut cfg.master_update.as_mut().unwrap().network;
        network.request_timeout_ms = 100;
        network.attempts = 3;
        network.retry_delay_ms = 1;
        if whole_deadline {
            network.update_timeout_seconds = 1;
            network.retry_delay_ms = 5000;
        }
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            MasterUpdater::new(&cfg, client(&game, cfg.clone()))
                .unwrap()
                .update_once(),
        )
        .await
        .unwrap();
        if whole_deadline {
            assert!(matches!(result, Err(UpdateError::Timeout)));
        } else {
            assert!(result.is_ok());
        }
        assert_eq!(
            cdn.received.lock().unwrap().len(),
            if whole_deadline { 1 } else { 3 }
        );
        assert_eq!(root.path().join("CURRENT").exists(), !whole_deadline);
        assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
    }
}

#[test]
fn master_network_configuration_is_bounded_and_old_yaml_keeps_defaults() {
    let old: crate::config::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60",
    )
    .unwrap();
    // Master downloads retry by default (3 attempts), also when the block is partly written.
    assert_eq!(old.network.attempts, 3);
    assert_eq!(old.network.retry_delay_ms, 250);
    assert_eq!(old.network.update_timeout_seconds, 600);
    assert!(old.network.proxy_url_env.is_none());
    let partial: crate::config::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60\nnetwork:\n  request_timeout_ms: 5000",
    )
    .unwrap();
    assert_eq!(partial.network.attempts, 3);
    assert_eq!(partial.network.request_timeout_ms, 5_000);
    let single: crate::config::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60\nnetwork:\n  attempts: 1",
    )
    .unwrap();
    assert_eq!(single.network.attempts, 1);
    // A 1.2.3 block that only lowers the retry cap stays valid.
    let capped: crate::master_update::Network =
        yaml_serde::from_str("max_retry_delay_ms: 500").unwrap();
    assert!(capped.validate().is_ok());
    // A written but empty value is an error, not the default.
    for yaml in ["attempts: ~", "request_timeout_ms:"] {
        assert!(
            yaml_serde::from_str::<crate::master_update::Network>(yaml).is_err(),
            "{yaml}"
        );
    }
    // Other network blocks (the resource snapshot `.hash` request) keep one attempt.
    let snapshot: crate::config::ResourceSnapshotConfig =
        yaml_serde::from_str("network:\n  request_timeout_ms: 5000").unwrap();
    assert_eq!(snapshot.network.attempts, 1);
    let snapshot: crate::config::ResourceSnapshotConfig = yaml_serde::from_str("{}").unwrap();
    assert_eq!(snapshot.network.attempts, 1);
    for yaml in [
        "attempts: 0",
        "attempts: 9",
        "request_timeout_ms: 99",
        "connect_timeout_ms: 300001",
        "update_timeout_seconds: 0",
        "retry_delay_ms: 0",
        "max_retry_delay_ms: 1",
        "proxy_authorization_env: AUTH",
        "proxy_url_env: 'bad name'",
    ] {
        let network: crate::master_update::Network = yaml_serde::from_str(yaml).unwrap();
        assert!(network.validate().is_err(), "{yaml}");
    }
    assert!(yaml_serde::from_str::<crate::master_update::Network>("password: ignored").is_err());
}

#[tokio::test]
async fn master_proxy_and_origin_tls_reject_untrusted_certificates() {
    use crate::master_update::MasterUpdater;
    for proxy_tls in [false, true] {
        let (url, rejected) = untrusted_tls_fixture().await;
        let root = tempfile::tempdir().unwrap();
        let direct = cdn_fixture(vec![]).await;
        let game = fixture(vec![Reply::version()]).await;
        let mut cfg = remote_master_config(&direct, root.path());
        let tunnel = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
        let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
        if !proxy_tls {
            cfg.default_cdn_root = url.clone();
            cfg.cdn_credential_env = BTreeMap::from([(url.clone(), reference)]);
        }
        let url_env = format!("MASTER_TLS_PROXY_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&url_env, if proxy_tls { &url } else { &tunnel.url });
        cfg.master_update.as_mut().unwrap().network.proxy_url_env = Some(url_env.clone());
        assert!(MasterUpdater::new(&cfg, client(&game, cfg.clone()))
            .unwrap()
            .update_once()
            .await
            .is_err());
        assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
            .await
            .unwrap()
            .unwrap());
        assert!(direct.received.lock().unwrap().is_empty());
        for request in tunnel.seen.lock().unwrap().iter() {
            assert!(request.starts_with("CONNECT "));
            assert!(!request.to_lowercase().contains("authorization:"));
        }
        std::env::remove_var(url_env);
    }
}

#[tokio::test]
async fn master_update_deadline_includes_waiting_for_another_update() {
    use crate::master_update::{MasterUpdater, UpdateError};
    let root = tempfile::tempdir().unwrap();
    let mut delayed = cdn_reply(remote_master_manifest());
    delayed.delay = Duration::from_secs(3);
    let cdn = cdn_fixture(vec![delayed.clone(), delayed]).await;
    let game = fixture(vec![Reply::version(), Reply::version()]).await;
    let mut cfg = remote_master_config(&cdn, root.path());
    cfg.master_update
        .as_mut()
        .unwrap()
        .network
        .update_timeout_seconds = 1;
    let updater = MasterUpdater::new(&cfg, client(&game, cfg.clone())).unwrap();
    let first = updater.clone();
    let first = tokio::spawn(async move { first.update_once().await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while cdn.received.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let second = tokio::time::timeout(Duration::from_millis(1500), updater.update_once())
        .await
        .unwrap();
    assert!(matches!(second, Err(UpdateError::Timeout)));
    assert!(matches!(first.await.unwrap(), Err(UpdateError::Timeout)));
    assert!(!root.path().join("CURRENT").exists());
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
}

#[tokio::test]
async fn master_proxy_invalid_secrets_fail_before_any_network_request() {
    use crate::master_update::MasterUpdater;
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![]).await;
    let mut cfg = remote_master_config(&cdn, root.path());
    let name = format!("MASTER_INVALID_PROXY_{}", uuid::Uuid::new_v4().simple());
    cfg.master_update.as_mut().unwrap().network.proxy_url_env = Some(name.clone());
    for value in [
        "http://user:private-password@localhost",
        "https://localhost/path",
        "socks5://localhost",
        "https://localhost/?private-token",
        "https://localhost/#private-token",
    ] {
        std::env::set_var(&name, value);
        let error = MasterUpdater::new(&cfg, client(&game, cfg.clone()))
            .err()
            .unwrap()
            .to_string();
        assert_eq!(error, "Master updater configuration is invalid");
    }
    std::env::remove_var(name);
    assert!(MasterUpdater::new(&cfg, client(&game, cfg.clone())).is_err());
    assert!(cdn.received.lock().unwrap().is_empty());
    assert!(game.received.lock().unwrap().is_empty());
}

#[test]
fn application_logging_filters_levels_fields_and_dependency_targets_and_flushes_on_drop() {
    use crate::{
        access_log::{Format, Output, Rotation},
        application_log,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("application.log");
    for _ in 0..2 {
        let config = application_log::Config {
            level: application_log::Level::Info,
            format: Format::Json,
            output: Output::File {
                path: path.clone(),
                rotation: Rotation::Never,
                max_files: 7,
            },
            queue_capacity: 128,
        };
        let (subscriber, guard) = config.subscriber().unwrap();
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!("debug-must-not-appear");
            tracing::info!(target: "reqwest::connect", "dependency-secret-must-not-appear");
            tracing::info!(
                authorization = "credential-must-not-appear",
                body = "body-must-not-appear",
                completed = 7_u64,
                stage = "verify\nforged-line",
                "safe application event"
            );
            tracing::warn!(error_code = "synthetic_failure", "safe failure event");
        });
        drop(guard);
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["fields"]["completed"].as_u64(), Some(7));
    assert_eq!(
        rows[0]["fields"]["stage"].as_str(),
        Some("verify\nforged-line")
    );
    assert_eq!(rows[1]["level"].as_str(), Some("WARN"));
    assert!(!text.contains("must-not-appear"));
    assert!(!text.contains("\nforged-line"));
    assert!(rows
        .iter()
        .all(|row| row["queue_dropped_records"].as_u64() == Some(0)));
}

#[test]
fn application_logging_off_text_bounds_and_invalid_output_are_enforced() {
    use crate::{
        access_log::{Format, Output, Rotation},
        application_log,
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("events.log");
    let mut config = application_log::Config {
        level: application_log::Level::Off,
        format: Format::Text,
        output: Output::File {
            path: path.clone(),
            rotation: Rotation::Never,
            max_files: 3,
        },
        queue_capacity: 32,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    tracing::subscriber::with_default(subscriber, || {
        tracing::error!("off-must-not-appear");
    });
    drop(guard);
    assert!(std::fs::read_to_string(&path).unwrap().is_empty());
    config.level = application_log::Level::Trace;
    let (subscriber, guard) = config.subscriber().unwrap();
    tracing::subscriber::with_default(subscriber, || {
        tracing::trace!(stage = "雪".repeat(2000), "bounded application event");
    });
    drop(guard);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("TRACE"));
    assert!(text.len() < 1400);
    config.queue_capacity = 0;
    assert!(config.validate().is_err());
    config.queue_capacity = 32;
    let blocked = root.path().join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();
    config.output = Output::File {
        path: blocked.join("must-not-appear.log"),
        rotation: Rotation::Never,
        max_files: 3,
    };
    let error = config.subscriber().err().unwrap().to_string();
    assert!(!error.contains("must-not-appear"));
    for yaml in [
        "level: verbose",
        "queue_capacity: 65537",
        "output: {type: stderr, path: ignored}",
        "output: {type: file, path: log, max_files: 0}",
    ] {
        assert!(!yaml_serde::from_str::<application_log::Config>(yaml)
            .is_ok_and(|c| c.validate().is_ok()));
    }
}

#[tokio::test]
async fn asset_job_transport_validates_identity_auth_and_bounded_responses() {
    use crate::asset_jobs::{Client, Error, Operation, Request, Status};
    use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::any, Router};
    use sha2::{Digest, Sha256};
    let id = uuid::Uuid::new_v4().to_string();
    let request = Request {
        region: crate::region::Region::Jp,
        profile: "full".into(),
        operation: Operation::Update,
    };
    let queued = serde_json::json!({"id":id,"request":request,"status":"queued","idempotency_sha256":format!("{:x}",Sha256::digest(b"key-1"))});
    let state = std::sync::Arc::new(std::sync::Mutex::new((
        axum::http::StatusCode::ACCEPTED,
        queued.clone(),
        0u64,
    )));
    let app = Router::new()
        .route(
            "/{*path}",
            any(
                |State(state): State<
                    std::sync::Arc<
                        std::sync::Mutex<(axum::http::StatusCode, serde_json::Value, u64)>,
                    >,
                >,
                 method: axum::http::Method,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-updater-only");
                    assert_eq!(headers["user-agent"], "SiriusClient/test");
                    assert!(!headers.contains_key("proxy-authorization"));
                    assert!(!headers.contains_key("accept-encoding"));
                    if method == axum::http::Method::POST {
                        assert_eq!(headers["idempotency-key"], "key-1");
                        assert_eq!(
                            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["region"],
                            "jp"
                        );
                    }
                    let (status, value, delay) = state.lock().unwrap().clone();
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    (
                        status,
                        [("location", "http://127.0.0.1:1/forbidden")],
                        axum::Json(value),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for value in ["", "  ", "bad\r\nvalue", "客户", &"x".repeat(257)] {
        assert!(Client::new(&root, "fixture-updater-only", true, 200)
            .unwrap()
            .with_user_agent(Some(value))
            .is_err());
    }
    let client = Client::new(&root, "fixture-updater-only", true, 200)
        .unwrap()
        .with_user_agent(Some("SiriusClient/test"))
        .unwrap();
    let job = client.submit(&request, "key-1").await.unwrap();
    assert_eq!(job.id, id);
    assert_eq!(job.status, Status::Queued);
    state.lock().unwrap().0 = axum::http::StatusCode::OK;
    assert_eq!(client.get(&id, &request).await.unwrap().id, id);
    let mut completed = queued.clone();
    completed["status"] = "completed".into();
    completed["outcome"] = serde_json::json!({"verification":{"region":"jp","platform":"iOS","environment":"production","resource_version":"version-1","platform_hash":"hash-1","catalog_sha256":"a".repeat(64),"full_catalog":true,"catalog_verified":true},"export":{"full_export":true,"retained":false,"files":2,"bytes":16},"publication_id":uuid::Uuid::new_v4().to_string()});
    state.lock().unwrap().1 = completed.clone();
    assert!(
        client
            .get(&id, &request)
            .await
            .unwrap()
            .outcome
            .unwrap()
            .verification
            .full_catalog
    );
    for bad in [
        {
            let mut v = completed.clone();
            v["outcome"]["verification"]["region"] = "en".into();
            v
        },
        {
            let mut v = completed.clone();
            v["outcome"]["verification"]["catalog_sha256"] = "not-sha".into();
            v
        },
        {
            let mut v = completed.clone();
            v["status"] = "failed".into();
            v
        },
        {
            let mut v = queued.clone();
            v["id"] = uuid::Uuid::new_v4().to_string().into();
            v
        },
        {
            let mut v = queued.clone();
            v["request"]["profile"] = "other".into();
            v
        },
        serde_json::json!({"padding":"x".repeat(65537)}),
    ] {
        state.lock().unwrap().1 = bad;
        assert!(matches!(
            client.get(&id, &request).await,
            Err(Error::Protocol)
        ));
    }
    *state.lock().unwrap() = (axum::http::StatusCode::ACCEPTED, queued.clone(), 0);
    state.lock().unwrap().1["idempotency_sha256"] = "b".repeat(64).into();
    assert!(matches!(
        client.submit(&request, "key-1").await,
        Err(Error::Protocol)
    ));
    for status in [302, 401, 404, 409, 429, 503] {
        *state.lock().unwrap() = (
            axum::http::StatusCode::from_u16(status).unwrap(),
            serde_json::json!({"secret":"never-forward-this"}),
            0,
        );
        let error = client.submit(&request, "key-1").await.unwrap_err();
        assert!(matches!(error,Error::Status(code) if code==status));
        assert!(!error.to_string().contains("never-forward"));
    }
    *state.lock().unwrap() = (axum::http::StatusCode::OK, queued, 1000);
    assert!(matches!(
        client.get(&id, &request).await,
        Err(Error::Transport)
    ));
    assert!(matches!(
        client.get("../other", &request).await,
        Err(Error::Config)
    ));
    assert!(matches!(
        client.submit(&request, "bad key").await,
        Err(Error::Config)
    ));
    let mut reserved = request.clone();
    reserved.region = crate::region::Region::Cn;
    assert!(matches!(
        client.submit(&reserved, "key-1").await,
        Err(Error::Config)
    ));
    assert!(Client::new(&root, "token", false, 200).is_err());
    for root in [
        "https://user:pass@example.com",
        "https://example.com/path",
        "https://example.com?token=value",
    ] {
        assert!(Client::new(root, "token", false, 200).is_err());
    }
    assert!(Client::new("https://example.com", "token\nsecret", false, 200).is_err());
    server.abort();
}

#[test]
fn asset_outbox_preserves_ambiguous_delivery_and_terminal_identity_across_restart() {
    use crate::{
        asset_jobs::{Operation, Request},
        asset_outbox::{Error, Identity, Outbox, State},
        region::Region,
    };
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "production".into(),
        platform: "iOS".into(),
        resource_version: "version-1".into(),
        platform_hash: "hash-1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: true,
    };
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    assert!(matches!(
        Outbox::open(directory.path(), 2),
        Err(Error::Locked)
    ));
    let key = store.observe(identity.clone()).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    let id = uuid::Uuid::new_v4().to_string();
    assert!(store.acknowledge(&key, &id).is_err());
    store.begin_send(&key).unwrap();
    let sending = store.entries()[&key].state.clone();
    drop(store);
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    assert_eq!(store.entries()[&key].state, sending);
    store.begin_send(&key).unwrap();
    assert_eq!(store.entries()[&key].state, sending);
    store.acknowledge(&key, &id).unwrap();
    assert!(store
        .acknowledge(&key, &uuid::Uuid::new_v4().to_string())
        .is_err());
    assert!(store
        .complete(
            &key,
            &uuid::Uuid::new_v4().to_string(),
            &"b".repeat(64),
            None
        )
        .is_err());
    store.complete(&key, &id, &"b".repeat(64), None).unwrap();
    assert!(store.begin_send(&key).is_err());
    drop(store);
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    assert!(matches!(
        store.entries()[&key].state,
        State::Completed { .. }
    ));
    let mut revised = identity.clone();
    revised.profile_revision = "2".into();
    let second = store.observe(revised).unwrap();
    assert_ne!(second, key);
    store.fail(&second, "job_pruned").unwrap();
    assert!(store.begin_send(&second).is_err());
    let mut next = identity.clone();
    next.resource_version = "version-2".into();
    assert!(matches!(store.observe(next), Err(Error::Full)));
    for variant in 0..6 {
        let mut other = identity.clone();
        match variant {
            0 => other.request.region = Region::En,
            1 => other.destination_sha256 = "c".repeat(64),
            2 => other.request.profile = "subset".into(),
            3 => other.environment = "review".into(),
            4 => other.platform = "Android".into(),
            _ => other.require_full_export = false,
        }
        assert_ne!(identity.key().unwrap(), other.key().unwrap());
    }
}

#[test]
fn asset_outbox_failed_writes_and_corrupt_state_never_acknowledge_dispatch() {
    use crate::{
        asset_jobs::{Operation, Request},
        asset_outbox::{Error, Identity, Outbox, State},
        region::Region,
    };
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "production".into(),
        platform: "iOS".into(),
        resource_version: "version-1".into(),
        platform_hash: "hash-1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    let key = store.observe(identity.clone()).unwrap();
    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(store.begin_send(&key), Err(Error::Storage)));
    assert_eq!(store.entries()[&key].state, State::Pending);
    std::fs::remove_dir(&path).unwrap();
    store.begin_send(&key).unwrap();
    drop(store);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["entries"][&key]["identity"]["resource_version"] = "tampered".into();
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(
        Outbox::open(directory.path(), 2),
        Err(Error::Storage)
    ));
    let mut invalid = identity;
    invalid.request.region = Region::Cn;
    assert!(matches!(invalid.key(), Err(Error::Invalid)));
}

/// Runs `rounds` reconciliations against an updater whose POSTs answer `statuses` in order
/// (202 accepts). Returns the entry's final state, the POST count and the distinct keys sent.
async fn dispatch_submissions(statuses: Vec<u16>, rounds: usize) -> (Value, usize, usize) {
    use crate::asset_dispatch::{Config as DispatchConfig, Target, Worker};
    use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::any, Router};
    use sha2::{Digest, Sha256};
    type Script = Arc<std::sync::Mutex<(std::collections::VecDeque<u16>, Vec<String>)>>;
    let script: Script = Arc::new(std::sync::Mutex::new((statuses.into(), Vec::new())));
    let app = Router::new()
        .route(
            "/{*path}",
            any(
                |State(script): State<Script>, headers: HeaderMap, body: axum::body::Bytes| async move {
                    let mut script = script.lock().unwrap();
                    let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                    script.1.push(key.clone());
                    let status = script.0.pop_front().unwrap_or(500);
                    if status != 202 {
                        let code = axum::http::StatusCode::from_u16(status).unwrap();
                        return (code, "updater detail must-not-leak").into_response();
                    }
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    let job = json!({"id":uuid::Uuid::new_v4().to_string(),"request":request,
                        "status":"queued","idempotency_sha256":format!("{:x}",Sha256::digest(key.as_bytes()))});
                    (axum::http::StatusCode::ACCEPTED, axum::Json(job)).into_response()
                },
            ),
        )
        .with_state(script.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    let token = format!("SIRIUS_DISPATCH_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token, "dispatch-only-token");
    cfg.asset_dispatch = Some(DispatchConfig {
        state_directory: directory.path().join("outbox"),
        interval_seconds: 10,
        request_timeout_ms: 1000,
        history_capacity: 100,
        targets: vec![Target {
            user_agent: None,
            origin,
            token_env: token,
            allow_http: true,
            profile: "full".into(),
            profile_revision: "1".into(),
            require_full_catalog: true,
            require_full_export: true,
            require_publication: false,
        }],
    });
    let mut worker = Worker::new(&cfg, client(&game, cfg.clone())).unwrap();
    worker
        .observe(&crate::resources::ResourceSnapshot {
            schema_version: 2,
            region: crate::region::Region::Jp,
            environment: "release".into(),
            platform: "iOS",
            client_version: "1.0.3".into(),
            protocol_version: "1.0.3".into(),
            master_version: None,
            resource_version: "r1".into(),
            platform_hash: "hash1".into(),
            effective_cdn_root: String::new(),
            credential_ref: String::new(),
            observed_at: chrono::Utc::now(),
            source: "remote",
            catalog_layout: None,
            catalog_url: None,
            bundle_base_url: None,
            cdn_authorization: None,
        })
        .unwrap();
    for _ in 0..rounds {
        worker.reconcile().await.unwrap();
    }
    drop(worker);
    server.abort();
    let ledger: Value = serde_json::from_slice(
        &std::fs::read(directory.path().join("outbox/outbox.json")).unwrap(),
    )
    .unwrap();
    let state = ledger["entries"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["state"]
        .clone();
    if state["state"] == "failed" {
        let key = ledger["entries"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        let mut outbox =
            crate::asset_outbox::Outbox::open(&directory.path().join("outbox"), 100).unwrap();
        let adoptable = outbox
            .adopt(&key, &uuid::Uuid::new_v4().to_string())
            .is_ok();
        assert_eq!(adoptable, state["code"] == "submission_ambiguous");
    }
    let script = script.lock().unwrap();
    let keys: std::collections::HashSet<_> = script.1.iter().collect();
    (state, script.1.len(), keys.len())
}
#[tokio::test]
async fn asset_dispatch_resubmits_busy_refusals_and_fails_definite_rejections() {
    // Busy answers are resubmitted with the same Idempotency-Key until accepted.
    let (state, posts, keys) = dispatch_submissions(vec![429, 503, 202], 3).await;
    assert_eq!(state["state"], "submitted");
    assert_eq!((posts, keys), (3, 1));
    // ... but only a bounded number of times.
    let (state, posts, _) = dispatch_submissions(vec![503; 12], 12).await;
    assert_eq!(
        state,
        json!({"state":"failed","job_id":null,"code":"submission_refused"})
    );
    assert_eq!(posts, 10);
    // A definite rejection is terminal after one POST and is not adoptable.
    for (status, code) in [
        (400, "submission_rejected"),
        (422, "submission_rejected"),
        (401, "submission_unauthorized"),
        (403, "submission_unauthorized"),
        (409, "idempotency_conflict"),
    ] {
        let (state, posts, _) = dispatch_submissions(vec![status], 2).await;
        assert_eq!(state["code"], code, "{status}");
        assert_eq!(posts, 1, "{status}");
    }
    // Other failures may have been accepted: never replayed, left for the operator.
    let (state, posts, _) = dispatch_submissions(vec![502], 2).await;
    assert_eq!(state["code"], "submission_ambiguous");
    assert_eq!(posts, 1);
}
/// A dispatch updater stub plus the configured values the status route must never echo.
struct DispatchStatusHarness {
    cfg: Config,
    directory: tempfile::TempDir,
    secrets: Vec<String>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for DispatchStatusHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}
async fn dispatch_status_harness(updater: axum::Router, capacity: usize) -> DispatchStatusHarness {
    use crate::asset_dispatch::{Config as DispatchConfig, Target};
    use sha2::{Digest, Sha256};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let origin = format!("http://{address}");
    let server = tokio::spawn(async move { axum::serve(listener, updater).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let token_env = format!("SIRIUS_DISPATCH_STATUS_{}", uuid::Uuid::new_v4().simple());
    let token = format!("status-secret-{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, &token);
    let digest = format!(
        "{:x}",
        Sha256::digest(url::Url::parse(&origin).unwrap().as_str().as_bytes())
    );
    let mut cfg = config();
    cfg.asset_dispatch = Some(DispatchConfig {
        state_directory: directory.path().join("outbox"),
        interval_seconds: 10,
        request_timeout_ms: 5000,
        history_capacity: capacity,
        targets: vec![Target {
            user_agent: None,
            origin: origin.clone(),
            token_env: token_env.clone(),
            allow_http: true,
            profile: "full".into(),
            profile_revision: "1".into(),
            require_full_catalog: true,
            require_full_export: true,
            require_publication: false,
        }],
    });
    DispatchStatusHarness {
        cfg,
        directory,
        secrets: vec![
            origin,
            address,
            token,
            token_env,
            digest[..12].to_owned(),
            digest,
            "must-not-leak".into(),
        ],
        server,
    }
}
fn dispatch_status_admin(worker: &crate::asset_dispatch::Worker) -> axum::Router {
    crate::asset_dispatch_admin::router(
        worker.control(),
        "/internal/v1/asset-dispatch",
        "admin".into(),
    )
}
fn dispatch_status_snapshot(resource_version: &str) -> crate::resources::ResourceSnapshot {
    crate::resources::ResourceSnapshot {
        schema_version: 2,
        region: crate::region::Region::Jp,
        environment: "release".into(),
        platform: "iOS",
        client_version: "1.0.3".into(),
        protocol_version: "1.0.3".into(),
        master_version: None,
        resource_version: resource_version.into(),
        platform_hash: "hash1".into(),
        effective_cdn_root: String::new(),
        credential_ref: String::new(),
        observed_at: chrono::Utc::now(),
        source: "remote",
        catalog_layout: None,
        catalog_url: None,
        bundle_base_url: None,
        cdn_authorization: None,
    }
}
/// Reads the status with the internal bearer: always 200 and never echoing `secrets`.
async fn dispatch_status(app: &axum::Router, secrets: &[String]) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::get("/internal/v1/asset-dispatch/status")
                .header("authorization", "Bearer admin")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let raw = response.into_body().collect().await.unwrap().to_bytes();
    let text = std::str::from_utf8(&raw).unwrap();
    for secret in secrets {
        assert!(!text.contains(secret.as_str()), "status echoed a secret");
    }
    serde_json::from_str(text).unwrap()
}
async fn dispatch_status_until(
    app: &axum::Router,
    secrets: &[String],
    done: impl Fn(&Value) -> bool,
) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = dispatch_status(app, secrets).await;
            if done(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("asset dispatch status did not settle")
}
fn dispatch_status_counts(status: &Value, expected: Value) {
    let mut counts = json!({"total":0,"capacity":0,"pending":0,"sending":0,"submitted":0,
        "completed":0,"failed":0,"busy_retrying":0});
    for (key, value) in expected.as_object().unwrap() {
        counts[key] = value.clone();
    }
    assert_eq!(status["entries"], counts);
}
#[tokio::test]
async fn asset_dispatch_status_reports_pending_idle_and_stop_reasons() {
    use crate::asset_dispatch::Worker;
    let h = dispatch_status_harness(axum::Router::new(), 7).await;
    let game = fixture(vec![]).await;
    let gc = client(&game, h.cfg.clone());
    let worker = Worker::new(&h.cfg, gc.clone()).unwrap();
    let app = dispatch_status_admin(&worker);
    let status = dispatch_status(&app, &h.secrets).await;
    assert_eq!(status["status"], "pending");
    for key in [
        "stop_reason",
        "cycle_started_at",
        "last_cycle_at",
        "next_cycle_at",
        "last_observation",
        "last_reconcile",
    ] {
        assert!(status[key].is_null(), "{key}");
    }
    dispatch_status_counts(&status, json!({"capacity":7}));
    assert_eq!(status["failed_by_code"], json!({}));
    for authorization in [None, Some("Bearer wrong"), Some("admin")] {
        let mut request = Request::get("/internal/v1/asset-dispatch/status");
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        let response = app
            .clone()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    let status = dispatch_status_until(&app, &h.secrets, |s| s["status"] == "idle").await;
    assert_eq!(
        status["last_observation"]["result"], "unavailable",
        "{status}"
    );
    assert!(status["last_observation"]["resource_version"].is_null());
    assert_eq!(status["last_reconcile"]["result"], "completed");
    assert_eq!(status["last_reconcile"]["batch"], 0);
    assert_eq!(status["last_reconcile"]["transport_errors"], 0);
    assert!(status["cycle_started_at"].is_null());
    let at = |key: &str| {
        status[key]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    };
    assert_eq!(
        at("next_cycle_at") - at("last_cycle_at"),
        chrono::TimeDelta::seconds(10)
    );
    // A stop during the pause still records the final status.
    stop.send(true).unwrap();
    task.await.unwrap();
    let status = dispatch_status(&app, &h.secrets).await;
    assert_eq!(status["status"], "stopped");
    assert_eq!(status["stop_reason"], "shutdown");
    assert!(status["next_cycle_at"].is_null());
    assert_eq!(status["last_reconcile"]["result"], "completed");
    // A worker dropped without a final status (never run, or its task died) reads as exited.
    let worker = Worker::new(&h.cfg, gc).unwrap();
    let app = dispatch_status_admin(&worker);
    assert_eq!(dispatch_status(&app, &h.secrets).await["status"], "pending");
    drop(worker);
    let status = dispatch_status(&app, &h.secrets).await;
    assert_eq!(status["status"], "stopped");
    assert_eq!(status["stop_reason"], "exited");
}
#[tokio::test]
async fn asset_dispatch_status_answers_while_reconciling() {
    use crate::asset_dispatch::Worker;
    use axum::{http::HeaderMap, response::IntoResponse, routing::any};
    use sha2::{Digest, Sha256};
    let release = Arc::new(tokio::sync::Notify::new());
    let held = release.clone();
    let updater = axum::Router::new().route(
        "/{*path}",
        any(move |headers: HeaderMap, body: axum::body::Bytes| {
            let held = held.clone();
            async move {
                held.notified().await;
                let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                let request: Value = serde_json::from_slice(&body).unwrap();
                let job = json!({"id":uuid::Uuid::new_v4().to_string(),"request":request,
                    "status":"queued","idempotency_sha256":format!("{:x}",Sha256::digest(key.as_bytes()))});
                (axum::http::StatusCode::ACCEPTED, axum::Json(job)).into_response()
            }
        }),
    );
    let h = dispatch_status_harness(updater, 10).await;
    let game = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret")])
    .await;
    let worker = Worker::new(&h.cfg, client(&game, h.cfg.clone())).unwrap();
    let app = dispatch_status_admin(&worker);
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    let status = dispatch_status_until(&app, &h.secrets, |s| s["entries"]["sending"] == 1).await;
    assert_eq!(status["status"], "reconciling");
    assert!(status["cycle_started_at"].is_string());
    assert_eq!(status["last_observation"]["result"], "recorded");
    assert_eq!(status["last_observation"]["resource_version"], "r1");
    // The held POST occupies the worker; the status route does not wait on its queue.
    let status = tokio::time::timeout(Duration::from_secs(1), dispatch_status(&app, &h.secrets))
        .await
        .unwrap();
    assert_eq!(status["status"], "reconciling");
    release.notify_one();
    let status = dispatch_status_until(&app, &h.secrets, |s| s["status"] == "idle").await;
    dispatch_status_counts(&status, json!({"total":1,"capacity":10,"submitted":1}));
    assert_eq!(status["last_reconcile"]["batch"], 1);
    assert_eq!(status["last_reconcile"]["transport_errors"], 0);
    stop.send(true).unwrap();
    task.await.unwrap();
}
#[tokio::test]
async fn asset_dispatch_status_readable_after_storage_stop() {
    use crate::asset_dispatch::Worker;
    let h = dispatch_status_harness(axum::Router::new(), 10).await;
    let game = fixture(vec![]).await;
    let mut worker = Worker::new(&h.cfg, client(&game, h.cfg.clone())).unwrap();
    worker.observe(&dispatch_status_snapshot("r1")).unwrap();
    let app = dispatch_status_admin(&worker);
    // A non-empty directory in place of the ledger fails the next commit on every platform.
    let path = h.directory.path().join("outbox/outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("occupied"), b"x").unwrap();
    let (_stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    let status = dispatch_status_until(&app, &h.secrets, |s| s["status"] == "stopped").await;
    task.await.unwrap();
    assert_eq!(status["stop_reason"], "asset_outbox_storage");
    assert_eq!(status["last_reconcile"]["result"], "storage_failed");
    assert_eq!(status["last_reconcile"]["batch"], 0);
    dispatch_status_counts(&status, json!({"total":1,"capacity":10,"pending":1}));
    assert_eq!(dispatch_status(&app, &h.secrets).await["status"], "stopped");
    let response = app
        .oneshot(
            Request::get("/internal/v1/asset-dispatch/entries")
                .header("authorization", "Bearer admin")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
}
#[tokio::test]
async fn asset_dispatch_status_counts_capacity_and_bucketed_failure_codes() {
    use crate::asset_dispatch::Worker;
    let h = dispatch_status_harness(axum::Router::new(), 2).await;
    {
        let mut store =
            crate::asset_outbox::Outbox::open(&h.directory.path().join("outbox"), 2).unwrap();
        for (version, code) in [("v1", "job_failed"), ("v2", "future_unknown_code")] {
            let key = store
                .observe(crate::asset_outbox::Identity {
                    destination_sha256: "a".repeat(64),
                    request: crate::asset_jobs::Request {
                        region: crate::region::Region::Jp,
                        profile: "full".into(),
                        operation: crate::asset_jobs::Operation::Update,
                    },
                    profile_revision: "1".into(),
                    environment: "release".into(),
                    platform: "iOS".into(),
                    resource_version: version.into(),
                    platform_hash: "hash1".into(),
                    require_full_catalog: true,
                    require_full_export: true,
                    require_publication: false,
                })
                .unwrap();
            store.fail(&key, code).unwrap();
        }
    }
    let game = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret")])
    .await;
    let worker = Worker::new(&h.cfg, client(&game, h.cfg.clone())).unwrap();
    let app = dispatch_status_admin(&worker);
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    let status = dispatch_status_until(&app, &h.secrets, |s| s["status"] == "idle").await;
    assert_eq!(status["last_observation"]["result"], "capacity_exhausted");
    assert!(status["last_observation"]["resource_version"].is_null());
    dispatch_status_counts(&status, json!({"total":2,"capacity":2,"failed":2}));
    assert_eq!(status["failed_by_code"], json!({"job_failed":1,"other":1}));
    assert!(!status.to_string().contains("future_unknown_code"));
    stop.send(true).unwrap();
    task.await.unwrap();
}
#[tokio::test]
async fn asset_dispatch_status_counts_busy_retries_and_transport_errors() {
    use crate::asset_dispatch::Worker;
    use axum::{http::HeaderMap, response::IntoResponse, routing::any};
    use sha2::{Digest, Sha256};
    for (script, after) in [
        (
            vec![429, 202],
            json!({"total":1,"capacity":10,"submitted":1}),
        ),
        (vec![429, 500], json!({"total":1,"capacity":10,"sending":1})),
    ] {
        let script = Arc::new(Mutex::new(std::collections::VecDeque::from(script)));
        let updater = axum::Router::new().route(
            "/{*path}",
            any(move |headers: HeaderMap, body: axum::body::Bytes| {
                let status = script.lock().unwrap().pop_front().unwrap_or(500);
                async move {
                    if status != 202 {
                        let code = axum::http::StatusCode::from_u16(status).unwrap();
                        return (code, "updater detail must-not-leak").into_response();
                    }
                    let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    let job = json!({"id":uuid::Uuid::new_v4().to_string(),"request":request,
                        "status":"queued","idempotency_sha256":format!("{:x}",Sha256::digest(key.as_bytes()))});
                    (axum::http::StatusCode::ACCEPTED, axum::Json(job)).into_response()
                }
            }),
        );
        let h = dispatch_status_harness(updater, 10).await;
        let game = fixture(vec![]).await;
        let mut worker = Worker::new(&h.cfg, client(&game, h.cfg.clone())).unwrap();
        let app = dispatch_status_admin(&worker);
        worker.observe(&dispatch_status_snapshot("r1")).unwrap();
        worker.reconcile().await.unwrap();
        let status = dispatch_status(&app, &h.secrets).await;
        dispatch_status_counts(
            &status,
            json!({"total":1,"capacity":10,"pending":1,"busy_retrying":1}),
        );
        assert_eq!(status["last_reconcile"]["batch"], 1);
        assert_eq!(status["last_reconcile"]["transport_errors"], 0);
        worker.reconcile().await.unwrap();
        let status = dispatch_status(&app, &h.secrets).await;
        dispatch_status_counts(&status, after.clone());
        let transport_errors = usize::from(after["sending"] == 1);
        assert_eq!(
            status["last_reconcile"]["transport_errors"],
            transport_errors
        );
        if transport_errors == 1 {
            // The ambiguous POST is failed, not replayed, and the counter resets per pass.
            worker.reconcile().await.unwrap();
            let status = dispatch_status(&app, &h.secrets).await;
            dispatch_status_counts(&status, json!({"total":1,"capacity":10,"failed":1}));
            assert_eq!(status["failed_by_code"], json!({"submission_ambiguous":1}));
            assert_eq!(status["last_reconcile"]["transport_errors"], 0);
        }
    }
}
#[test]
fn asset_dispatch_failure_codes_cover_worker() {
    let checkout = include_str!("asset_dispatch.rs");
    let known = crate::asset_dispatch::FAILURE_CODES;
    let unique: std::collections::HashSet<_> = known.iter().collect();
    assert_eq!(unique.len(), known.len());
    assert!(!known.contains(&"other"));
    // Windows checkouts are CRLF: check both line endings whatever this checkout uses.
    let crlf = lf(checkout).replace('\n', "\r\n");
    for source in [checkout, crlf.as_str()] {
        let source = &lf(source);
        let mut used = std::collections::HashSet::new();
        let compact: String = source.split_whitespace().collect();
        for literal in compact.split("self.fail(&key,&entry,\"").skip(1) {
            used.insert(literal.split('"').next().unwrap());
        }
        let start = source.find("fn rejected_submission").unwrap();
        let end = start + source[start..].find("\n}\n").unwrap();
        for literal in source[start..end].split("Some(\"").skip(1) {
            used.insert(literal.split('"').next().unwrap());
        }
        // Every persisted literal is known, and no known code is stale.
        assert_eq!(used, known.iter().copied().collect());
    }
}
#[test]
fn outbox_refusal_returns_only_sending_entries_to_pending() {
    use crate::asset_outbox::{Outbox, State};
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 4).unwrap();
    let identity = crate::asset_outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: crate::asset_jobs::Request {
            region: crate::region::Region::Jp,
            profile: "full".into(),
            operation: crate::asset_jobs::Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "production".into(),
        platform: "iOS".into(),
        resource_version: "version-1".into(),
        platform_hash: "hash-1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let key = store.observe(identity).unwrap();
    assert!(store.refused(&key).is_err());
    store.begin_send(&key).unwrap();
    store.refused(&key).unwrap();
    assert_eq!(store.entries()[&key].state, State::Pending);
    store.fail(&key, "submission_refused").unwrap();
    assert!(store.refused(&key).is_err());
}
#[tokio::test]
async fn automatic_asset_dispatch_submits_once_and_reconciles_after_restart() {
    type RemoteState = Arc<std::sync::Mutex<(Option<Value>, usize, bool)>>;
    use crate::asset_dispatch::{Config as DispatchConfig, Target, Worker};
    use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::any, Router};
    use sha2::{Digest, Sha256};
    let directory = tempfile::tempdir().unwrap();
    let remote_state = Arc::new(std::sync::Mutex::new((
        None::<serde_json::Value>,
        0usize,
        false,
    )));
    let app=Router::new().route("/{*path}",any(|State(state):State<RemoteState>,method:axum::http::Method,headers:HeaderMap,body:axum::body::Bytes|async move{
        assert_eq!(headers["authorization"],"Bearer dispatch-only-token");
        assert_eq!(headers["user-agent"], "SiriusClient/dispatch");
        assert!(!headers.contains_key("accept-encoding"));
        let mut state=state.lock().unwrap();
        if method==axum::http::Method::POST {
            state.1+=1;
            let request:Value=serde_json::from_slice(&body).unwrap();
            let key=headers["idempotency-key"].as_bytes();
            state.0=Some(json!({"id":uuid::Uuid::new_v4().to_string(),"request":request,"status":"queued","idempotency_sha256":format!("{:x}",Sha256::digest(key))}));
            return (axum::http::StatusCode::ACCEPTED,axum::Json(state.0.clone().unwrap())).into_response();
        }
        let mut job=state.0.clone().unwrap();
        if state.2 {
            job["status"]="completed".into();
            job["outcome"]=json!({"verification":{"region":"jp","environment":"release","platform":"iOS","resource_version":"r1","platform_hash":"hash1","catalog_sha256":"a".repeat(64),"catalog_verified":true,"full_catalog":true},"export":{"full_export":true,"retained":true,"files":1,"bytes":10},"publication_id":null});
        }
        (axum::http::StatusCode::OK,axum::Json(job)).into_response()
    })).with_state(remote_state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let remote = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let game = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret")])
    .await;
    let mut cfg = config();
    let token = format!("SIRIUS_DISPATCH_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token, "dispatch-only-token");
    cfg.asset_dispatch = Some(DispatchConfig {
        state_directory: directory.path().join("outbox"),
        interval_seconds: 10,
        request_timeout_ms: 1000,
        history_capacity: 100,
        targets: vec![Target {
            user_agent: Some("SiriusClient/dispatch".into()),
            origin,
            token_env: token.clone(),
            allow_http: true,
            profile: "full".into(),
            profile_revision: "1".into(),
            require_full_catalog: true,
            require_full_export: true,
            require_publication: false,
        }],
    });
    let gc = client(&game, cfg.clone());
    let worker = Worker::new(&cfg, gc.clone()).unwrap();
    let admin = crate::asset_dispatch_admin::router(
        worker.control(),
        "/internal/v1/asset-dispatch",
        "admin".into(),
    );
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    let response = admin
        .oneshot(
            Request::get("/internal/v1/asset-dispatch/entries")
                .header("authorization", "Bearer admin")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page["total"], 1);
    let path = directory.path().join("outbox/outbox.json");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            if v["entries"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| v["state"]["state"] == "submitted")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(remote_state.lock().unwrap().1, 1);
    let snapshot = gc.snapshot().await.unwrap();
    assert_eq!(snapshot["stale"], false);
    remote_state.lock().unwrap().2 = true;
    let mut restarted = Worker::new(&cfg, gc.clone()).unwrap();
    restarted.reconcile().await.unwrap();
    restarted.reconcile().await.unwrap();
    let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        value["entries"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()["state"]["state"],
        "completed"
    );
    assert_eq!(remote_state.lock().unwrap().1, 1);
    // A delayed job that processed an older catalog must not complete the new identity.
    let newer = crate::resources::ResourceSnapshot {
        schema_version: 2,
        region: crate::region::Region::Jp,
        environment: "release".into(),
        platform: "iOS",
        client_version: "1.0.3".into(),
        protocol_version: "1.0.3".into(),
        master_version: None,
        resource_version: "r2".into(),
        platform_hash: "hash2".into(),
        effective_cdn_root: String::new(),
        credential_ref: String::new(),
        observed_at: chrono::Utc::now(),
        source: "remote",
        catalog_layout: None,
        catalog_url: None,
        bundle_base_url: None,
        cdn_authorization: None,
    };
    restarted.observe(&newer).unwrap();
    restarted.reconcile().await.unwrap();
    restarted.reconcile().await.unwrap();
    restarted.observe(&newer).unwrap();
    restarted.reconcile().await.unwrap();
    assert_eq!(remote_state.lock().unwrap().1, 2);
    let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(value["entries"]
        .as_object()
        .unwrap()
        .values()
        .any(|v| v["state"]["code"] == "outcome_mismatch"));
    drop(restarted);
    // Crash after persisting sending but before acknowledgement is not a safe replay.
    let mut outbox = crate::asset_outbox::Outbox::open(path.parent().unwrap(), 100).unwrap();
    let mut identity = outbox.entries().values().next().unwrap().identity.clone();
    identity.profile_revision = "ambiguous".into();
    let ambiguous = outbox.observe(identity).unwrap();
    outbox.begin_send(&ambiguous).unwrap();
    drop(outbox);
    let mut restarted = Worker::new(&cfg, gc.clone()).unwrap();
    restarted.reconcile().await.unwrap();
    assert_eq!(remote_state.lock().unwrap().1, 2);
    let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        value["entries"][&ambiguous]["state"]["code"],
        "submission_ambiguous"
    );
    drop(restarted);
    // Adopting a real but unrelated job must never complete this dispatch identity.
    let wrong_id = remote_state.lock().unwrap().0.as_ref().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut outbox = crate::asset_outbox::Outbox::open(path.parent().unwrap(), 100).unwrap();
    outbox.adopt(&ambiguous, &wrong_id).unwrap();
    drop(outbox);
    let mut restarted = Worker::new(&cfg, gc.clone()).unwrap();
    restarted.reconcile().await.unwrap();
    let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        value["entries"][&ambiguous]["state"]["code"],
        "job_identity_mismatch"
    );
    assert_eq!(remote_state.lock().unwrap().1, 2);
    drop(restarted);
    // Archiving a successful old catalog must suppress new POSTs after a fresh worker startup.
    let mut outbox = crate::asset_outbox::Outbox::open(path.parent().unwrap(), 100).unwrap();
    let (archived_key, archived_job) = outbox
        .entries()
        .iter()
        .find_map(|(key, entry)| {
            if let crate::asset_outbox::State::Completed { job_id, .. } = &entry.state {
                Some((key.clone(), job_id.clone()))
            } else {
                None
            }
        })
        .unwrap();
    outbox
        .archive_completed(&archived_key, &archived_job)
        .unwrap();
    drop(outbox);
    let mut restarted = Worker::new(&cfg, gc.clone()).unwrap();
    let mut original = newer.clone();
    original.resource_version = "r1".into();
    original.platform_hash = "hash1".into();
    restarted.observe(&original).unwrap();
    restarted.reconcile().await.unwrap();
    assert_eq!(remote_state.lock().unwrap().1, 2);
    let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(value["entries"].get(&archived_key).is_none());
    drop(restarted);
    cfg.environment = "review".into();
    assert!(Worker::new(&cfg, gc).is_err());
    remote.abort();
    std::env::remove_var(token);
}

#[test]
fn asset_outbox_adoption_recovers_existing_work_without_resetting_history() {
    use crate::{
        asset_jobs::{Operation, Request},
        asset_outbox::{Identity, Outbox, State},
        region::Region,
    };
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "r1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let key = store.observe(identity.clone()).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    assert!(store.adopt(&key, &id).is_err());
    store.begin_send(&key).unwrap();
    store.fail(&key, "submission_ambiguous").unwrap();
    assert!(store.adopt(&key, "../not-a-job").is_err());
    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(store.adopt(&key, &id).is_err());
    assert!(matches!(store.entries()[&key].state, State::Failed { .. }));
    std::fs::remove_dir(&path).unwrap();
    store.adopt(&key, &id).unwrap();
    store.adopt(&key, &id).unwrap();
    assert!(store
        .adopt(&key, &uuid::Uuid::new_v4().to_string())
        .is_err());
    drop(store);
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    assert_eq!(
        store.entries()[&key].state,
        State::Submitted { job_id: id.clone() }
    );
    store.complete(&key, &id, &"b".repeat(64), None).unwrap();
    assert!(store.adopt(&key, &id).is_err());
    let mut other = identity;
    other.resource_version = "r2".into();
    let other = store.observe(other).unwrap();
    store.begin_send(&other).unwrap();
    store
        .acknowledge(&other, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    store.fail(&other, "job_failed").unwrap();
    assert!(store.adopt(&other, &id).is_err());
    assert_eq!(store.entries().len(), 2);
}

#[test]
fn asset_outbox_rotates_blocked_jobs_across_batches_and_restarts() {
    use crate::{
        asset_jobs::{Operation, Request},
        asset_outbox::{Error, Identity, Outbox},
        region::Region,
    };
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "r1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    assert!(store.next_batch(16).unwrap().is_empty());
    assert!(matches!(store.next_batch(0), Err(Error::Invalid)));
    assert!(matches!(store.next_batch(257), Err(Error::Invalid)));
    for i in 0..35 {
        let mut identity = identity.clone();
        identity.resource_version = format!("r{i}");
        let key = store.observe(identity).unwrap();
        store.begin_send(&key).unwrap();
        store
            .acknowledge(&key, &uuid::Uuid::new_v4().to_string())
            .unwrap();
    }
    let first = store.next_batch(16).unwrap();
    assert_eq!(first.len(), 16);
    let expected: Vec<_> = store.entries().keys().cloned().collect();
    assert_eq!(
        first.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        expected[..16]
    );
    drop(store);
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    let second = store.next_batch(16).unwrap();
    assert_eq!(
        second.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        expected[16..32]
    );
    let third = store.next_batch(16).unwrap();
    assert_eq!(third[0].0, expected[32]);
    assert_eq!(third[3].0, expected[0]);
    let visited: std::collections::HashSet<_> = first
        .iter()
        .chain(second.iter())
        .chain(third.iter())
        .map(|(key, _)| key.clone())
        .collect();
    assert_eq!(visited.len(), 35); // None of the jobs had to complete for later work to advance.
    for key in &expected {
        store.fail(key, "job_failed").unwrap();
    }
    assert!(store.next_batch(16).unwrap().is_empty());
    let mut added = identity;
    added.resource_version = "new".into();
    let key = store.observe(added).unwrap();
    assert_eq!(store.next_batch(16).unwrap()[0].0, key);
    let before = std::fs::read(directory.path().join("outbox.json")).unwrap();
    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(store.next_batch(16), Err(Error::Storage)));
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, before).unwrap();
    assert_eq!(store.next_batch(16).unwrap().len(), 1);
}

#[tokio::test]
async fn stale_cache_refresh_is_background_coalesced_and_keeps_public_fields() {
    let mut delayed = ranking_reply(2);
    delayed.delay = Duration::from_millis(300);
    let f = fixture(vec![Reply::version(), ranking_reply(1), delayed]).await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(200);
    if let crate::response_cache::Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cfg.response_cache
    {
        *stale_while_revalidate_ms = 1000;
    }
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    tokio::time::sleep(Duration::from_millis(220)).await;
    let mut calls = Vec::new();
    for _ in 0..12 {
        let c = c.clone();
        calls.push(tokio::spawn(async move {
            c.call(route, json!({"musicId":"1"})).await.unwrap()
        }));
    }
    tokio::time::timeout(Duration::from_millis(200), async {
        for call in calls {
            let value = call.await.unwrap();
            assert_eq!(value["players"][0]["score"], 1);
            assert!(value.get("myRank").is_none());
            assert!(value.get("myScore").is_none());
        }
    })
    .await
    .expect("stale callers must not wait for the session-locked refresh");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
            if value["players"][0]["score"] == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        f.received.lock().unwrap().len(),
        3,
        "one bootstrap, one fill, one refresh"
    );
}

#[tokio::test]
async fn stale_cache_has_a_hard_expiry_and_failure_does_not_extend_it() {
    use crate::response_cache::{Cache, Config};
    let mut cfg = memory_cache(20);
    if let Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cfg
    {
        *stale_while_revalidate_ms = 80;
    }
    let cache = Cache::new(cfg).unwrap();
    cache.put("expiry".into(), &json!({"value": 1})).await;
    assert!(!cache.get_with_state("expiry").await.unwrap().stale);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(cache.get("expiry").await.is_none());
    assert!(cache.get_with_state("expiry").await.unwrap().stale);
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(cache.get_with_state("expiry").await.is_none());

    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        unavailable_reply(),
        ranking_reply(3),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(20);
    if let Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cfg.response_cache
    {
        *stale_while_revalidate_ms = 100;
    }
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        3
    );
    assert_eq!(f.received.lock().unwrap().len(), 4);
}

fn peer_request(identity: crate::peer::Identity, operation: Value) -> Value {
    json!({"request_id":uuid::Uuid::new_v4().to_string(),"identity":identity,"operation":operation})
}
async fn peer_send(app: axum::Router, token: &str, payload: Value) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/internal/v1/peer/query")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&payload).unwrap(),
            ))
            .unwrap(),
    )
    .await
    .unwrap()
}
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
    let app = crate::peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(c.peer_identity().unwrap(), json!({"type":"version"}));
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
    let app = api::router(c.clone(), "api".into(), "internal".into()).merge(crate::peer::router(
        c.clone(),
        "/internal/v1/peer",
        "peer".into(),
    ));
    let request = peer_request(c.peer_identity().unwrap(), json!({"type":"version"}));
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
            Request::builder()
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
        let invalid = peer_request(c.peer_identity().unwrap(), operation);
        assert!(peer_send(app.clone(), "peer", invalid)
            .await
            .status()
            .is_client_error());
    }
    let unsupported = peer_request(c.peer_identity().unwrap(), json!({"type":"servers"}));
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
async fn peer_rejects_stale_protocol_after_reload_before_dispatch() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.protocol_directory = directory.path().into();
    let f = fixture(vec![]).await;
    let c = client(&f, cfg);
    let old = c.peer_identity().unwrap();
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    c.reload_protocol().await.unwrap();
    // This calls the dispatch guard directly: a router's earlier identity check
    // alone is insufficient if a reload activates while admission is queued.
    assert!(matches!(
        c.call_peer(VERSION, json!({}), &old.protocol_sha256).await,
        Err(AppError::PeerIdentityMismatch)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}
#[tokio::test]
async fn peer_deployment_is_opt_in_and_has_independent_region_credentials() {
    use crate::{deployment::DeploymentConfig, region::Region};
    let mut cfg = regional_config(Region::Jp);
    let absent = DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap()
        .router;
    let request = peer_request(
        GameClient::new(cfg.clone())
            .unwrap()
            .peer_identity()
            .unwrap(),
        json!({"type":"version"}),
    );
    assert_eq!(
        peer_send(absent, "peer", request.clone()).await.status(),
        404
    );
    let name = format!("SIRIUS_TEST_PEER_{}", uuid::Uuid::new_v4().simple());
    cfg.peer_token_env = Some(name.clone());
    for token in ["public-jp", "internal-jp", "fixture-cdn-secret", " "] {
        std::env::set_var(&name, token);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    std::env::set_var(&name, "dedicated-peer");
    let app = DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap()
        .router;
    assert_eq!(peer_send(app, "internal-jp", request).await.status(), 401);
    let mut hk = regional_config(Region::Hk);
    hk.peer_token_env = Some(name);
    let multi = crate::deployment::MultiConfig {
        logging: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        tls: None,
        access_log: None,
        http_compression: None,
        regions: BTreeMap::from([("jp".into(), cfg), ("hk".into(), hk)]),
    };
    assert!(DeploymentConfig::Multi(Box::new(multi)).prepare().is_err());
}

#[tokio::test]
async fn peer_global_regions_share_schema_but_never_identity_or_capabilities() {
    use crate::region::Region;
    let f = fixture(vec![]).await;
    let c = client(&f, regional_config(Region::Hk));
    let app = crate::peer::router(c.clone(), "/internal/v1/peer", "hk-peer".into());
    for region in [Region::En, Region::Kr] {
        let mut identity = c.peer_identity().unwrap();
        assert_eq!(region.family(), identity.region.family());
        identity.region = region;
        let request = peer_request(identity, json!({"type":"version"}));
        let reply = body(peer_send(app.clone(), "hk-peer", request).await).await;
        assert_eq!(reply["outcome"]["kind"]["type"], "identity_mismatch");
    }
    let request = peer_request(
        c.peer_identity().unwrap(),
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

#[test]
fn peer_transport_pre_dispatch_statuses_are_exactly_the_executor_rejections() {
    use crate::peer_transport::{Error, PRE_DISPATCH_STATUSES};
    for status in 100..=599 {
        assert_eq!(
            Error::Status(status).rejected_before_dispatch(),
            PRE_DISPATCH_STATUSES.contains(&status)
        );
        // The request was submitted; only the executor's answer proves non-execution.
        assert!(!Error::Status(status).definitely_not_sent());
    }
    for status in [200, 204, 307, 403, 408, 409, 429, 500, 502, 503, 504] {
        assert!(!Error::Status(status).rejected_before_dispatch());
    }
    for error in [Error::Timeout, Error::Transport, Error::Protocol] {
        assert!(!error.rejected_before_dispatch());
    }
}
/// The peer executor as `server::serve` exposes it: access log inside, `json_client_errors`
/// outside.
fn peer_executor_app(c: Arc<GameClient>, directory: &std::path::Path) -> axum::Router {
    let log =
        crate::access_log::AccessLog::new(access_log_config(directory.join("access.log"))).unwrap();
    crate::error::json_client_errors(log.wrap(crate::peer::router(
        c,
        "/internal/v1/peer",
        "peer".into(),
    )))
}
/// Sends every request shape a single-region executor rejects before dispatch and returns the
/// statuses it answered.
async fn peer_rejection_statuses(
    app: axum::Router,
    token: &str,
    identity: crate::peer::Identity,
) -> std::collections::BTreeSet<u16> {
    let path = "/internal/v1/peer/query";
    let bearer = format!("Bearer {token}");
    let valid = peer_request(identity.clone(), json!({"type":"version"}));
    let with = |key: &str, value: Value| {
        let mut request = valid.clone();
        request[key] = value;
        serde_json::to_vec(&request).unwrap()
    };
    let operation =
        |operation: Value| serde_json::to_vec(&peer_request(identity.clone(), operation)).unwrap();
    let json_bytes = serde_json::to_vec(&valid).unwrap();
    let mut oversized = valid.clone();
    oversized["operation"]["padding"] = json!("X".repeat(17000));
    let auth = Some(bearer.as_str());
    let cases = vec![
        ("POST", path, None, true, json_bytes.clone(), 401),
        (
            "POST",
            path,
            Some("Bearer wrong"),
            true,
            json_bytes.clone(),
            401,
        ),
        ("GET", path, auth, false, vec![], 405),
        (
            "POST",
            "/internal/v1/jp/peer/query",
            auth,
            true,
            json_bytes.clone(),
            404,
        ),
        (
            "POST",
            "/internal/v1/peer/other",
            auth,
            true,
            json_bytes.clone(),
            404,
        ),
        ("POST", path, auth, false, json_bytes.clone(), 415),
        ("POST", path, auth, true, b"{\"request_id\":".to_vec(), 400),
        (
            "POST",
            path,
            auth,
            true,
            with("request_id", json!("not-a-uuid")),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            with(
                "request_id",
                json!(uuid::Uuid::new_v4().simple().to_string()),
            ),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"profile","profile_id":0})),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"announcements","tab":3})),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            with("extra", json!("SECRET-INPUT")),
            422,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"rpc","path":VERSION})),
            422,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"profile","profile_id":"SECRET-INPUT"})),
            422,
        ),
        (
            "POST",
            path,
            auth,
            true,
            serde_json::to_vec(&oversized).unwrap(),
            413,
        ),
    ];
    let mut statuses = std::collections::BTreeSet::new();
    for (method, uri, authorization, json_type, bytes, expected) in cases {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        if json_type {
            request = request.header("content-type", "application/json");
        }
        let response = app
            .clone()
            .oneshot(request.body(axum::body::Body::from(bytes)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{method} {uri}");
        let value = body(response).await;
        assert!(value["code"].is_string());
        assert!(!value.to_string().contains("SECRET"));
        statuses.insert(expected);
    }
    statuses
}
#[tokio::test]
async fn peer_executor_non_200_statuses_occur_only_before_dispatch() {
    use crate::{
        deployment::DeploymentConfig, peer_transport::PRE_DISPATCH_STATUSES, region::Region,
    };
    let expected = PRE_DISPATCH_STATUSES
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let directory = tempfile::tempdir().unwrap();
    let f = fixture(vec![]).await;
    let c = client(&f, config());
    let observed = peer_rejection_statuses(
        peer_executor_app(c.clone(), directory.path()),
        "peer",
        c.peer_identity().unwrap(),
    )
    .await;
    // The constant and the executor cannot drift apart.
    assert_eq!(observed, expected);
    assert!(f.received.lock().unwrap().is_empty());

    // The deployed router, with the access log and compression enabled, answers the same.
    let mut cfg = regional_config(Region::Jp);
    let name = format!("SIRIUS_TEST_PEER_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, "dedicated-peer");
    cfg.peer_token_env = Some(name);
    cfg.access_log = Some(access_log_config(directory.path().join("deployed.log")));
    cfg.http_compression = Some(crate::http_compression::Config { enabled: true });
    let identity = GameClient::new(cfg.clone())
        .unwrap()
        .peer_identity()
        .unwrap();
    let app = crate::error::json_client_errors(
        DeploymentConfig::Single(Box::new(cfg))
            .prepare()
            .unwrap()
            .router,
    );
    assert_eq!(
        peer_rejection_statuses(app, "dedicated-peer", identity).await,
        expected
    );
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
    slow.delay = Duration::from_millis(300);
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
        GameClient::set_test_timeout(&mut c, Duration::from_millis(100));
        let request = peer_request(c.peer_identity().unwrap(), operation);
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
    cfg.endpoint = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let c = GameClient::for_test(cfg);
    let request = peer_request(c.peer_identity().unwrap(), json!({"type":"version"}));
    let response = peer_send(peer_executor_app(c, directory.path()), "peer", request).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body(response).await["outcome"]["kind"],
        json!({"type":"transport"})
    );
}

async fn peer_http_server(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}
fn outgoing_peer_request() -> crate::peer::Request {
    serde_json::from_value(peer_request(
        GameClient::new(config()).unwrap().peer_identity().unwrap(),
        json!({"type":"version"}),
    ))
    .unwrap()
}
#[tokio::test]
async fn peer_transport_reaches_real_local_executor_with_exact_scope() {
    use crate::{
        peer_transport::{Client, Error, Policy},
        region::Region,
    };
    let f = fixture(vec![Reply::version()]).await;
    let game = client(&f, config());
    let request: crate::peer::Request = serde_json::from_value(peer_request(
        game.peer_identity().unwrap(),
        json!({"type":"version"}),
    ))
    .unwrap();
    let app = crate::peer::router(game, "/internal/v1/jp/peer", "fixture-peer-only".into());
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
        matches!(response.outcome, crate::peer::Outcome::Success { data } if data["version"] == "master-fixture")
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
async fn peer_transport_rejects_unbound_malformed_and_oversized_replies_without_retry() {
    use crate::{
        peer_transport::{Client, Error, Policy},
        region::Region,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    for case in 0..11 {
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        let app = axum::Router::new().route("/internal/v1/peer/query", axum::routing::post(move |headers: HeaderMap, axum::Json(request): axum::Json<Value>| {
            let counter = counter.clone(); async move {
                counter.fetch_add(1, Ordering::Relaxed);
                assert_eq!(headers["authorization"], "Bearer fixture-peer-only");
                assert_eq!(headers["content-type"], "application/json");
                assert!(!headers.contains_key("accept-encoding"));
                let mut reply = json!({"request_id":request["request_id"],"identity":request["identity"],"observation":crate::client::Observation::default(),"outcome":{"status":"success","data":{"largeId":"9223372036854775807"}}});
                let mut mime = "application/json";
                match case {
                    0 => {},
                    1 => reply["request_id"] = json!(uuid::Uuid::new_v4().to_string()),
                    2 => reply["identity"]["region"] = json!("en"),
                    3 => reply["identity"]["protocol_sha256"] = json!("0".repeat(64)),
                    4 => reply["outcome"] = json!({"status":"failure","kind":{"type":"timeout","extra":"SECRET"}}),
                    5 => reply["outcome"] = json!({"status":"failure","kind":{"type":"game","grpc_status":0}}),
                    6 => reply["outcome"]["data"] = Value::Null,
                    7 => reply["unknown"] = json!("SECRET"),
                    8 => mime = "text/html",
                    9 | 10 => reply["outcome"]["data"]["padding"] = json!("X".repeat(2048)),
                    _ => unreachable!(),
                }
                let bytes = serde_json::to_vec(&reply).unwrap();
                let body = if case == 10 {
                    axum::body::Body::from_stream(stream::iter(bytes.chunks(512).map(|b| Ok::<_, Infallible>(Bytes::copy_from_slice(b))).collect::<Vec<_>>()))
                } else { axum::body::Body::from(bytes) };
                axum::response::Response::builder().header("content-type", mime).body(body).unwrap()
            }
        }));
        let (url, server) = peer_http_server(app).await;
        let policy = Policy {
            max_response_bytes: 1024,
            ..Default::default()
        };
        let transport =
            Client::new(&url, "fixture-peer-only", Region::Jp, false, true, policy).unwrap();
        let result = transport
            .call(
                &outgoing_peer_request(),
                tokio::time::Instant::now() + Duration::from_secs(2),
            )
            .await;
        if case == 0 {
            assert!(
                matches!(result.unwrap().outcome, crate::peer::Outcome::Success { data } if data["largeId"] == "9223372036854775807")
            );
        } else {
            assert!(matches!(result, Err(Error::Protocol)), "case {case}");
        }
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        server.abort();
    }
}
#[tokio::test]
async fn peer_transport_redirect_deadline_and_connection_failures_are_distinct() {
    use crate::{
        peer_transport::{Client, Error, Policy},
        region::Region,
    };
    use futures::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!("http://{}/leak", destination.local_addr().unwrap());
    let (url, server) = peer_http_server(axum::Router::new().route(
        "/internal/v1/peer/query",
        axum::routing::post(move || {
            let redirect = redirect.clone();
            async move {
                axum::response::Response::builder()
                    .status(307)
                    .header("location", redirect)
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        }),
    ))
    .await;
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        true,
        Policy::default(),
    )
    .unwrap();
    let request = outgoing_peer_request();
    assert!(matches!(
        transport
            .call(
                &request,
                tokio::time::Instant::now() + Duration::from_secs(2)
            )
            .await,
        Err(Error::Status(307))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(30), destination.accept())
            .await
            .is_err()
    );
    server.abort();
    for (stalled_body, request_ms, deadline_ms) in [
        (false, 100, 1000),
        (true, 100, 1000),
        (false, 2000, 30),
        (true, 2000, 30),
    ] {
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        let app = axum::Router::new().route(
            "/internal/v1/peer/query",
            axum::routing::post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::Relaxed);
                    if !stalled_body {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    let chunks =
                        stream::once(async { Ok::<_, Infallible>(Bytes::from_static(b"{")) })
                            .chain(stream::once(async {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                Ok::<_, Infallible>(Bytes::from_static(b"}"))
                            }));
                    axum::response::Response::builder()
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from_stream(chunks))
                        .unwrap()
                }
            }),
        );
        let (url, server) = peer_http_server(app).await;
        let policy = Policy {
            connect_timeout_ms: 100,
            request_timeout_ms: request_ms,
            ..Default::default()
        };
        let transport =
            Client::new(&url, "fixture-peer-only", Region::Jp, false, true, policy).unwrap();
        let start = tokio::time::Instant::now();
        let error = transport
            .call(&request, start + Duration::from_millis(deadline_ms))
            .await
            .err()
            .unwrap();
        assert!(matches!(error, Error::Timeout));
        assert!(!error.definitely_not_sent());
        assert!(start.elapsed() < Duration::from_secs(1));
        let error = transport
            .call(
                &request,
                tokio::time::Instant::now() - Duration::from_millis(1),
            )
            .await
            .err()
            .unwrap();
        assert!(matches!(error, Error::NotSent));
        assert!(error.definitely_not_sent());
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        server.abort();
    }
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        true,
        Policy::default(),
    )
    .unwrap();
    // Windows retries a SYN answered by RST before reporting WSAECONNREFUSED, so a refused
    // loopback connection takes about two seconds there instead of failing immediately. Give
    // the call a deadline beyond that and the 5-second connect timeout, so the outcome is
    // decided by the transport's connection failure and never by the overall request deadline.
    let error = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(10),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Connect));
    assert!(error.definitely_not_sent());
}
#[test]
fn peer_transport_configuration_rejects_unscoped_credentials_and_bounds() {
    use crate::{
        peer_transport::{Client, Policy},
        region::Region,
    };
    for origin in [
        "http://example.invalid",
        "https://user:SECRET@example.invalid",
        "https://example.invalid/path",
        "https://example.invalid?q=SECRET",
        "https://example.invalid/#fragment",
        "https://example.invalid\\other",
        " https://example.invalid",
    ] {
        assert!(Client::new(origin, "token", Region::Jp, false, false, Policy::default()).is_err());
    }
    for token in ["", "with space", "bad\r\nvalue"] {
        assert!(Client::new(
            "https://example.invalid",
            token,
            Region::Jp,
            false,
            false,
            Policy::default()
        )
        .is_err());
    }
    assert!(Client::new(
        "https://example.invalid",
        "token",
        Region::Cn,
        false,
        false,
        Policy::default()
    )
    .is_err());
    assert!(Policy {
        max_response_bytes: usize::MAX,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(Policy {
        connect_timeout_ms: 20_001,
        ..Default::default()
    }
    .validate()
    .is_err());
}

#[tokio::test]
async fn peer_transport_tls_rejection_and_mid_body_disconnect_preserve_delivery_uncertainty() {
    use crate::{
        peer_transport::{Client, Error, Policy},
        region::Region,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (url, rejected) = untrusted_tls_fixture().await;
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        false,
        Policy::default(),
    )
    .unwrap();
    let request = outgoing_peer_request();
    let error = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(2),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Connect));
    assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
        .await
        .unwrap()
        .unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{").await.unwrap();
        stream.shutdown().await.unwrap();
    });
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        true,
        Policy::default(),
    )
    .unwrap();
    let error = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(2),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Transport));
    assert!(!error.definitely_not_sent());
    assert!(!error.to_string().contains("fixture-peer-only"));
    server.await.unwrap();
}

fn routing_target(name: &str, origin: String, priority: i32) -> crate::node_routing::TargetConfig {
    let token_env = format!("SIRIUS_ROUTING_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "node-secret");
    crate::node_routing::TargetConfig {
        name: name.into(),
        origin,
        priority,
        token_env,
        regional_paths: false,
        allow_http: true,
    }
}
#[tokio::test]
async fn node_routing_public_system_uses_remote_observation_without_contaminating_local_state() {
    let upstream = fixture(vec![Reply::version()]).await;
    let remote = client(&upstream, config());
    let (url, server) = peer_http_server(crate::peer::router(
        remote,
        "/internal/v1/peer",
        "node-secret".into(),
    ))
    .await;
    let local = fixture(vec![]).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![routing_target("remote", url, 10)],
        ..Default::default()
    });
    let front = client(&local, cfg);
    let app = api::router(front.clone(), "api".into(), "internal".into());
    let result = app
        .oneshot(
            Request::get("/api/v1/system")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(result.status(), 200);
    let value = body(result).await;
    assert_eq!(value["status"], "available");
    assert_eq!(value["observation"]["master_version"], "master-fixture");
    assert!(front.observation().await.master_version.is_none());
    assert!(front.snapshot().await.is_err());
    assert!(local.received.lock().unwrap().is_empty());
    assert_eq!(upstream.received.lock().unwrap().len(), 1);
    server.abort();
}
#[tokio::test]
async fn node_routing_local_account_rejection_fails_over_before_game_dispatch() {
    let upstream = fixture(vec![Reply::version(), empty_profile_reply()]).await;
    let remote = client(&upstream, account_config());
    let (url, server) = peer_http_server(crate::peer::router(
        remote,
        "/internal/v1/peer",
        "node-secret".into(),
    ))
    .await;
    let local = fixture(vec![]).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        targets: vec![routing_target("remote", url, 10)],
        ..Default::default()
    });
    let front = client(&local, cfg);
    assert!(front
        .public_call(crate::peer::Operation::Profile { profile_id: 1 })
        .await
        .is_ok());
    assert!(local.received.lock().unwrap().is_empty());
    assert_eq!(upstream.received.lock().unwrap().len(), 2);
    server.abort();
}
async fn routing_mock(
    name: &'static str,
    mode: Arc<std::sync::atomic::AtomicUsize>,
    seen: Arc<std::sync::atomic::AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::sync::atomic::Ordering;
    peer_http_server(axum::Router::new().route("/internal/v1/peer/query",axum::routing::post(move |axum::Json(request):axum::Json<Value>| {
        let mode=mode.clone();let seen=seen.clone();async move {
            seen.fetch_add(1,Ordering::Relaxed);let mode=mode.load(Ordering::Relaxed);
            if mode==4 {tokio::time::sleep(Duration::from_millis(150)).await;}
            let outcome=match mode {
                1=>json!({"status":"failure","kind":{"type":"transport"}}),
                2=>json!({"status":"failure","kind":{"type":"game","grpc_status":14}}),
                3=>json!({"status":"failure","kind":{"type":"identity_mismatch"}}),
                5=>json!({"status":"failure","kind":{"type":"not_found"}}),
                _=>json!({"status":"success","data":{"node":name,"myRank":99,"myScore":88}}),
            };
            axum::Json(json!({"request_id":request["request_id"],"identity":request["identity"],"observation":crate::client::Observation::default(),"outcome":outcome}))
        }
    }))).await
}
#[tokio::test]
async fn node_routing_not_found_is_terminal_without_failover_or_cooldown() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", Arc::new(AtomicUsize::new(5)), first_seen.clone()).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("second", second, 20),
            routing_target("first", first, 10),
        ],
        failure_threshold: 1,
        cooldown_ms: 60000,
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    for n in 1..=2 {
        assert!(matches!(
            front
                .public_call(crate::peer::Operation::Profile { profile_id: 1 })
                .await,
            Err(AppError::NotFound)
        ));
        // A missing player is an answer, not a node fault: no failover, no cooldown.
        assert_eq!(first_seen.load(Ordering::Relaxed), n);
        assert_eq!(second_seen.load(Ordering::Relaxed), 0);
    }
    a.abort();
    b.abort();
}
#[tokio::test]
async fn node_routing_priorities_cooldown_single_probe_and_terminal_game_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(1));
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), first_seen.clone()).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("second", second, 20),
            routing_target("first", first, 10),
        ],
        failure_threshold: 1,
        cooldown_ms: 100,
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    for _ in 0..2 {
        assert_eq!(
            front
                .public_call(crate::peer::Operation::Version {})
                .await
                .unwrap()["node"],
            "second"
        );
    }
    assert_eq!(first_seen.load(Ordering::Relaxed), 1);
    tokio::time::sleep(Duration::from_millis(120)).await;
    mode.store(4, Ordering::Relaxed);
    let copy = front.clone();
    let probe = tokio::spawn(async move {
        copy.public_call(crate::peer::Operation::Version {})
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while first_seen.load(Ordering::Relaxed) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Another key: identical Version calls would join the probe's execution instead.
    for _ in 0..5 {
        assert_eq!(
            front
                .public_call(crate::peer::Operation::Announcements { tab: 0 })
                .await
                .unwrap()["node"],
            "second"
        );
    }
    assert_eq!(first_seen.load(Ordering::Relaxed), 2);
    assert_eq!(probe.await.unwrap()["node"], "first");
    let previous = second_seen.load(Ordering::Relaxed);
    mode.store(2, Ordering::Relaxed);
    assert!(matches!(
        front.public_call(crate::peer::Operation::Version {}).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(second_seen.load(Ordering::Relaxed), previous);
    assert_eq!(front.node_status()["targets"][0]["failures"], 0);
    a.abort();
    b.abort();
}
#[tokio::test]
async fn node_routing_does_not_replay_ambiguous_authenticated_query_but_can_skip_incompatible_peer()
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(1));
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), first_seen).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("first", first, 0),
            routing_target("second", second, 10),
        ],
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    assert!(matches!(
        front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await,
        Err(AppError::Transport)
    ));
    assert_eq!(second_seen.load(Ordering::Relaxed), 0);
    mode.store(3, Ordering::Relaxed);
    assert_eq!(
        front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await
            .unwrap()["node"],
        "second"
    );
    a.abort();
    b.abort();
}
/// A peer that answers `status` with a body that must never be read or forwarded.
async fn status_mock(
    status: u16,
    seen: Arc<std::sync::atomic::AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    peer_http_server(axum::Router::new().route(
        "/internal/v1/peer/query",
        axum::routing::post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    axum::Json(json!({"secret":"never-forward"})),
                )
            }
        }),
    ))
    .await
}
#[tokio::test]
async fn node_routing_authenticated_read_fails_over_after_pre_dispatch_peer_status() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for &status in crate::peer_transport::PRE_DISPATCH_STATUSES {
        let first_seen = Arc::new(AtomicUsize::new(0));
        let (first, a) = status_mock(status, first_seen.clone()).await;
        let (second, b) = routing_mock(
            "second",
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        let mut cfg = config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            targets: vec![
                routing_target("first", first, 0),
                routing_target("second", second, 10),
            ],
            failure_threshold: 1,
            cooldown_ms: 60000,
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        let result = front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await
            .unwrap();
        assert_eq!(result["node"], "second", "{status}");
        assert_eq!(first_seen.load(Ordering::Relaxed), 1);
        let nodes = front.node_status();
        assert!(!result.to_string().contains("never-forward"));
        assert!(!nodes.to_string().contains("never-forward"));
        // Still a target fault: the node counts it and cools down.
        assert_eq!(nodes["targets"][0]["name"], "first");
        assert_eq!(nodes["targets"][0]["failures"], 1);
        assert!(
            nodes["targets"][0]["cooldown_remaining_ms"]
                .as_u64()
                .unwrap()
                > 0
        );
        a.abort();
        b.abort();
    }
}
#[tokio::test]
async fn node_routing_ambiguous_peer_statuses_stay_terminal_for_authenticated_reads() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for status in [307, 403, 408, 409, 429, 500, 502, 503, 504] {
        let second_seen = Arc::new(AtomicUsize::new(0));
        let (first, a) = status_mock(status, Arc::new(AtomicUsize::new(0))).await;
        let (second, b) =
            routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
        let mut cfg = config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            targets: vec![
                routing_target("first", first, 0),
                routing_target("second", second, 10),
            ],
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        assert!(
            matches!(
                front
                    .public_call(crate::peer::Operation::Profile { profile_id: 1 })
                    .await,
                Err(AppError::Transport)
            ),
            "{status}"
        );
        assert_eq!(second_seen.load(Ordering::Relaxed), 0);
        // Anonymous reads already fail over on any target fault.
        assert_eq!(
            front
                .public_call(crate::peer::Operation::Version {})
                .await
                .unwrap()["node"],
            "second"
        );
        a.abort();
        b.abort();
    }
}
#[tokio::test]
async fn node_routing_real_executor_token_or_path_mismatch_fails_over_to_local() {
    // 401: another credential; 404: the executor serves regional paths only.
    for (prefix, token) in [
        ("/internal/v1/peer", "other-node-secret"),
        ("/internal/v1/jp/peer", "node-secret"),
    ] {
        let upstream = fixture(vec![]).await;
        let remote = client(&upstream, account_config());
        let (url, server) =
            peer_http_server(crate::peer::router(remote, prefix, token.into())).await;
        let local = fixture(vec![Reply::version(), empty_profile_reply()]).await;
        let mut cfg = account_config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: Some(10),
            targets: vec![routing_target("remote", url, 0)],
            ..Default::default()
        });
        let front = client(&local, cfg);
        assert!(front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await
            .is_ok());
        assert!(upstream.received.lock().unwrap().is_empty());
        assert_eq!(local.received.lock().unwrap().len(), 2);
        assert_eq!(front.node_status()["targets"][0]["failures"], 1);
        server.abort();
    }
}
#[tokio::test]
async fn node_routing_total_deadline_stops_before_next_target_and_recovers_admission() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(4));
    let seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), Arc::new(AtomicUsize::new(0))).await;
    let (second, b) = routing_mock("second", Arc::new(AtomicUsize::new(0)), seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("first", first, 0),
            routing_target("second", second, 10),
        ],
        timeout_ms: 100,
        max_inflight: 1,
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    assert!(matches!(
        front.public_call(crate::peer::Operation::Version {}).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    mode.store(0, Ordering::Relaxed);
    assert_eq!(
        front
            .public_call(crate::peer::Operation::Version {})
            .await
            .unwrap()["node"],
        "first"
    );
    a.abort();
    b.abort();
}

#[tokio::test]
async fn node_routing_configuration_and_admin_scope_are_enforced_at_deployment() {
    use crate::{deployment::DeploymentConfig, node_routing, region::Region};
    let mut cfg = regional_config(Region::Jp);
    let target = routing_target("remote", "https://node.example.invalid".into(), 10);
    let token_env = target.token_env.clone();
    cfg.node_routing = Some(node_routing::Config {
        targets: vec![target],
        ..Default::default()
    });
    for bad in ["public-jp", "internal-jp", "fixture-cdn-secret"] {
        std::env::set_var(&token_env, bad);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    std::env::set_var(&token_env, "node-secret");
    let app = DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap()
        .router;
    for (token, status) in [("public-jp", 401), ("internal-jp", 200)] {
        let response = app
            .clone()
            .oneshot(
                Request::get("/internal/v1/nodes")
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            let value = body(response).await;
            assert_eq!(value["targets"][0]["name"], "local");
            assert!(!value.to_string().contains("node-secret"));
            assert!(!value.to_string().contains("example.invalid"));
        }
    }
    let mut hk = regional_config(Region::Hk);
    hk.node_routing = cfg.node_routing.clone();
    let deployment = crate::deployment::MultiConfig {
        logging: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        tls: None,
        access_log: None,
        http_compression: None,
        regions: BTreeMap::from([("jp".into(), cfg.clone()), ("hk".into(), hk)]),
    };
    assert!(DeploymentConfig::Multi(Box::new(deployment))
        .prepare()
        .is_err());
    let mut routing = cfg.node_routing.take().unwrap();
    routing.targets.push(routing.targets[0].clone());
    assert!(routing.validate(Region::Jp).is_err());
    routing.targets.clear();
    routing.local_priority = None;
    assert!(routing.validate(Region::Jp).is_err());
}

#[tokio::test]
async fn node_routing_local_priority_tie_and_incoming_peer_never_forward() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let seen = Arc::new(AtomicUsize::new(0));
    let (url, server) = routing_mock("remote", Arc::new(AtomicUsize::new(0)), seen.clone()).await;
    let local = fixture(vec![Reply::version(), Reply::version()]).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        targets: vec![routing_target("remote", url, 0)],
        ..Default::default()
    });
    let front = client(&local, cfg.clone());
    assert_eq!(
        front
            .public_call(crate::peer::Operation::Version {})
            .await
            .unwrap()["version"],
        "master-fixture"
    );
    cfg.node_routing.as_mut().unwrap().targets[0].priority = -1;
    let front = client(&local, cfg);
    assert_eq!(
        front
            .public_call(crate::peer::Operation::Version {})
            .await
            .unwrap()["node"],
        "remote"
    );
    let app = crate::peer::router(front.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(front.peer_identity().unwrap(), json!({"type":"version"}));
    assert_eq!(peer_send(app, "peer", request).await.status(), 200);
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    assert_eq!(local.received.lock().unwrap().len(), 2);
    server.abort();
}

#[tokio::test]
async fn node_routing_cancelled_request_releases_bounded_admission() {
    use crate::peer::Operation;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Announcements waits for the single admission permit; an identical Version joins the
    // first execution and takes it over when that caller goes away.
    let operations: [fn() -> Operation; 2] = [
        || Operation::Announcements { tab: 0 },
        || Operation::Version {},
    ];
    for second_operation in operations {
        let mode = Arc::new(AtomicUsize::new(4));
        let seen = Arc::new(AtomicUsize::new(0));
        let (url, server) = routing_mock("remote", mode.clone(), seen.clone()).await;
        let mut cfg = config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            max_inflight: 1,
            targets: vec![routing_target("remote", url, 0)],
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        let copy = front.clone();
        let first = tokio::spawn(async move { copy.public_call(Operation::Version {}).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while seen.load(Ordering::Relaxed) < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let copy = front.clone();
        let second = tokio::spawn(async move { copy.public_call(second_operation()).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        mode.store(0, Ordering::Relaxed);
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), second)
                .await
                .unwrap()
                .unwrap()
                .unwrap()["node"],
            "remote"
        );
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        server.abort();
    }
}

#[tokio::test]
async fn node_routing_coalesces_identical_public_reads_into_one_post() {
    use crate::peer::Operation;
    use std::sync::atomic::{AtomicUsize, Ordering};
    for ranking in [false, true] {
        let seen = Arc::new(AtomicUsize::new(0));
        let (url, server) =
            routing_mock("remote", Arc::new(AtomicUsize::new(4)), seen.clone()).await;
        let mut cfg = config();
        cfg.upstream.coalesce_public_reads = ranking;
        // One admission permit and a short deadline: joined callers must not queue for it.
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            max_inflight: 1,
            timeout_ms: 1000,
            targets: vec![routing_target("remote", url, 0)],
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        let calls = (0..10)
            .map(|_| {
                let front = front.clone();
                tokio::spawn(async move {
                    front
                        .public_call(if ranking {
                            Operation::MusicRanking { music_id: 1 }
                        } else {
                            Operation::Version {}
                        })
                        .await
                })
            })
            .collect::<Vec<_>>();
        for call in calls {
            let value = call.await.unwrap().unwrap();
            assert_eq!(value["node"], "remote");
            assert_eq!(value.get("myRank").is_none(), ranking);
            assert_eq!(value.get("myScore").is_none(), ranking);
        }
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        server.abort();
    }
}

#[tokio::test]
async fn node_routing_public_ranking_strips_remote_account_fields() {
    use std::sync::atomic::AtomicUsize;
    let (url, server) = routing_mock(
        "remote",
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![routing_target("remote", url, 0)],
        ..Default::default()
    });
    let app = api::router(
        GameClient::new(cfg).unwrap(),
        "api".into(),
        "internal".into(),
    );
    let response = app
        .oneshot(
            Request::get("/api/v1/songs/1/rankings")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let data = body(response).await;
    assert_eq!(data["node"], "remote");
    assert!(data.get("myRank").is_none());
    assert!(data.get("myScore").is_none());
    server.abort();
}

fn registry_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    crate::master::ImportReceipt,
) {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    let output = root.path().join("output");
    std::fs::create_dir(&input).unwrap();
    let (manifest, decoder, data) = master_fixture();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.join("MasterFixture.bin"), data).unwrap();
    let receipt = crate::master::import_directory(&input, &output, &decoder).unwrap();
    (root, input, output, receipt)
}
fn registry_scope() -> crate::master_registry::Scope {
    crate::master_registry::Scope {
        region: crate::region::Region::Jp,
        environment: "release".into(),
        platform: crate::region::Platform::Ios,
    }
}
#[test]
fn master_registry_indexes_raw_json_and_pins_old_snapshots_across_current_changes() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let document = registry::manifest(&output, None, registry_scope()).unwrap();
    let published: registry::PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
    assert_eq!(published.snapshot, first.snapshot);
    // Independent Python hashlib/json(sort_keys=True, compact separators) vectors.
    assert_eq!(
        published.files[0].sha256,
        "7f991b00bf418634d0afd203936c3d9f49101a11be8818361d0c4e04c8b50be9"
    );
    assert_eq!(
        published.content_sha256,
        "bd6ee90cf8032681e2001c44c481dd3aa2165fb74318496d51c5fe3a39769a71"
    );
    let bytes = include_bytes!("../tests/fixtures/master-synthetic.json");
    assert_eq!(published.files[0].size, bytes.len() as u64);
    assert_eq!(published.files[0].sha256, registry::digest(bytes));
    let (_, decoder, _) = master_fixture();
    let second = master::import_directory(&input, &output, &decoder).unwrap();
    assert_ne!(first.snapshot, second.snapshot);
    let next = registry::manifest(&output, None, registry_scope()).unwrap();
    let next_manifest: registry::PublishedManifest = serde_json::from_slice(&next.bytes).unwrap();
    assert_eq!(published.content_sha256, next_manifest.content_sha256);
    assert_ne!(document.etag, next.etag);
    assert_eq!(
        registry::manifest(&output, Some(&first.snapshot), registry_scope())
            .unwrap()
            .bytes,
        document.bytes
    );
    assert_eq!(
        registry::table(
            &output,
            crate::region::Region::Jp,
            &first.snapshot,
            "MasterFixture",
            &published.files[0].sha256
        )
        .unwrap()
        .bytes,
        bytes
    );
    let mut scope = registry_scope();
    scope.environment = "review".into();
    let other: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, Some(&first.snapshot), scope)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_ne!(published.content_sha256, other.content_sha256);
    let mut source = published.source_manifest.clone();
    source.files[0].name = "MasterManifest.bin".into();
    assert!(master::Manifest::parse(&serde_json::to_vec(&source).unwrap()).is_err());
}
#[test]
fn master_registry_corruption_and_legacy_snapshots_have_explicit_integrity_behavior() {
    use crate::{master, master_registry as registry};
    let (_root, _input, output, receipt) = registry_fixture();
    let path = output.join(&receipt.snapshot);
    let first: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let hash = &first.files[0].sha256;
    std::fs::write(path.join("MasterFixture.json"), b"[]").unwrap();
    assert!(matches!(
        master::read_current(&output, Some("MasterFixture")),
        Err(master::MasterError::Integrity)
    ));
    assert!(registry::table(
        &output,
        crate::region::Region::Jp,
        &receipt.snapshot,
        "MasterFixture",
        hash
    )
    .is_err());
    std::fs::write(
        path.join("MasterFixture.json"),
        include_bytes!("../tests/fixtures/master-synthetic.json"),
    )
    .unwrap();
    std::fs::write(path.join("tables.json"), b"{}").unwrap();
    assert!(registry::manifest(&output, None, registry_scope()).is_err());
    // Missing indexes are the legacy 1.1 format; malformed existing indexes never use that fallback.
    std::fs::remove_file(path.join("tables.json")).unwrap();
    let legacy: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(first.content_sha256, legacy.content_sha256);
    assert!(!path.join("tables.json").exists());
    assert!(registry::table(
        &output,
        crate::region::Region::Jp,
        &receipt.snapshot,
        "MasterFixture",
        hash
    )
    .is_ok());
    std::fs::write(path.join("MasterFixture.json"), b"invalid JSON").unwrap();
    assert!(registry::manifest(&output, None, registry_scope()).is_err());
    // The legacy inventory also validates UTF-8 inside strings, not just JSON structure.
    std::fs::write(path.join("MasterFixture.json"), b"{\"items\":\"\xff\"}").unwrap();
    assert!(matches!(
        registry::manifest(&output, None, registry_scope()),
        Err(master::MasterError::Format)
    ));
}
#[cfg(unix)]
#[test]
fn master_registry_rejects_symbolic_links_and_unlisted_files() {
    use crate::master_registry as registry;
    let (root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let outside = root.path().join("outside.json");
    std::fs::write(&outside, b"[]").unwrap();
    std::fs::remove_file(snapshot.join("MasterFixture.json")).unwrap();
    std::os::unix::fs::symlink(&outside, snapshot.join("MasterFixture.json")).unwrap();
    assert!(registry::table(
        &output,
        crate::region::Region::Jp,
        &receipt.snapshot,
        "MasterFixture",
        &manifest.files[0].sha256
    )
    .is_err());
    assert!(registry::table(
        &output,
        crate::region::Region::Jp,
        &receipt.snapshot,
        "receipt",
        &"0".repeat(64)
    )
    .is_err());
    assert!(registry::manifest(&output, Some("../outside"), registry_scope()).is_err());
    std::os::unix::fs::symlink(&snapshot, output.join("master-link")).unwrap();
    assert!(registry::manifest(&output, Some("master-link"), registry_scope()).is_err());
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    std::os::unix::fs::symlink(&outside, snapshot.join("tables.json")).unwrap();
    assert!(registry::manifest(&output, None, registry_scope()).is_err());
}
#[tokio::test]
async fn master_registry_http_auth_conditional_reads_and_pinned_bytes_work_without_game_calls() {
    let (_root, _input, output, receipt) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let get = |path: &str, token: &str, etag: Option<&str>| {
        let mut request = Request::get(path).header("authorization", format!("Bearer {token}"));
        if let Some(etag) = etag {
            request = request.header("if-none-match", etag);
        }
        request.body(axum::body::Body::empty()).unwrap()
    };
    let path = "/api/v1/master-data/manifest";
    assert_eq!(
        app.clone()
            .oneshot(get(path, "internal", None))
            .await
            .unwrap()
            .status(),
        401
    );
    let response = app.clone().oneshot(get(path, "api", None)).await.unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let manifest = body(response).await;
    assert_eq!(manifest["scope"]["region"], "jp");
    let response = app
        .clone()
        .oneshot(get(path, "api", Some(&etag)))
        .await
        .unwrap();
    assert_eq!(response.status(), 304);
    assert!(response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    let blob = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        receipt.snapshot,
        manifest["files"][0]["sha256"].as_str().unwrap()
    );
    let response = app.clone().oneshot(get(&blob, "api", None)).await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    std::fs::write(
        output.join(&receipt.snapshot).join("MasterFixture.json"),
        b"[]",
    )
    .unwrap();
    assert_eq!(
        app.oneshot(get(&blob, "api", None)).await.unwrap().status(),
        503
    );
    assert!(f.received.lock().unwrap().is_empty());
}

/// GET with an optional If-None-Match; answers (status, headers, body bytes).
async fn conditional_get(
    app: &axum::Router,
    path: &str,
    token: &str,
    if_none_match: Option<&str>,
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::get(path).header("authorization", format!("Bearer {token}"));
    if let Some(value) = if_none_match {
        request = request.header("if-none-match", value);
    }
    let response = app
        .clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}
#[tokio::test]
async fn master_current_reads_revalidate_with_content_etag() {
    let (_root, _input, output, _) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let (status, _, manifest) =
        conditional_get(&app, "/api/v1/master-data/manifest", "api", None).await;
    assert_eq!(status, 200);
    let manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let table = "/api/v1/master-data/tables/MasterFixture";
    let (status, headers, bytes) = conditional_get(&app, table, "api", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        bytes,
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    // The current table ETag equals the pinned table ETag for the same content.
    assert_eq!(
        headers["etag"],
        format!("\"{}\"", manifest["files"][0]["sha256"].as_str().unwrap())
    );
    for path in [table, "/api/v1/master-data"] {
        let (status, headers, bytes) = conditional_get(&app, path, "api", None).await;
        assert_eq!(status, 200);
        let etag = headers["etag"].to_str().unwrap().to_owned();
        assert_eq!(
            etag,
            format!("\"{}\"", crate::master_registry::digest(&bytes))
        );
        for condition in [
            etag.clone(),
            format!("W/{etag}"),
            format!("\"x\", W/{etag}"),
            "*".into(),
        ] {
            let (status, headers, bytes) =
                conditional_get(&app, path, "api", Some(&condition)).await;
            assert_eq!(status, 304, "{path} {condition}");
            assert!(bytes.is_empty());
            assert_eq!(headers["etag"], etag.as_str());
            assert_eq!(headers["x-master-version"], "fixture-v1");
            assert_eq!(headers["cache-control"], "private, no-cache");
            assert_eq!(headers["content-type"], "application/json");
        }
        let (status, _, full) = conditional_get(&app, path, "api", Some("\"0000\"")).await;
        assert_eq!(status, 200);
        assert_eq!(full, bytes);
    }
    // Table lookup and authorization run before any conditional evaluation.
    let missing = "/api/v1/master-data/tables/MasterMissing";
    assert_eq!(
        conditional_get(&app, missing, "api", Some("*")).await.0,
        404
    );
    assert_eq!(
        conditional_get(&app, table, "internal", Some("*")).await.0,
        401
    );
    assert!(f.received.lock().unwrap().is_empty());
}
#[tokio::test]
async fn master_current_conditional_read_never_hides_corruption() {
    use crate::master;
    let (_root, _input, output, receipt) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let table = "/api/v1/master-data/tables/MasterFixture";
    let status_path = "/api/v1/master-data";
    let (_, headers, _) = conditional_get(&app, table, "api", None).await;
    let etag = headers["etag"].to_str().unwrap().to_owned();
    let (_, headers, _) = conditional_get(&app, status_path, "api", None).await;
    let status_etag = headers["etag"].to_str().unwrap().to_owned();
    std::fs::write(
        output.join(&receipt.snapshot).join("MasterFixture.json"),
        b"[]",
    )
    .unwrap();
    assert!(matches!(
        master::read_current(&output, Some("MasterFixture")),
        Err(master::MasterError::Integrity)
    ));
    for condition in [etag.as_str(), "*"] {
        let (status, headers, bytes) = conditional_get(&app, table, "api", Some(condition)).await;
        assert_eq!(status, 503, "{condition}");
        assert!(headers.get("etag").is_none());
        let error: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(error["code"], "master_unavailable");
    }
    // The status document reads no table and still revalidates normally.
    assert_eq!(
        conditional_get(&app, status_path, "api", Some(&status_etag))
            .await
            .0,
        304
    );
    assert_eq!(conditional_get(&app, status_path, "api", None).await.0, 200);
}
#[tokio::test]
async fn master_current_etag_on_legacy_snapshot() {
    let (_root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let table = "/api/v1/master-data/tables/MasterFixture";
    let (status, headers, bytes) = conditional_get(&app, table, "api", None).await;
    assert_eq!(status, 200);
    let etag = headers["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        etag,
        format!("\"{}\"", crate::master_registry::digest(&bytes))
    );
    assert_eq!(
        conditional_get(&app, table, "api", Some(&etag)).await.0,
        304
    );
    // Without an index the ETag follows whatever bytes are read.
    std::fs::write(snapshot.join("MasterFixture.json"), b"[{\"id\":2}]").unwrap();
    let (status, headers, bytes) = conditional_get(&app, table, "api", Some(&etag)).await;
    assert_eq!(status, 200);
    assert_eq!(bytes, b"[{\"id\":2}]");
    assert_eq!(
        headers["etag"],
        format!("\"{}\"", crate::master_registry::digest(b"[{\"id\":2}]"))
    );
    assert_ne!(headers["etag"], etag.as_str());
    assert!(!snapshot.join("tables.json").exists());
}
#[tokio::test]
async fn master_current_etag_follows_current_switch() {
    let (_root, input, output, first) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let table = "/api/v1/master-data/tables/MasterFixture";
    let status_path = "/api/v1/master-data";
    let (_, headers, _) = conditional_get(&app, table, "api", None).await;
    let table_etag = headers["etag"].to_str().unwrap().to_owned();
    let (_, headers, _) = conditional_get(&app, status_path, "api", None).await;
    let status_etag = headers["etag"].to_str().unwrap().to_owned();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "fixture-v2".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let second = crate::master::import_directory(&input, &output, &decoder).unwrap();
    assert_ne!(first.snapshot, second.snapshot);
    // Identical table bytes stay valid, and the 304 carries the new version.
    let (status, headers, _) = conditional_get(&app, table, "api", Some(&table_etag)).await;
    assert_eq!(status, 304);
    assert_eq!(headers["x-master-version"], "fixture-v2");
    assert_eq!(headers["etag"], table_etag.as_str());
    // The status document names the snapshot, so its validator changes.
    let (status, headers, bytes) =
        conditional_get(&app, status_path, "api", Some(&status_etag)).await;
    assert_eq!(status, 200);
    assert_ne!(headers["etag"], status_etag.as_str());
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["version"],
        "fixture-v2"
    );
    // A cross-region snapshot or an invalid pointer is unavailable, never unchanged.
    let receipt_path = output.join(&second.snapshot).join("receipt.json");
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    receipt["region"] = json!("hk");
    std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    for path in [table, status_path] {
        for condition in [table_etag.as_str(), status_etag.as_str(), "*"] {
            assert_eq!(
                conditional_get(&app, path, "api", Some(condition)).await.0,
                503,
                "{path} {condition}"
            );
        }
    }
    std::fs::write(output.join("CURRENT"), "../escape").unwrap();
    for path in [table, status_path] {
        assert_eq!(
            conditional_get(&app, path, "api", Some("*")).await.0,
            503,
            "{path}"
        );
    }
}
#[test]
fn master_current_digest_matches_bytes_and_index_verification() {
    use crate::{master, master_registry as registry};
    let (_root, _input, output, receipt) = registry_fixture();
    for table in [None, Some("MasterFixture")] {
        let document = master::read_current(&output, table).unwrap();
        assert_eq!(document.sha256, registry::digest(&document.bytes));
    }
    let directory = output.join(&receipt.snapshot);
    let manifest =
        master::Manifest::parse(&std::fs::read(directory.join("MasterManifest.json")).unwrap())
            .unwrap();
    let bytes = include_bytes!("../tests/fixtures/master-synthetic.json");
    let size = bytes.len() as u64;
    let hash = registry::digest(bytes);
    let verify = |size: u64, hash: &str| {
        registry::verify_indexed_digest(&directory, &manifest, "MasterFixture", size, hash)
    };
    assert!(verify(size, &hash).is_ok());
    assert!(matches!(
        verify(size + 1, &hash),
        Err(master::MasterError::Integrity)
    ));
    assert!(matches!(
        verify(size, &"0".repeat(64)),
        Err(master::MasterError::Integrity)
    ));
    std::fs::remove_file(directory.join("tables.json")).unwrap();
    assert!(verify(size + 1, &"0".repeat(64)).is_ok());
}
fn json_nested_arrays(depth: usize) -> Vec<u8> {
    ["[".repeat(depth), "]".repeat(depth)].concat().into_bytes()
}
fn json_nested_objects(depth: usize) -> Vec<u8> {
    ["{\"a\":".repeat(depth), "1".into(), "}".repeat(depth)]
        .concat()
        .into_bytes()
}
#[test]
fn master_json_validator_matches_value_parser() {
    use crate::master::validate_json;
    let agree = |bytes: &[u8]| {
        assert_eq!(
            validate_json(bytes).is_ok(),
            serde_json::from_slice::<serde_json::Value>(bytes).is_ok(),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    };
    let mut corpus: Vec<Vec<u8>> = [
        &b"\"\xff\""[..],
        b"{\"\xff\":1}",
        b"\"\\ud800\"",
        b"{\"\\udc00\":1}",
        b"\"\\ud83d\\ude00\"",
        b"1e400",
        b"[-1e400]",
        b"1.7976931348623157e308",
        b"18446744073709551615",
        b"18446744073709551616",
        b"-9223372036854775809",
        b"123456789012345678901234567890",
        b"-0",
        b"{\"a\":1,\"a\":2}",
        b"\"a\x01b\"",
        b"\"\\x\"",
        b"\"\\u12\"",
        b"01",
        b"-",
        b"1.",
        b".5",
        b"NaN",
        b"\xef\xbb\xbf{}",
        b"",
        b" \n\t ",
        b"{} \n",
        b"{} x",
        b"[1,]",
        b"{\"a\":1,}",
        b"{\"a\" 1}",
        b"{1:2}",
        b"[true,false,null]",
        b"tru",
    ]
    .iter()
    .map(|bytes| bytes.to_vec())
    .collect();
    for depth in [127, 128, 129, 200_000] {
        corpus.push(json_nested_arrays(depth));
        corpus.push(json_nested_objects(depth));
    }
    for bytes in &corpus {
        agree(bytes);
    }
    assert!(validate_json(&json_nested_arrays(127)).is_ok());
    assert!(validate_json(&json_nested_objects(127)).is_ok());
    for depth in [128, 200_000] {
        assert!(validate_json(&json_nested_arrays(depth)).is_err());
        assert!(validate_json(&json_nested_objects(depth)).is_err());
    }
    for invalid in [&b"1e400"[..], b"\"\xff\"", b"{\"\xff\":1}", b"\"\\ud800\""] {
        assert!(validate_json(invalid).is_err());
    }
    assert!(validate_json(b"{\"a\":1,\"a\":2}").is_ok());
    // IgnoredAny skips these unchecked; the differential above would catch a regression to it.
    for skipped in [&b"1e400"[..], b"\"\xff\"", b"\"\\ud800\""] {
        assert!(serde_json::from_slice::<serde::de::IgnoredAny>(skipped).is_ok());
    }
    assert!(serde_json::from_slice::<serde::de::IgnoredAny>(&json_nested_arrays(200)).is_ok());
    let inline = br#"{"a":[[1,-2,3.5,-0.0,1e10,2E-3,1.5e+2,0,true,false,null],[]],"s":"x\u00e9\ud83d\ude00\n\"\\\/","o":{"k":{},"l":[{}]},"n":18446744073709551615,"m":-9223372036854775808,"f":1.7976931348623157e308}"#;
    let substitutions = [
        b'"', b'\\', b'{', b'}', b'[', b']', b',', b':', b'0', b'e', b'-', b' ', 0x00, 0xff,
    ];
    for document in [
        &include_bytes!("../tests/fixtures/master-synthetic.json")[..],
        &inline[..],
    ] {
        assert!(validate_json(document).is_ok());
        for end in 0..=document.len() {
            agree(&document[..end]);
        }
        let mut mutated = document.to_vec();
        for position in 0..document.len() {
            for byte in substitutions {
                mutated[position] = byte;
                agree(&mutated);
            }
            mutated[position] = document[position];
        }
    }
}
/// Rewrites MasterFixture.json with `bytes` and makes tables.json list their length and digest.
fn rewrite_indexed_fixture(snapshot: &std::path::Path, bytes: &[u8]) {
    use crate::master_registry as registry;
    std::fs::write(snapshot.join("MasterFixture.json"), bytes).unwrap();
    let mut index: registry::Inventory =
        serde_json::from_slice(&std::fs::read(snapshot.join("tables.json")).unwrap()).unwrap();
    index.files = vec![registry::file("MasterFixture.json".into(), bytes)];
    std::fs::write(
        snapshot.join("tables.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
}
#[test]
fn master_registry_table_intact_trusts_index_only_for_unchanged_polls() {
    use crate::{master::MasterError, master_registry as registry, region::Region};
    let (_root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    let hash = registry::digest(include_bytes!("../tests/fixtures/master-synthetic.json"));
    let read = |hash: &str| {
        registry::table(
            &output,
            Region::Jp,
            &receipt.snapshot,
            "MasterFixture",
            hash,
        )
    };
    let intact = |hash: &str| {
        registry::table_intact(
            &output,
            Region::Jp,
            &receipt.snapshot,
            "MasterFixture",
            hash,
        )
    };
    assert!(read(&hash).is_ok());
    assert!(intact(&hash));
    // Invalid UTF-8 inside a string, with an index that matches it.
    let invalid = b"{\"items\":\"\xff\"}";
    rewrite_indexed_fixture(&snapshot, invalid);
    let invalid_hash = registry::digest(invalid);
    assert!(matches!(read(&invalid_hash), Err(MasterError::Format)));
    assert!(intact(&invalid_hash));
    assert!(!intact(&hash));
    // Bytes that no longer match the index are rejected by both.
    std::fs::write(snapshot.join("MasterFixture.json"), b"{\"items\":[]}").unwrap();
    let other = registry::digest(b"{\"items\":[]}");
    assert!(matches!(read(&other), Err(MasterError::Integrity)));
    assert!(!intact(&other));
    std::fs::write(snapshot.join("MasterFixture.json"), invalid).unwrap();
    // Legacy unindexed snapshots are parsed again.
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    assert!(!intact(&invalid_hash));
    assert!(matches!(read(&invalid_hash), Err(MasterError::Format)));
}
#[test]
fn master_current_table_intact_mirrors_registry() {
    use crate::{
        master::{self, MasterError},
        region::Region,
    };
    let (_root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    let intact = |table: &str, region: Region, version: &str| {
        master::current_table_intact(&output, table, region, version)
    };
    assert!(intact("MasterFixture", Region::Jp, &receipt.version));
    assert!(!intact("MasterFixture", Region::Jp, "other-version"));
    assert!(!intact("MasterFixture", Region::Hk, &receipt.version));
    assert!(!intact("Unlisted", Region::Jp, &receipt.version));
    let invalid = b"{\"items\":\"\xff\"}";
    rewrite_indexed_fixture(&snapshot, invalid);
    // The v1 current read already trusts the index; unchanged polls extend the same trust.
    assert!(master::read_current(&output, Some("MasterFixture")).is_ok());
    assert!(intact("MasterFixture", Region::Jp, &receipt.version));
    assert!(!intact("MasterFixture", Region::Jp, "other-version"));
    std::fs::write(snapshot.join("MasterFixture.json"), b"{\"items\":[]}").unwrap();
    assert!(matches!(
        master::read_current(&output, Some("MasterFixture")),
        Err(MasterError::Integrity)
    ));
    assert!(!intact("MasterFixture", Region::Jp, &receipt.version));
    std::fs::write(snapshot.join("MasterFixture.json"), invalid).unwrap();
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    assert!(!intact("MasterFixture", Region::Jp, &receipt.version));
    std::fs::write(
        snapshot.join("MasterFixture.json"),
        include_bytes!("../tests/fixtures/master-synthetic.json"),
    )
    .unwrap();
    assert!(intact("MasterFixture", Region::Jp, &receipt.version));
}
/// Builds an encrypted Master file whose decrypted, gunzipped body is `body`. The first
/// plaintext block is the skipped header, so CBC can be built backwards from decryption.
fn encrypted_master_body(body: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(body).unwrap();
    let mut plaintext = vec![0u8; 32];
    plaintext.extend(gzip.finish().unwrap());
    let padding = 32 - plaintext.len() % 32;
    plaintext.extend(std::iter::repeat_n(padding as u8, padding));
    let cipher = crate::rijndael::Rijndael256::new(&std::array::from_fn(|i| i as u8));
    let blocks = plaintext.as_chunks::<32>().0;
    let mut ciphertext = vec![[0x5a_u8; 32]; blocks.len()];
    for i in (1..blocks.len()).rev() {
        let decrypted = cipher.decrypt_block(&ciphertext[i]);
        ciphertext[i - 1] = std::array::from_fn(|j| decrypted[j] ^ blocks[i][j]);
    }
    let mut data = vec![0u8; 32];
    data.extend(ciphertext.concat());
    data
}
#[test]
fn master_decoder_rejects_decrypted_bodies_that_are_not_json() {
    use crate::master::{Entry, MasterError};
    let (_, decoder, _) = master_fixture();
    let entry = |data: &[u8]| Entry {
        name: "MasterFixture.bin".into(),
        size: data.len() as u64,
        hash: crate::master_registry::digest(data),
    };
    let valid = encrypted_master_body(b"{\"items\":[]}");
    assert_eq!(
        decoder.decode(&entry(&valid), &valid).unwrap(),
        b"{\"items\":[]}"
    );
    for body in [
        &b"{\"items\":\"\xff\"}"[..],
        b"{\"items\":[1e400]}",
        b"{} x",
    ] {
        let data = encrypted_master_body(body);
        assert!(matches!(
            decoder.decode(&entry(&data), &data),
            Err(MasterError::Format)
        ));
    }
}
#[tokio::test]
async fn master_bundle_rejects_verified_bytes_that_are_not_json() {
    use crate::{error::AppError, master_registry as registry};
    let (_root, _input, output, _receipt) = registry_fixture();
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let permit = || {
        std::sync::Arc::new(tokio::sync::Semaphore::new(1))
            .try_acquire_owned()
            .unwrap()
    };
    let bundle = |manifest: registry::PublishedManifest, bytes: Vec<u8>| {
        crate::master_bundle::build(
            manifest,
            move |_| std::future::ready(Ok::<_, AppError>(bytes.clone())),
            permit(),
        )
    };
    let valid = include_bytes!("../tests/fixtures/master-synthetic.json").to_vec();
    assert!(bundle(manifest.clone(), valid).await.is_ok());
    // Size and digest match the (re-hashed) manifest, but the bytes are not JSON.
    let invalid = b"{\"items\":\"\xff\"}".to_vec();
    let mut forged = manifest;
    forged.files = vec![registry::file("MasterFixture.json".into(), &invalid)];
    forged.content_sha256 = registry::content_hash(
        &forged.scope,
        &forged.source_manifest,
        &registry::Inventory {
            schema_version: 1,
            version: forged.version.clone(),
            files: forged.files.clone(),
        },
    )
    .unwrap();
    assert!(matches!(
        bundle(forged, invalid).await,
        Err(AppError::MasterUnavailable)
    ));
}
#[tokio::test]
async fn master_current_conditional_read_works_on_regional_routes() {
    use crate::{
        deployment::{DeploymentConfig, MultiConfig},
        region::Region,
    };
    let (_root, input, _, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let directory = tempfile::tempdir().unwrap();
    let master = directory.path().join("hk");
    crate::master::import_directory_for_region(&input, &master, &decoder, None, Region::Hk)
        .unwrap();
    let mut hk = regional_config(Region::Hk);
    hk.master_directory = Some(master);
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        regions: BTreeMap::from([("hk".into(), hk)]),
    }));
    let app = deployment.prepare().unwrap().router;
    let path = "/api/v1/hk/master-data/tables/MasterFixture";
    let (status, headers, _) = conditional_get(&app, path, "public-hk", None).await;
    assert_eq!(status, 200);
    let etag = headers["etag"].to_str().unwrap().to_owned();
    let (status, headers, bytes) = conditional_get(&app, path, "public-hk", Some(&etag)).await;
    assert_eq!(status, 304);
    assert!(bytes.is_empty());
    assert_eq!(headers["cache-control"], "private, no-cache");
}

fn master_sync_config(origin: String, output: std::path::PathBuf) -> Config {
    let mut cfg = config();
    cfg.master_directory = Some(output);
    let token_env = format!("SIRIUS_MASTER_SYNC_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "owner-read");
    cfg.master_sync = Some(crate::master_sync::Config {
        origin,
        token_env,
        regional_paths: false,
        allow_http: true,
        interval_seconds: 60,
        timeout_seconds: 5,
        request_timeout_ms: 2000,
    });
    cfg
}
#[tokio::test]
async fn master_sync_installs_reuses_verifies_and_repairs_without_game_credentials() {
    let (_owner_root, input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let app = api::router(
        client(&game, cfg),
        "owner-read".into(),
        "owner-admin".into(),
    )
    .layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let seen = seen.clone();
            async move {
                assert_eq!(request.headers()["authorization"], "Bearer owner-read");
                seen.lock().unwrap().push(request.uri().path().to_owned());
                next.run(request).await
            }
        },
    ));
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let cfg = master_sync_config(origin, consumer.path().join("master"));
    let front = GameClient::new(cfg.clone()).unwrap();
    let sync = crate::master_sync::Syncer::new(&cfg, front.clone()).unwrap();
    let first = sync.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert_eq!(first["downloaded_files"], 1);
    let installed = crate::master::read_current(
        cfg.master_directory.as_ref().unwrap(),
        Some("MasterFixture"),
    )
    .unwrap();
    assert_eq!(
        installed.bytes,
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    calls.lock().unwrap().clear();
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(calls.lock().unwrap().len(), 1);
    let root = cfg.master_directory.as_ref().unwrap();
    let current = crate::master_registry::current_snapshot(root).unwrap();
    std::fs::write(root.join(&current).join("MasterFixture.json"), b"[]").unwrap();
    let repair = sync.update_once().await.unwrap();
    assert_eq!(repair["downloaded_files"], 1);
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "fixture-v2".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    calls.lock().unwrap().clear();
    let update = sync.update_once().await.unwrap();
    assert_eq!(update["receipt"]["version"], "fixture-v2");
    assert_eq!(update["downloaded_files"], 0);
    assert_eq!(update["reused_files"], 1);
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert!(root.join(current).exists());
    assert_eq!(front.master_update_status().await["mode"], "sync");
    assert!(game.received.lock().unwrap().is_empty());
    // A consumer can itself publish the same canonical content under its own snapshot UUID.
    let local: crate::master_registry::PublishedManifest = serde_json::from_slice(
        &crate::master_registry::manifest(root, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(local.content_sha256, update["content_sha256"]);
    server.abort();
}
#[tokio::test]
async fn master_sync_rejects_wrong_scope_and_late_owner_change_preserving_installed_snapshot() {
    for wrong_scope in [true, false] {
        let (_owner_root, input, output, _) = registry_fixture();
        let (_consumer_root, _consumer_input, consumer, _) = registry_fixture();
        let pointer = std::fs::read(consumer.join("CURRENT")).unwrap();
        let (mut initial, decoder, _) = master_fixture();
        initial.version = "fixture-owner-v2".into();
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(&initial).unwrap(),
        )
        .unwrap();
        crate::master::import_directory(&input, &output, &decoder).unwrap();
        let game = fixture(vec![]).await;
        let mut owner = config();
        owner.master_directory = Some(output.clone());
        if wrong_scope {
            owner.environment = "review".into();
        }
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        let app = api::router(client(&game, owner), "owner-read".into(), "admin".into()).layer(
            axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let count = count.clone();
                    let input = input.clone();
                    let output = output.clone();
                    async move {
                        if request.uri().path().ends_with("/manifest")
                            && count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1
                            && !wrong_scope
                        {
                            let (mut manifest, decoder, _) = master_fixture();
                            manifest.version = "fixture-owner-v3".into();
                            std::fs::write(
                                input.join("MasterManifest.json"),
                                serde_json::to_vec(&manifest).unwrap(),
                            )
                            .unwrap();
                            crate::master::import_directory(&input, &output, &decoder).unwrap();
                        }
                        next.run(request).await
                    }
                },
            ),
        );
        let (origin, server) = peer_http_server(app).await;
        let cfg = master_sync_config(origin, consumer.clone());
        let sync =
            crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
        let error = sync.update_once().await.unwrap_err();
        if wrong_scope {
            assert!(matches!(error, crate::master_sync::Error::Integrity));
            assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 1);
        } else {
            assert!(matches!(error, crate::master_sync::Error::Changed));
        }
        assert_eq!(std::fs::read(consumer.join("CURRENT")).unwrap(), pointer);
        assert!(!std::fs::read_dir(&consumer).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".master-sync-")));
        server.abort();
    }
}
#[tokio::test]
async fn master_sync_shutdown_and_corrupted_download_never_publish_and_writer_recovers() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_owner_root, _input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut owner = config();
    owner.master_directory = Some(output);
    let mode = Arc::new(AtomicUsize::new(1));
    let seen = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (flag, count, blocked) = (mode.clone(), seen.clone(), gate.clone());
    let app = api::router(client(&game, owner), "owner-read".into(), "admin".into()).layer(
        axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let flag = flag.clone();
                let count = count.clone();
                let blocked = blocked.clone();
                async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    if flag.load(Ordering::Relaxed) == 1 {
                        let _permit = blocked.acquire().await.unwrap();
                    }
                    if flag.load(Ordering::Relaxed) == 2
                        && request.uri().path().contains("/tables/")
                    {
                        return axum::response::Response::builder()
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from("[]"))
                            .unwrap();
                    }
                    next.run(request).await
                }
            },
        ),
    );
    let (origin, server) = peer_http_server(app).await;
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("consumer");
    let cfg = master_sync_config(origin, output.clone());
    let sync =
        crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sync.clone().run(receiver));
    tokio::time::timeout(Duration::from_secs(2), async {
        while seen.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(!output.join("CURRENT").exists());
    mode.store(2, Ordering::Relaxed);
    gate.add_permits(1);
    assert!(matches!(
        sync.update_once().await,
        Err(crate::master_sync::Error::Integrity)
    ));
    assert!(!output.join("CURRENT").exists());
    mode.store(0, Ordering::Relaxed);
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    server.abort();
}

#[tokio::test]
async fn master_sync_configuration_enforces_scope_policy_and_worker_assembly() {
    use crate::{deployment::DeploymentConfig, region::Region};
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(dir.path().join("consumer"));
    cfg.master_sync =
        master_sync_config("https://owner.example.invalid".into(), dir.path().into()).master_sync;
    let base = cfg.master_sync.clone().unwrap();
    for origin in [
        "http://owner.example.invalid",
        "https://user:pass@owner.example.invalid",
        "https://owner.example.invalid/path",
        "https://owner.example.invalid/?secret=1",
        "https://owner.example.invalid/#fragment",
    ] {
        let mut policy = base.clone();
        policy.allow_http = false;
        policy.origin = origin.into();
        assert!(policy.validate().is_err());
    }
    for (interval, total, request) in [
        (59, 600, 60000),
        (86401, 600, 60000),
        (60, 0, 60000),
        (60, 3601, 60000),
        (60, 600, 99),
        (60, 600, 300001),
    ] {
        let mut policy = base.clone();
        policy.interval_seconds = interval;
        policy.timeout_seconds = total;
        policy.request_timeout_ms = request;
        assert!(policy.validate().is_err());
    }
    let mut missing = cfg.clone();
    missing.master_directory = None;
    assert!(missing.validate().is_err());
    // CN is reserved; Global sync is covered by global_master_pipeline_* tests.
    let mut wrong = cfg.clone();
    wrong.region = Region::Cn;
    assert!(wrong.validate().is_err());
    for token in ["internal-jp", "fixture-cdn-secret"] {
        std::env::set_var(&base.token_env, token);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    std::env::set_var(&base.token_env, "public-jp");
    let prepared = DeploymentConfig::Single(Box::new(cfg)).prepare().unwrap();
    assert_eq!(prepared.syncers.len(), 1);
    assert!(prepared.updaters.is_empty());
    assert!(!dir.path().join("consumer/CURRENT").exists());
}

#[tokio::test]
async fn master_sync_whole_deadline_bounds_stalled_owner_and_preserves_current() {
    let (_root, _input, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let (origin, server) = peer_http_server(axum::Router::new().fallback(|| async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        axum::Json(serde_json::json!({}))
    }))
    .await;
    let mut cfg = master_sync_config(origin, output.clone());
    cfg.master_sync.as_mut().unwrap().timeout_seconds = 1;
    cfg.master_sync.as_mut().unwrap().request_timeout_ms = 5000;
    let syncer =
        crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(
        syncer.update_once().await,
        Err(crate::master_sync::Error::Timeout)
    ));
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    assert!(crate::master::WriterLock::acquire(&output).is_ok());
    server.abort();
}

#[test]
fn master_publication_history_follows_committed_chain_and_retains_reimports() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second = master::import_directory(&input, &output, &decoder).unwrap();
    let orphan = master::import_directory(&input, &output, &decoder).unwrap();
    // Model a directory retained after a failed CURRENT switch: existence alone
    // must not turn it into a committed history entry.
    std::fs::write(output.join("CURRENT"), &second.snapshot).unwrap();
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history.head, second.snapshot);
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.entries[0].snapshot, second.snapshot);
    assert_eq!(history.entries[1].snapshot, first.snapshot);
    assert!(history
        .entries
        .iter()
        .all(|entry| entry.snapshot != orphan.snapshot));
    assert_eq!(
        history.entries[0].content_sha256,
        history.entries[1].content_sha256
    );
    assert!(history
        .entries
        .iter()
        .all(|entry| entry.published_at.is_some() && entry.file_count == 1));
    assert!(!history.has_more);
    assert!(!history.legacy_boundary);
    let bounded = registry::history(&output, registry_scope(), 1).unwrap();
    assert_eq!(bounded.entries.len(), 1);
    assert!(bounded.has_more);
    assert!(registry::history(&output, registry_scope(), 0).is_err());
    assert!(registry::history(&output, registry_scope(), 101).is_err());
    let mut source: Value =
        serde_json::from_slice(&std::fs::read(input.join("MasterManifest.json")).unwrap()).unwrap();
    source["version"] = json!("history-v2");
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&source).unwrap(),
    )
    .unwrap();
    let third = master::import_directory(&input, &output, &decoder).unwrap();
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_ne!(
        history.entries[0].content_sha256,
        history.entries[1].content_sha256
    );
    assert_ne!(
        history.entries[0].content_sha256,
        history.entries[1].content_sha256
    );
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.snapshot.as_str())
            .collect::<Vec<_>>(),
        vec![
            third.snapshot.as_str(),
            second.snapshot.as_str(),
            first.snapshot.as_str()
        ]
    );
    // Historical time is unknown for legacy snapshots; do not infer it from mtimes.
    std::fs::remove_file(output.join(&second.snapshot).join("publication.json")).unwrap();
    let legacy = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(legacy.entries.len(), 2);
    assert!(legacy.legacy_boundary);
    assert!(!legacy.has_more);
    assert!(legacy.entries[1].published_at.is_none());
}

#[test]
fn master_publication_history_rejects_corruption_cycles_and_unsafe_predecessors() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let publication_path = output.join(&first.snapshot).join("publication.json");
    let original = std::fs::read(&publication_path).unwrap();
    for previous in [first.snapshot.as_str(), "../escape", "master-missing"] {
        let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
        record["previous_snapshot"] = json!(previous);
        std::fs::write(&publication_path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(registry::history(&output, registry_scope(), 100).is_err());
    }
    std::fs::write(&publication_path, b"{}").unwrap();
    assert!(registry::history(&output, registry_scope(), 100).is_err());
    std::fs::write(&publication_path, &original).unwrap();
    #[cfg(unix)]
    {
        std::fs::remove_file(&publication_path).unwrap();
        std::os::unix::fs::symlink(
            output.join(&first.snapshot).join("receipt.json"),
            &publication_path,
        )
        .unwrap();
        assert!(registry::history(&output, registry_scope(), 100).is_err());
        std::fs::remove_file(&publication_path).unwrap();
        std::fs::write(&publication_path, &original).unwrap();
    }
    // Invalid existing CURRENT cannot silently create a new history root.
    std::fs::write(output.join("CURRENT"), b"../escape").unwrap();
    assert!(master::import_directory(&input, &output, &decoder).is_err());
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), b"../escape");
    assert_eq!(
        std::fs::read_dir(&output)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("master-"))
            .count(),
        1
    );
}

#[tokio::test]
async fn master_publication_history_http_is_authorized_bounded_and_local() {
    let (_root, _input, output, first) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output);
    let app = api::router(client(&game, cfg), "api".into(), "internal".into());
    for (query, token, expected) in [
        ("", "wrong", 401),
        ("?limit=0", "api", 400),
        ("?limit=101", "api", 400),
        ("?unknown=1", "api", 400),
        ("?limit=1", "api", 200),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/master-data/history{query}"))
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
        if expected == 200 {
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["head"], first.snapshot);
            assert_eq!(value["entries"][0]["snapshot"], first.snapshot);
            assert_eq!(value["scope"]["region"], "jp");
        }
    }
    assert!(game.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_history_pages_follow_commits_across_new_publications_and_reject_orphans() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second = master::import_directory(&input, &output, &decoder).unwrap();
    let orphan = master::import_directory(&input, &output, &decoder).unwrap();
    std::fs::write(output.join("CURRENT"), &second.snapshot).unwrap();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let get = |query: &str, token: &str| {
        Request::get(format!("/api/v1/master-data/history?{query}"))
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get("limit=1", "internal"))
            .await
            .unwrap()
            .status(),
        401
    );
    let response = app.clone().oneshot(get("limit=1", "api")).await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("no-store"));
    let page = body(response).await;
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    assert_eq!(page["entries"][0]["snapshot"], second.snapshot);
    assert_eq!(page["next_before"], second.snapshot);
    assert_eq!(page["has_more"], true);
    let third = master::import_directory(&input, &output, &decoder).unwrap();
    let query = format!("limit=1&before={}", second.snapshot);
    for _ in 0..2 {
        let response = app.clone().oneshot(get(&query, "api")).await.unwrap();
        assert_eq!(response.status(), 200);
        let page = body(response).await;
        assert_eq!(page["head"], third.snapshot);
        assert_eq!(page["entries"].as_array().unwrap().len(), 1);
        assert_eq!(page["entries"][0]["snapshot"], first.snapshot);
        assert_eq!(page["has_more"], false);
        assert!(page["next_before"].is_null());
    }
    let page = registry::history_page(&output, registry_scope(), 1, Some(&first.snapshot)).unwrap();
    assert!(page.entries.is_empty() && !page.has_more && page.next_before.is_none());
    for cursor in [&orphan.snapshot, "master-missing"] {
        assert_eq!(
            app.clone()
                .oneshot(get(&format!("before={cursor}"), "api"))
                .await
                .unwrap()
                .status(),
            404
        );
    }
    for query in [
        "before=",
        "before=..%2Fmaster-x",
        "limit=0",
        "limit=101",
        "unknown=1",
    ] {
        assert_eq!(
            app.clone()
                .oneshot(get(query, "api"))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert!(!registry::valid_history_cursor(&format!(
        "master-{}",
        "a".repeat(129)
    )));
    // Legacy boundaries cannot be crossed by a cursor naming an existing directory.
    std::fs::remove_file(output.join(&second.snapshot).join("publication.json")).unwrap();
    let page =
        registry::history_page(&output, registry_scope(), 1, Some(&second.snapshot)).unwrap();
    assert!(page.entries.is_empty() && page.legacy_boundary && !page.has_more);
    assert!(matches!(
        registry::history_page(&output, registry_scope(), 1, Some(&first.snapshot)),
        Err(master::MasterError::NotFound)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_history_reports_resource_version() {
    use crate::{master, master_registry as registry};
    use axum::body::{to_bytes, Body};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second =
        master::import_directory_with_resource_version(&input, &output, &decoder, Some("asset-7"))
            .unwrap();
    let page = registry::history_page(&output, registry_scope(), 10, None).unwrap();
    assert_eq!(page.entries[0].snapshot, second.snapshot);
    assert_eq!(page.entries[0].resource_version.as_deref(), Some("asset-7"));
    assert_eq!(page.entries[1].snapshot, first.snapshot);
    assert!(page.entries[1].resource_version.is_none());
    let check = |body: &Value| {
        let entries = body["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["resource_version"], "asset-7");
        // Serialized as an explicit null, like `published_at`.
        assert!(entries[1]
            .as_object()
            .unwrap()
            .get("resource_version")
            .unwrap()
            .is_null());
    };
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let response = app
        .oneshot(
            Request::get("/api/v1/master-data/history")
                .header("authorization", "Bearer api")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    check(&body(response).await);
    let registry = standalone_registry_config(output.clone())
        .prepare()
        .unwrap()
        .router;
    let response = registry
        .oneshot(
            Request::get("/api/v1/master-data/history")
                .header("authorization", "Bearer owner-read")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(body["backend"], "files");
    check(&body["history"]);
    assert!(f.received.lock().unwrap().is_empty());
}

#[test]
fn master_history_pagination_reads_more_than_one_hundred_installations_without_gaps() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let mut expected = vec![first.snapshot];
    for _ in 0..104 {
        expected.push(
            master::import_directory(&input, &output, &decoder)
                .unwrap()
                .snapshot,
        );
    }
    expected.reverse();
    let mut before = None;
    let mut actual = Vec::new();
    for page_index in 0..3 {
        let page =
            registry::history_page(&output, registry_scope(), 37, before.as_deref()).unwrap();
        assert_eq!(page.head, expected[0]);
        assert_eq!(page.has_more, page_index < 2);
        assert!(!page.legacy_boundary);
        before = page.next_before;
        actual.extend(page.entries.into_iter().map(|entry| entry.snapshot));
    }
    assert!(before.is_none());
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn master_sync_notifications_are_scoped_coalesced_and_fetch_verified_owner_state() {
    let (_owner_root, input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut owner_config = config();
    owner_config.master_directory = Some(output.clone());
    let (origin, server) = peer_http_server(api::router(
        client(&game, owner_config),
        "owner-read".into(),
        "owner-admin".into(),
    ))
    .await;
    let consumer = tempfile::tempdir().unwrap();
    let mut cfg = master_sync_config(origin, consumer.path().join("master"));
    cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let front = GameClient::new(cfg.clone()).unwrap();
    let app = api::router(front.clone(), "api".into(), "internal".into());
    let hint = json!({"scope":registry_scope(),"content_sha256":"0".repeat(64)});
    let request = |token: &str, value: &Value| {
        Request::post("/internal/v1/master-data/sync")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::to_vec(value).unwrap()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(request("api", &hint))
            .await
            .unwrap()
            .status(),
        401
    );
    for field in ["region", "environment", "platform"] {
        let mut wrong = hint.clone();
        wrong["scope"][field] = json!(match field {
            "region" => "hk",
            "environment" => "review",
            _ => "Android",
        });
        assert_eq!(
            app.clone()
                .oneshot(request("internal", &wrong))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    let mut wrong = hint.clone();
    wrong["content_sha256"] = json!("bad");
    assert_eq!(
        app.clone()
            .oneshot(request("internal", &wrong))
            .await
            .unwrap()
            .status(),
        400
    );
    let mut wrong = hint.clone();
    wrong["origin"] = json!("https://untrusted.invalid");
    assert_eq!(
        app.clone()
            .oneshot(request("internal", &wrong))
            .await
            .unwrap()
            .status(),
        422
    );
    let mut huge = hint.clone();
    huge["content_sha256"] = json!("a".repeat(5000));
    assert_eq!(
        app.clone()
            .oneshot(request("internal", &huge))
            .await
            .unwrap()
            .status(),
        413
    );
    let disabled = api::router(
        GameClient::new(config()).unwrap(),
        "api".into(),
        "internal".into(),
    );
    assert_eq!(
        disabled
            .oneshot(request("internal", &hint))
            .await
            .unwrap()
            .status(),
        503
    );
    for _ in 0..32 {
        assert_eq!(
            app.clone()
                .oneshot(request("internal", &hint))
                .await
                .unwrap()
                .status(),
            202
        );
    }
    tokio::time::timeout(Duration::from_secs(1), front.master_sync_notified())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), front.master_sync_notified())
            .await
            .is_err()
    );
    let sync = crate::master_sync::Syncer::new(&cfg, front.clone()).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(sync.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), async {
        while front.master_update_status().await["status"] != "ready" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "notified-version".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    // The intentionally stale digest is only a hint, never an instruction to install content.
    assert_eq!(
        app.oneshot(request("internal", &hint))
            .await
            .unwrap()
            .status(),
        202
    );
    let local = cfg.master_directory.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = crate::master_registry::manifest(local, None, registry_scope()).unwrap();
            let value: Value = serde_json::from_slice(&current.bytes).unwrap();
            if value["version"] == "notified-version" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(game.received.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn master_notification_delivery_retries_only_unaccepted_content() {
    use crate::{
        master_notify::Target,
        master_registry::Scope,
        region::{Platform, Region},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let app = axum::Router::new().route(
        "/internal/v1/jp/master-data/sync",
        axum::routing::post({
            let count = count.clone();
            let seen = seen.clone();
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let count = count.clone();
                let seen = seen.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer notification-only");
                    assert_eq!(body["scope"]["region"], "jp");
                    seen.lock().await.push(body);
                    let n = count.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "unavailable")
                    } else if n == 1 {
                        // A successful status alone must not acknowledge delivery.
                        (
                            axum::http::StatusCode::ACCEPTED,
                            "{\"status\":\"completed\"}",
                        )
                    } else {
                        (
                            axum::http::StatusCode::ACCEPTED,
                            "{\"status\":\"accepted\"}",
                        )
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let scope = Scope {
        region: Region::Jp,
        environment: "release".into(),
        platform: Platform::Ios,
    };
    let make = || {
        Target::new(
            &origin,
            "notification-only",
            scope.clone(),
            true,
            true,
            1000,
        )
        .unwrap()
    };
    let mut target = make();
    let first = "a".repeat(64);
    let next = "b".repeat(64);
    assert!(target.deliver("invalid").await.is_err());
    assert!(target.deliver(&first).await.is_err());
    assert!(target.deliver(&first).await.is_err());
    // Supersede a failed old hint with current committed content.
    assert!(target.deliver(&next).await.unwrap());
    assert!(!target.deliver(&next).await.unwrap());
    assert_eq!(count.load(Ordering::SeqCst), 3);
    // Delivery state is deliberately transient: restart resends CURRENT.
    assert!(make().deliver(&next).await.unwrap());
    assert_eq!(count.load(Ordering::SeqCst), 4);
    assert_eq!(seen.lock().await[2]["content_sha256"], next);
    assert!(Target::new(
        &origin,
        "notification-only",
        scope.clone(),
        true,
        false,
        1000
    )
    .is_err());
    assert!(Target::new(
        &(origin + "/custom"),
        "notification-only",
        scope,
        true,
        true,
        1000
    )
    .is_err());
    server.abort();
}

#[tokio::test]
async fn master_notification_rejects_redirects_unbounded_and_stalled_replies() {
    use crate::{
        master_notify::Target,
        master_registry::Scope,
        region::{Platform, Region},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().route(
        "/internal/v1/master-data/sync",
        axum::routing::post({
            let mode = mode.clone();
            let calls = calls.clone();
            move || {
                let mode = mode.clone();
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    match mode.load(Ordering::SeqCst) {
                        0 => axum::http::Response::builder()
                            .status(307)
                            .header("location", "/internal/v1/master-data/sync")
                            .body(axum::body::Body::empty())
                            .unwrap(),
                        1 => axum::http::Response::builder()
                            .status(202)
                            .body(axum::body::Body::from("x".repeat(1025)))
                            .unwrap(),
                        2 => axum::http::Response::builder()
                            .status(202)
                            .body(axum::body::Body::from(
                                "{\"status\":\"accepted\",\"extra\":true}",
                            ))
                            .unwrap(),
                        3 => {
                            let stream = futures::stream::once(async {
                                Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"{"))
                            })
                            .chain(futures::stream::pending());
                            axum::http::Response::builder()
                                .status(202)
                                .body(axum::body::Body::from_stream(stream))
                                .unwrap()
                        }
                        _ => axum::http::Response::builder()
                            .status(202)
                            .body(axum::body::Body::from("{\"status\":\"accepted\"}"))
                            .unwrap(),
                    }
                }
            }
        }),
    );
    use futures::StreamExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let scope = Scope {
        region: Region::Jp,
        environment: "release".into(),
        platform: Platform::Ios,
    };
    let mut target = Target::new(&origin, "notify-token", scope, false, true, 200).unwrap();
    let hash = "a".repeat(64);
    for n in 0..4 {
        mode.store(n, Ordering::SeqCst);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            assert!(target.deliver(&hash).await.is_err());
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), n + 1);
    }
    mode.store(4, Ordering::SeqCst);
    assert!(target.deliver(&hash).await.unwrap());
    server.abort();
}

fn notification_policy(origin: String) -> crate::master_notify::Config {
    let token_env = format!("SIRIUS_NOTIFY_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "consumer-admin");
    crate::master_notify::Config {
        targets: vec![crate::master_notify::TargetConfig {
            name: "consumer".into(),
            origin,
            token_env,
            regional_paths: false,
            allow_http: true,
        }],
        interval_seconds: 3600,
        request_timeout_ms: 1000,
    }
}

#[tokio::test]
async fn master_notification_worker_wakes_verified_consumer_after_publication() {
    let (_root, input, output, _) = registry_fixture();
    let mut owner_cfg = config();
    owner_cfg.master_directory = Some(output.clone());
    let owner = GameClient::new(owner_cfg.clone()).unwrap();
    let (origin, owner_server) = peer_http_server(api::router(
        owner.clone(),
        "owner-read".into(),
        "owner-admin".into(),
    ))
    .await;
    let consumer_root = tempfile::tempdir().unwrap();
    let mut cfg = master_sync_config(origin, consumer_root.path().join("master"));
    cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let consumer = GameClient::new(cfg.clone()).unwrap();
    let (origin, consumer_server) = peer_http_server(api::router(
        consumer.clone(),
        "consumer-read".into(),
        "consumer-admin".into(),
    ))
    .await;
    owner_cfg.master_notify = Some(notification_policy(origin));
    let syncer = crate::master_sync::Syncer::new(&cfg, consumer.clone()).unwrap();
    let mut notifier = crate::master_notify::Worker::new(&owner_cfg, owner.clone()).unwrap();
    // Exercise actual receiver acceptance and sender deduplication before worker start.
    assert_eq!(notifier.reconcile().await.unwrap(), 1);
    assert_eq!(notifier.reconcile().await.unwrap(), 0);
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let sync_task = tokio::spawn(syncer.run(receiver.clone()));
    tokio::time::timeout(Duration::from_secs(5), async {
        while consumer.master_update_status().await["status"] != "ready" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let notify_task = tokio::spawn(notifier.run(receiver));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "automatic-notification".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    owner
        .record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = crate::master_registry::manifest(
                cfg.master_directory.as_ref().unwrap(),
                None,
                registry_scope(),
            )
            .unwrap();
            let value: Value = serde_json::from_slice(&current.bytes).unwrap();
            if value["version"] == "automatic-notification" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    for task in [notify_task, sync_task] {
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
    owner_server.abort();
    consumer_server.abort();
}

#[tokio::test]
async fn master_notification_worker_retries_failed_targets_without_rolling_back_or_resending_success(
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (_root, _, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let failures = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let failures = failures.clone();
        let calls = calls.clone();
        move || {
            let failures = failures.clone();
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if failures.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (
                        axum::http::StatusCode::ACCEPTED,
                        "{\"status\":\"accepted\"}",
                    )
                }
            }
        }
    });
    let (origin, bad_server) = peer_http_server(app).await;
    let good_calls = Arc::new(AtomicUsize::new(0));
    let (good_origin, good_server) = peer_http_server(axum::Router::new().fallback({
        let count = good_calls.clone();
        move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::ACCEPTED,
                    "{\"status\":\"accepted\"}",
                )
            }
        }
    }))
    .await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let mut policy = notification_policy(origin);
    let mut good = policy.targets[0].clone();
    good.name = "healthy".into();
    good.origin = good_origin;
    policy.targets.push(good);
    cfg.master_notify = Some(policy);
    let mut worker =
        crate::master_notify::Worker::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    assert!(worker.reconcile().await.is_err());
    assert_eq!(good_calls.load(Ordering::SeqCst), 1);
    failures.store(false, Ordering::SeqCst);
    assert_eq!(worker.reconcile().await.unwrap(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(good_calls.load(Ordering::SeqCst), 1);
    assert_eq!(worker.reconcile().await.unwrap(), 0);
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    // Startup reconciliation and timed retry work without an in-memory signal.
    failures.store(true, Ordering::SeqCst);
    cfg.master_notify.as_mut().unwrap().interval_seconds = 10;
    let fresh =
        crate::master_notify::Worker::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(fresh.run(rx));
    tokio::time::timeout(Duration::from_secs(3), async {
        while good_calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    failures.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(12), async {
        while calls.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(good_calls.load(Ordering::SeqCst), 2);
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    bad_server.abort();
    good_server.abort();
}

#[test]
fn master_notification_configuration_and_deployment_separate_credentials() {
    use crate::{deployment::DeploymentConfig, region::Region};
    let root = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(root.path().join("master"));
    cfg.master_notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let base = cfg.master_notify.clone().unwrap();
    for interval in [0, 9, 3601] {
        let mut bad = cfg.clone();
        bad.master_notify.as_mut().unwrap().interval_seconds = interval;
        assert!(bad.validate().is_err());
    }
    for count in [0, 17] {
        let mut bad = cfg.clone();
        bad.master_notify.as_mut().unwrap().targets = vec![base.targets[0].clone(); count];
        assert!(bad.validate().is_err());
    }
    let mut bad = cfg.clone();
    bad.master_directory = None;
    assert!(bad.validate().is_err());
    let mut bad = cfg.clone();
    bad.master_notify
        .as_mut()
        .unwrap()
        .targets
        .push(base.targets[0].clone());
    assert!(bad.validate().is_err());
    let mut bad = cfg.clone();
    bad.region = Region::Cn;
    assert!(bad.validate().is_err());
    let mut scope = crate::master_registry::Scope {
        region: Region::Hk,
        environment: "release".into(),
        platform: crate::region::Platform::Android,
    };
    assert!(base.validate_policy(&scope).is_ok());
    scope.region = Region::Cn;
    assert!(base.validate_policy(&scope).is_err());
    for value in ["public-jp", "internal-jp", "fixture-cdn-secret"] {
        std::env::set_var(&base.targets[0].token_env, value);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    // Another profile's credentials are protected, even if unrelated to JP Master.
    let other = regional_config(Region::Hk);
    std::env::set_var(&base.targets[0].token_env, "internal-hk");
    assert!(crate::master_notify::validate_tokens(&[&cfg, &other]).is_err());
    std::env::set_var(&base.targets[0].token_env, "consumer-admin");
    let prepared = DeploymentConfig::Single(Box::new(cfg)).prepare().unwrap();
    assert_eq!(prepared.notifiers.len(), 1);
    assert!(!root.path().join("master/CURRENT").exists());
}

#[tokio::test]
async fn master_notification_shutdown_cancels_active_delivery_without_publication_changes() {
    let (_root, _, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let app = axum::Router::new().fallback({
        let entered = entered.clone();
        move || {
            let entered = entered.clone();
            async move {
                entered.notify_one();
                std::future::pending::<axum::http::StatusCode>().await
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let mut policy = notification_policy(origin);
    policy.request_timeout_ms = 30_000;
    cfg.master_notify = Some(policy);
    let worker =
        crate::master_notify::Worker::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    server.abort();
}

#[tokio::test]
async fn asset_dispatch_admin_pages_and_adopts_with_auth_and_durable_transitions() {
    use crate::{
        asset_jobs::{Operation, Request as JobRequest},
        asset_outbox::{Identity, Outbox},
        region::Region,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(dir.path(), 10).unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: JobRequest {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let key = store.observe(identity.clone()).unwrap();
    store.begin_send(&key).unwrap();
    store.fail(&key, "submission_ambiguous").unwrap();
    let mut other = identity;
    other.resource_version = "2".into();
    let pending = store.observe(other).unwrap();
    let (control, mut commands, _) = crate::asset_dispatch_admin::channel(
        crate::asset_dispatch_admin::DispatchStatus::pending(&store, 10),
    );
    let owner = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            crate::asset_dispatch_admin::handle(command, &mut store);
        }
        store
    });
    let app = crate::asset_dispatch_admin::router(
        control,
        "/internal/v1/jp/asset-dispatch",
        "admin".into(),
    );
    let base = "/internal/v1/jp/asset-dispatch/entries";
    let get = |url: &str, token: &str| {
        Request::get(url)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get(base, "public"))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        app.clone()
            .oneshot(get(&format!("{base}?limit=0"), "admin"))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        app.clone()
            .oneshot(get(&format!("{base}?after=invalid"), "admin"))
            .await
            .unwrap()
            .status(),
        400
    );
    let response = app
        .clone()
        .oneshot(get(&format!("{base}?limit=1"), "admin"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let page: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(page["total"], 2);
    let next = page["next_after"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(get(&format!("{base}?limit=1&after={next}"), "admin"))
        .await
        .unwrap();
    let second: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(second["next_after"].is_null());
    assert_ne!(page["entries"][0]["key"], second["entries"][0]["key"]);
    let post = |key: &str, token: &str, body: Value| {
        Request::post(format!("{base}/{key}/adopt"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    };
    let id = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        app.clone()
            .oneshot(post(&key, "public", json!({"job_id":id})))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        app.clone()
            .oneshot(post(&key, "admin", json!({"job_id":"invalid"})))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        app.clone()
            .oneshot(post(&key, "admin", json!({"job_id":id,"submit":true})))
            .await
            .unwrap()
            .status(),
        422
    );
    assert_eq!(
        app.clone()
            .oneshot(post(&pending, "admin", json!({"job_id":id})))
            .await
            .unwrap()
            .status(),
        409
    );
    for _ in 0..2 {
        assert_eq!(
            app.clone()
                .oneshot(post(&key, "admin", json!({"job_id":id})))
                .await
                .unwrap()
                .status(),
            200
        );
    }
    assert_eq!(
        app.clone()
            .oneshot(post(
                &key,
                "admin",
                json!({"job_id":uuid::Uuid::new_v4().to_string()})
            ))
            .await
            .unwrap()
            .status(),
        409
    );
    drop(app);
    let store = owner.await.unwrap();
    assert!(
        matches!(&store.entries()[&key].state, crate::asset_outbox::State::Submitted { job_id } if job_id == &id)
    );
    drop(store);
    let reopened = Outbox::open(dir.path(), 10).unwrap();
    assert!(
        matches!(&reopened.entries()[&key].state, crate::asset_outbox::State::Submitted { job_id } if job_id == &id)
    );
}

#[tokio::test]
async fn asset_dispatch_admin_abandoned_commands_do_not_mutate_after_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::asset_outbox::Outbox::open(dir.path(), 1).unwrap();
    let identity = crate::asset_outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: crate::asset_jobs::Request {
            region: crate::region::Region::Jp,
            profile: "full".into(),
            operation: crate::asset_jobs::Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let key = store.observe(identity).unwrap();
    store.begin_send(&key).unwrap();
    store.fail(&key, "submission_ambiguous").unwrap();
    let (control, mut commands, _) = crate::asset_dispatch_admin::channel(
        crate::asset_dispatch_admin::DispatchStatus::pending(&store, 1),
    );
    let app = crate::asset_dispatch_admin::router(control, "/dispatch", "admin".into());
    let request = Request::post(format!("/dispatch/entries/{key}/adopt"))
        .header("authorization", "Bearer admin")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::to_vec(&json!({"job_id":uuid::Uuid::new_v4().to_string()})).unwrap(),
        ))
        .unwrap();
    // Simulate a reconciliation pass that outlasts the HTTP control deadline.
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 503);
    crate::asset_dispatch_admin::handle(commands.recv().await.unwrap(), &mut store);
    assert!(matches!(
        store.entries()[&key].state,
        crate::asset_outbox::State::Failed { .. }
    ));
    drop(commands);
    let response = app
        .oneshot(
            Request::get("/dispatch/entries")
                .header("authorization", "Bearer admin")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
}

#[tokio::test]
async fn master_content_hash_lookup_is_committed_scoped_and_conditionally_cached() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let initial = registry::manifest(&output, None, registry_scope()).unwrap();
    let initial_value: registry::PublishedManifest =
        serde_json::from_slice(&initial.bytes).unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "second-content".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &output, &decoder).unwrap();
    let latest = master::import_directory(&input, &output, &decoder).unwrap();
    let latest_doc = registry::manifest(&output, None, registry_scope()).unwrap();
    let latest_value: registry::PublishedManifest =
        serde_json::from_slice(&latest_doc.bytes).unwrap();
    let old = registry::manifest_by_hash(&output, registry_scope(), &initial_value.content_sha256)
        .unwrap();
    let old_value: registry::PublishedManifest = serde_json::from_slice(&old.bytes).unwrap();
    assert_eq!(old_value.snapshot, first.snapshot);
    let found = registry::manifest_by_hash(&output, registry_scope(), &latest_value.content_sha256)
        .unwrap();
    assert_eq!(found.bytes, latest_doc.bytes);
    // A fully staged snapshot not in CURRENT's predecessor chain is not published.
    manifest.version = "orphan-content".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &output, &decoder).unwrap();
    let orphan: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    std::fs::write(output.join("CURRENT"), &latest.snapshot).unwrap();
    assert!(matches!(
        registry::manifest_by_hash(&output, registry_scope(), &orphan.content_sha256),
        Err(master::MasterError::NotFound)
    ));
    let mut other_scope = registry_scope();
    other_scope.environment = "review".into();
    assert!(matches!(
        registry::manifest_by_hash(&output, other_scope, &initial_value.content_sha256),
        Err(master::MasterError::NotFound)
    ));
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(
        GameClient::new(cfg).unwrap(),
        "api".into(),
        "internal".into(),
    );
    let get = |hash: &str, token: &str, etag: Option<&str>| {
        let mut request = Request::get(format!("/api/v1/master-data/by-hash/{hash}/manifest"))
            .header("authorization", format!("Bearer {token}"));
        if let Some(etag) = etag {
            request = request.header("if-none-match", etag);
        }
        request.body(axum::body::Body::empty()).unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get(&initial_value.content_sha256, "internal", None))
            .await
            .unwrap()
            .status(),
        401
    );
    for bad in ["bad".to_owned(), "A".repeat(64), "g".repeat(64)] {
        assert_eq!(
            app.clone()
                .oneshot(get(&bad, "api", None))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        app.clone()
            .oneshot(get(&orphan.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        404
    );
    let response = app
        .clone()
        .oneshot(get(&initial_value.content_sha256, "api", None))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "private, no-cache");
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), initial.bytes);
    let response = app
        .clone()
        .oneshot(get(&initial_value.content_sha256, "api", Some(&etag)))
        .await
        .unwrap();
    assert_eq!(response.status(), 304);
    assert!(response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    // Legacy boundaries are explicit: do not discover older directories by scanning disk.
    std::fs::remove_file(output.join(&latest.snapshot).join("publication.json")).unwrap();
    assert_eq!(
        app.clone()
            .oneshot(get(&initial_value.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        app.clone()
            .oneshot(get(&latest_value.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        200
    );
    // Corrupt existing history fails rather than bypassing the history boundary.
    std::fs::write(
        output.join(&latest.snapshot).join("publication.json"),
        b"invalid",
    )
    .unwrap();
    assert_eq!(
        app.oneshot(get(&latest_value.content_sha256, "api", None))
            .await
            .unwrap()
            .status(),
        503
    );
}

#[cfg(unix)]
#[tokio::test]
async fn git_execution_runs_real_git_and_bounds_output_without_error_leaks() {
    use crate::git_process::{run, Error};
    use std::{ffi::OsString, path::Path};
    let directory = tempfile::tempdir().unwrap();
    let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
    run(
        Path::new("git"),
        directory.path(),
        &args(&["init", "--quiet"]),
        Duration::from_secs(5),
        4096,
    )
    .await
    .unwrap();
    let head = run(
        Path::new("git"),
        directory.path(),
        &args(&["symbolic-ref", "HEAD"]),
        Duration::from_secs(5),
        4096,
    )
    .await
    .unwrap();
    assert!(head.starts_with(b"refs/heads/"));
    let error = run(
        Path::new("/bin/sh"),
        directory.path(),
        &args(&["-c", "printf fixture-private-value >&2; exit 1"]),
        Duration::from_secs(2),
        1024,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Failed));
    assert!(!format!("{error:?} {error}").contains("fixture-private-value"));
    // Drain stdout and stderr concurrently; neither pipe may deadlock before the limit.
    for script in [
        "while :; do printf 'abcdefghijklmnopqrstuvwxyz'; done",
        "while :; do printf 'abcdefghijklmnopqrstuvwxyz' >&2; done",
    ] {
        assert!(matches!(
            run(
                Path::new("/bin/sh"),
                directory.path(),
                &args(&["-c", script]),
                Duration::from_secs(2),
                1024
            )
            .await,
            Err(Error::OutputLimit)
        ));
    }
    assert!(matches!(
        run(
            Path::new("git"),
            directory.path(),
            &[],
            Duration::ZERO,
            1024
        )
        .await,
        Err(Error::Config)
    ));
    assert!(matches!(
        run(
            Path::new("missing-git-fixture"),
            directory.path(),
            &[],
            Duration::from_secs(2),
            1024
        )
        .await,
        Err(Error::Spawn)
    ));
}

/// Windows counterpart of the Unix process-group tests. Scripts live in batch files
/// because cmd.exe does not understand the `\"` quoting Rust uses for arguments.
/// A helper started with `start /B` stays in the Job Object and must die with it.
#[cfg(windows)]
#[tokio::test]
async fn git_execution_on_windows_bounds_output_and_contains_helpers() {
    use crate::git_process::{run, Error};
    use std::{ffi::OsString, path::Path};
    let root = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        std::fs::write(root.path().join(name), format!("@echo off\r\n{body}\r\n")).unwrap();
        vec![
            OsString::from("/D"),
            OsString::from("/C"),
            OsString::from(name),
        ]
    };
    run(
        Path::new("git"),
        root.path(),
        &[OsString::from("init"), OsString::from("--quiet")],
        Duration::from_secs(10),
        4096,
    )
    .await
    .unwrap();
    let error = run(
        Path::new("cmd.exe"),
        root.path(),
        &script("fail.cmd", "echo fixture-private-value 1>&2\r\nexit /b 1"),
        Duration::from_secs(5),
        1024,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Failed));
    assert!(!format!("{error:?} {error}").contains("fixture-private-value"));
    for (name, body) in [
        (
            "stdout.cmd",
            ":loop\r\necho abcdefghijklmnopqrstuvwxyz\r\ngoto loop",
        ),
        (
            "stderr.cmd",
            ":loop\r\necho abcdefghijklmnopqrstuvwxyz 1>&2\r\ngoto loop",
        ),
    ] {
        assert!(matches!(
            run(
                Path::new("cmd.exe"),
                root.path(),
                &script(name, body),
                Duration::from_secs(5),
                1024
            )
            .await,
            Err(Error::OutputLimit)
        ));
    }
    // The helper writes `finished` after ~2 s unless the whole tree is terminated.
    script(
        "helper.cmd",
        "ping -n 3 127.0.0.1 >NUL\r\necho survived> finished",
    );
    let parent = script(
        "parent.cmd",
        "start \"\" /B cmd.exe /D /C helper.cmd\r\necho ready> ready\r\nping -n 30 127.0.0.1 >NUL",
    );
    let start = std::time::Instant::now();
    assert!(matches!(
        run(
            Path::new("cmd.exe"),
            root.path(),
            &parent,
            Duration::from_secs(1),
            1024
        )
        .await,
        Err(Error::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(root.path().join("ready").exists());
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!root.path().join("finished").exists());
    std::fs::remove_file(root.path().join("ready")).unwrap();
    let path = root.path().to_owned();
    let owned = parent.clone();
    let task = tokio::spawn(async move {
        run(
            Path::new("cmd.exe"),
            &path,
            &owned,
            Duration::from_secs(60),
            1024,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !root.path().join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!root.path().join("finished").exists());
    // Positive control: the same helper completes when its parent outlives it,
    // proving the negative checks above observed containment, not a broken script.
    let control = script(
        "control.cmd",
        "start \"\" /B cmd.exe /D /C helper.cmd\r\nping -n 6 127.0.0.1 >NUL",
    );
    run(
        Path::new("cmd.exe"),
        root.path(),
        &control,
        Duration::from_secs(30),
        1024,
    )
    .await
    .unwrap();
    assert!(std::fs::read_to_string(root.path().join("finished"))
        .unwrap()
        .starts_with("survived"));
}

#[cfg(unix)]
#[tokio::test]
async fn git_execution_timeout_and_future_cancellation_kill_helpers() {
    use crate::git_process::{run, Error};
    use std::{ffi::OsString, path::Path};
    let root = tempfile::tempdir().unwrap();
    let script = "(sleep 1; printf survived > finished) & printf ready > ready; wait";
    let args: Vec<OsString> = ["-c", script].into_iter().map(OsString::from).collect();
    let start = std::time::Instant::now();
    assert!(matches!(
        run(
            Path::new("/bin/sh"),
            root.path(),
            &args,
            Duration::from_millis(100),
            1024
        )
        .await,
        Err(Error::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_secs(3));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!root.path().join("finished").exists());
    std::fs::remove_file(root.path().join("ready")).unwrap();
    let path = root.path().to_owned();
    let owned_args = args.clone();
    let task = tokio::spawn(async move {
        run(
            Path::new("/bin/sh"),
            &path,
            &owned_args,
            Duration::from_secs(10),
            1024,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !root.path().join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!root.path().join("finished").exists());
    // Positive control proves the child would otherwise perform the delayed write.
    run(
        Path::new("/bin/sh"),
        root.path(),
        &args,
        Duration::from_secs(5),
        1024,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("finished")).unwrap(),
        b"survived"
    );
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_commits_verified_content_reuses_identical_imports_and_preserves_history() {
    use crate::{master, master_git, master_registry as registry};
    let (_root, input, source, _) = registry_fixture();
    let destination = tempfile::tempdir().unwrap();
    let state = destination.path().join("git-state");
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let first = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(first.changed);
    let repository = state.join("repository.git");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&repository)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let document = registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: registry::PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
    assert_eq!(first.content_sha256, manifest.content_sha256);
    for file in &manifest.files {
        let bytes = git(&["show", &format!("{}:{}", first.commit, file.name)]);
        assert_eq!(registry::digest(&bytes), file.sha256);
    }
    let names = String::from_utf8(git(&["ls-tree", "--name-only", "HEAD"])).unwrap();
    assert_eq!(names.lines().count(), manifest.files.len() + 1);
    let metadata: Value =
        serde_json::from_slice(&git(&["show", "HEAD:sirius-publication.json"])).unwrap();
    assert!(metadata.get("snapshot").is_none());
    assert_eq!(metadata["content_sha256"], first.content_sha256);
    // The subject is unchanged; a second paragraph is a real Git trailer.
    assert_eq!(
        master_git_message(&repository, &first.commit),
        (
            format!(
                "Sirius Master jp {}\n\nSirius-Content-SHA256: {}\n",
                manifest.version, first.content_sha256
            ),
            first.content_sha256.clone()
        )
    );
    let (mut manifest, decoder, _) = master_fixture();
    master::import_directory(&input, &source, &decoder).unwrap();
    let repeated = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(!repeated.changed);
    assert_eq!(repeated.commit, first.commit);
    assert_eq!(
        String::from_utf8(git(&["rev-list", "--count", "HEAD"]))
            .unwrap()
            .trim(),
        "1"
    );
    manifest.version = "git-next".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let next = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(next.changed);
    assert_ne!(next.content_sha256, first.content_sha256);
    assert_eq!(
        String::from_utf8(git(&["rev-parse", "HEAD^"]))
            .unwrap()
            .trim(),
        first.commit
    );
    assert_eq!(
        master_git_message(&repository, &next.commit),
        (
            format!(
                "Sirius Master jp git-next\n\nSirius-Content-SHA256: {}\n",
                next.content_sha256
            ),
            next.content_sha256.clone()
        )
    );
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    assert_ne!(current, before);
    let snapshot = String::from_utf8(current.clone()).unwrap();
    std::fs::write(source.join(snapshot).join("MasterFixture.json"), b"{}").unwrap();
    assert!(master_git::commit(&source, &state, registry_scope())
        .await
        .is_err());
    assert_eq!(
        String::from_utf8(git(&["rev-parse", "HEAD"]))
            .unwrap()
            .trim(),
        next.commit
    );
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    let mut wrong_scope = registry_scope();
    wrong_scope.environment = "review".into();
    assert!(matches!(
        master_git::commit(&source, &state, wrong_scope).await,
        Err(master_git::Error::Ownership)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_refuses_unowned_locked_and_linked_destinations() {
    use crate::master_git;
    let (_root, _, source, _) = registry_fixture();
    let root = tempfile::tempdir().unwrap();
    let occupied = root.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"user-data").unwrap();
    assert!(matches!(
        master_git::commit(&source, &occupied, registry_scope()).await,
        Err(master_git::Error::Ownership)
    ));
    assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"user-data");
    let state = root.path().join("owned");
    master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("owner.lock"))
        .unwrap();
    owner.try_lock().unwrap();
    assert!(matches!(
        master_git::commit(&source, &state, registry_scope()).await,
        Err(master_git::Error::Locked)
    ));
    // Unlock explicitly, as `file_lock::Exclusive` does: a concurrent test forking a Git child
    // shares this open file description until exec, and closing alone would leave it locked.
    owner.unlock().unwrap();
    drop(owner);
    let linked = root.path().join("linked");
    std::os::unix::fs::symlink(&state, &linked).unwrap();
    assert!(matches!(
        master_git::commit(&source, &linked, registry_scope()).await,
        Err(master_git::Error::Ownership)
    ));
    std::fs::rename(
        state.join("repository.git"),
        root.path().join("outside.git"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        root.path().join("outside.git"),
        state.join("repository.git"),
    )
    .unwrap();
    let result = master_git::commit(&source, &state, registry_scope()).await;
    assert!(
        matches!(result, Err(master_git::Error::Ownership)),
        "{:?}",
        result.err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_push_recovers_rejected_push_and_refuses_remote_ahead_before_commit() {
    use crate::{master, master_git};
    use std::os::unix::fs::PermissionsExt;
    let (_source_root, input, source, _) = registry_fixture();
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let remote_path = root.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&remote_path)
        .status()
        .unwrap()
        .success());
    let remote = master_git::Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(&remote_path)
            .unwrap()
            .to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    };
    let hook = remote_path.join("hooks/pre-receive");
    std::fs::write(&hook, b"#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        master_git::publish(&source, &state, registry_scope(), &remote)
            .await
            .is_err()
    );
    let git = |repo: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let local_repo = state.join("repository.git");
    let pending = git(&local_repo, &["rev-parse", "HEAD"]);
    std::fs::remove_file(hook).unwrap();
    let published = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!published.changed && published.remote_verified);
    assert_eq!(published.commit, pending);
    assert_eq!(git(&local_repo, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(
        git(&remote_path, &["rev-parse", "refs/heads/master-data"]),
        pending
    );
    let tree = git(
        &remote_path,
        &["rev-parse", "refs/heads/master-data^{tree}"],
    );
    let ahead = git(
        &remote_path,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit-tree",
            &tree,
            "-p",
            &pending,
            "-m",
            "remote manual commit",
        ],
    );
    git(
        &remote_path,
        &["update-ref", "refs/heads/master-data", &ahead, &pending],
    );
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "after-remote-change".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    assert!(matches!(
        master_git::publish(&source, &state, registry_scope(), &remote).await,
        Err(master_git::Error::RemoteChanged)
    ));
    assert_eq!(git(&local_repo, &["rev-parse", "HEAD"]), pending);
    assert_eq!(
        git(&remote_path, &["rev-parse", "refs/heads/master-data"]),
        ahead
    );
    // A compatible behind remote can be advanced to an existing local commit.
    git(
        &remote_path,
        &["update-ref", "refs/heads/master-data", &pending, &ahead],
    );
    let local = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    let result = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!result.changed && result.remote_verified);
    assert_eq!(result.commit, local.commit);
    assert_eq!(
        git(&remote_path, &["rev-parse", "refs/heads/master-data"]),
        local.commit
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_http_auth_is_explicit_and_redirects_are_not_followed() {
    use crate::master_git;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = hits.clone();
        move |headers: axum::http::HeaderMap| {
            let hits = hits.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer git-fixture");
                hits.fetch_add(1, Ordering::SeqCst);
                axum::http::Response::builder()
                    .status(302)
                    .header("location", "http://127.0.0.1:1/must-not-follow")
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let (_root, _, source, _) = registry_fixture();
    let state = tempfile::tempdir().unwrap();
    let token = format!("SIRIUS_GIT_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token, "Authorization: Bearer git-fixture");
    let remote = master_git::Remote {
        proxy_url_env: None,
        url: format!("{origin}/repository.git"),
        authorization_env: Some(token.clone()),
        allow_http: true,
        allow_file: false,
    };
    assert!(master_git::publish(
        &source,
        &state.path().join("state"),
        registry_scope(),
        &remote
    )
    .await
    .is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let mut invalid = remote.clone();
    invalid.allow_http = false;
    assert!(invalid.validate().is_err());
    for url in [
        "https://user:password@example.invalid/repo",
        "ssh://example.invalid/repo",
        "https://example.invalid/repo?token=x",
        "file:///tmp/repo",
    ] {
        invalid.url = url.into();
        assert!(invalid.validate().is_err());
    }
    for value in [
        "Bearer missing-header-name",
        "Authorization: Bearer x\nInjected: value",
        "Authorization: Bearer ",
    ] {
        std::env::set_var(&token, value);
        assert!(remote.validate().is_err());
    }
    server.abort();
}

#[cfg(unix)]
async fn wait_git_status(game: &GameClient, status: &str, different: Option<&str>) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let value = game.master_git_status().await;
            if value["status"] == status
                && different.is_none_or(|old| {
                    value["last_success"]["commit"]
                        .as_str()
                        .is_some_and(|c| c != old)
                })
            {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_worker_publishes_on_start_and_update_with_independent_notification() {
    let (root, input, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.listen = Some("127.0.0.1:0".parse().unwrap());
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 86400,
        timeout_seconds: 120,
        remote: None,
    });
    let prepared = crate::deployment::DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap();
    assert_eq!(prepared.git_publishers.len(), 1);
    let game = GameClient::new(cfg.clone()).unwrap();
    let worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    let first = wait_git_status(&game, "ready", None).await;
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "worker-update".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    tokio::time::timeout(Duration::from_secs(2), game.master_publication_notified())
        .await
        .unwrap();
    let updated = wait_git_status(&game, "ready", first["last_success"]["commit"].as_str()).await;
    assert_ne!(
        first["last_success"]["content_sha256"],
        updated["last_success"]["content_sha256"]
    );
    let router = api::router(game.clone(), "read".into(), "admin".into());
    for (token, expected) in [(None, 401), (Some("read"), 401), (Some("admin"), 200)] {
        let mut req = Request::builder().uri("/internal/v1/master-data/git");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let response = router
            .clone()
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
        if expected == 200 {
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body = std::str::from_utf8(&body).unwrap();
            assert!(!body.contains(root.path().to_str().unwrap()));
            assert!(!body.contains("authorization"));
        }
    }
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(game.master_git_status().await["status"], "stopped");
    assert_eq!(
        GameClient::new(config()).unwrap().master_git_status().await["status"],
        "disabled"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_worker_periodically_retries_rejected_push_preserving_installed_master() {
    use std::os::unix::fs::PermissionsExt;
    let (root, input, source, _) = registry_fixture();
    let remote = root.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&remote)
        .status()
        .unwrap()
        .success());
    let mut cfg = config();
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
            proxy_url_env: None,
            url: url::Url::from_directory_path(&remote).unwrap().to_string(),
            authorization_env: None,
            allow_file: true,
            allow_http: false,
        }),
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    let first = wait_git_status(&game, "ready", None).await;
    assert_eq!(first["last_success"]["remote_verified"], true);
    let hook = remote.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "retry-worker".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    let failed = wait_git_status(&game, "failed", None).await;
    assert_eq!(failed["last_success"], first["last_success"]);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    std::fs::remove_file(hook).unwrap();
    // No wake notification: actual interval retry must recover the existing local commit.
    let recovered = wait_git_status(&game, "ready", first["last_success"]["commit"].as_str()).await;
    assert_eq!(recovered["last_success"]["changed"], false);
    assert_eq!(recovered["last_success"]["remote_verified"], true);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[cfg(unix)]
#[test]
fn master_git_worker_rejects_credential_scope_reuse_and_invalid_configuration() {
    use base64::Engine;
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    let name = format!("SIRIUS_GIT_WORKER_{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source);
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
            proxy_url_env: None,
            url: "https://git.example/repo.git".into(),
            authorization_env: Some(name.clone()),
            allow_file: false,
            allow_http: false,
        }),
    });
    for value in [
        "Authorization: Bearer public-jp".to_owned(),
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:internal-jp")
        ),
        "Authorization: Basic malformed".to_owned(),
    ] {
        std::env::set_var(&name, value);
        assert!(crate::master_git_worker::validate_tokens(&[&cfg]).is_err());
    }
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    assert!(crate::master_git_worker::validate_tokens(&[&cfg]).is_ok());
    assert!(cfg.validate().is_ok());
    let mut other = regional_config(crate::region::Region::En);
    let other_name = format!("SIRIUS_GIT_OTHER_{}", uuid::Uuid::new_v4().simple());
    other.master_git = cfg.master_git.clone();
    other
        .master_git
        .as_mut()
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .authorization_env = Some(other_name.clone());
    std::env::set_var(
        &other_name,
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:independent-git-fixture")
        ),
    );
    assert!(crate::master_git_worker::validate_tokens(&[&cfg, &other]).is_err());
    other.master_git = None;
    std::env::set_var(&name, "Authorization: Bearer internal-en");
    assert!(crate::master_git_worker::validate_tokens(&[&cfg, &other]).is_err());
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    std::env::remove_var(other_name);
    cfg.master_git.as_mut().unwrap().interval_seconds = 86401;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 9;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 10;
    let game = GameClient::new(cfg.clone()).unwrap();
    for (timeout, valid) in [(9, false), (10, true), (600, true), (601, false)] {
        cfg.master_git.as_mut().unwrap().timeout_seconds = timeout;
        assert_eq!(cfg.validate().is_ok(), valid, "{timeout}");
        assert_eq!(GameClient::new(cfg.clone()).is_ok(), valid, "{timeout}");
        let game = game.clone();
        assert_eq!(
            crate::master_git_worker::Worker::new(&cfg, game).is_ok(),
            valid,
            "{timeout}"
        );
    }
    cfg.master_git.as_mut().unwrap().timeout_seconds = 120;
    cfg.master_directory = None;
    assert!(cfg.validate().is_err());
    std::env::remove_var(name);
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_worker_shutdown_cancels_stalled_remote_request() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let app = axum::Router::new().fallback({
        let entered = entered.clone();
        move || {
            let entered = entered.clone();
            async move {
                entered.notify_one();
                tokio::time::sleep(Duration::from_secs(60)).await;
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let (root, _, source, _) = registry_fixture();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let mut cfg = config();
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
            proxy_url_env: None,
            url: format!("{origin}/repository.git"),
            authorization_env: None,
            allow_file: false,
            allow_http: true,
        }),
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    // Reaching the stalled remote spawns several Git processes (init, refs, git-remote-http);
    // Windows process startup under the parallel release suite can exceed 5 s. Only the
    // shutdown bound below is the property under test.
    tokio::time::timeout(Duration::from_secs(30), entered.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(game.master_git_status().await["status"], "stopped");
    assert_eq!(game.master_git_status().await["last_success"], Value::Null);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    // Cancellation must also release the managed-state lock for restart recovery.
    assert!(
        crate::master_git::commit(&source, &root.path().join("git"), registry_scope())
            .await
            .is_ok()
    );
    server.abort();
}

#[test]
fn master_git_timeout_defaults_and_bounds() {
    use crate::master_git;
    assert_eq!(master_git::Options::default().timeout_seconds, 120);
    let parsed: crate::master_git_worker::Config =
        yaml_serde::from_str("state_directory: x").unwrap();
    assert_eq!(parsed.timeout_seconds, 120);
    assert_eq!(parsed.options().timeout_seconds, 120);
    let configured: crate::master_git_worker::Config =
        yaml_serde::from_str("state_directory: x\ntimeout_seconds: 600").unwrap();
    assert_eq!(configured.options().timeout_seconds, 600);
    assert!(yaml_serde::from_str::<crate::master_git_worker::Config>(
        "state_directory: x\ntimeout: 30"
    )
    .is_err());
    assert!(yaml_serde::from_str::<crate::master_git_worker::Config>(
        "state_directory: x\ntimeout_seconds: -1"
    )
    .is_err());
    for (timeout, valid) in [
        (0, false),
        (9, false),
        (10, true),
        (600, true),
        (601, false),
    ] {
        let options = master_git::Options {
            timeout_seconds: timeout,
            ..Default::default()
        };
        if valid {
            assert!(options.validate().is_ok(), "{timeout}");
        } else {
            assert!(
                matches!(options.validate(), Err(master_git::Error::TimeoutConfig)),
                "{timeout}"
            );
        }
    }
    // The branch is still checked first and keeps its own error.
    let invalid_branch = master_git::Options {
        branch: "a..b".into(),
        ..Default::default()
    };
    assert!(matches!(
        invalid_branch.validate(),
        Err(master_git::Error::LayoutConfig)
    ));
}

#[test]
fn master_git_timeout_env_override_is_strict() {
    use crate::master_git;
    use std::ffi::OsStr;
    let mut options = master_git::Options::default();
    options.apply_timeout_override(None).unwrap();
    assert_eq!(options.timeout_seconds, 120);
    for (value, expected) in [("10", 10), ("600", 600), ("120", 120)] {
        options
            .apply_timeout_override(Some(OsStr::new(value)))
            .unwrap();
        assert_eq!(options.timeout_seconds, expected);
    }
    options.timeout_seconds = 75;
    for value in [
        "9", "601", "0", "", " 60", "60 ", "+60", "-60", "60s", "1e2", "0600", "060", "1000",
        "６０",
    ] {
        assert!(
            matches!(
                options.apply_timeout_override(Some(OsStr::new(value))),
                Err(master_git::Error::TimeoutConfig)
            ),
            "{value:?}"
        );
        assert_eq!(options.timeout_seconds, 75, "{value:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(matches!(
            options.apply_timeout_override(Some(OsStr::from_bytes(b"6\xff"))),
            Err(master_git::Error::TimeoutConfig)
        ));
        assert_eq!(options.timeout_seconds, 75);
    }
}

#[test]
fn master_git_remote_options_bound_low_speed_without_credentials() {
    let name = format!("SIRIUS_GIT_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, "Authorization: Bearer lowspeed-secret");
    let remote = crate::master_git::Remote {
        url: "https://git.example/repo.git".into(),
        authorization_env: Some(name.clone()),
        proxy_url_env: None,
        allow_http: true,
        allow_file: false,
    };
    assert!(remote.validate().is_ok());
    let options: Vec<String> = remote
        .options_for_test()
        .into_iter()
        .map(|o| o.into_string().unwrap())
        .collect();
    for setting in ["http.lowSpeedLimit=1000", "http.lowSpeedTime=30"] {
        assert!(
            options
                .windows(2)
                .any(|pair| pair[0] == "-c" && pair[1] == setting),
            "{setting}"
        );
    }
    assert!(options
        .iter()
        .all(|o| !o.contains("lowspeed-secret") && !o.contains("Bearer")));
    let mentions: Vec<_> = options.iter().filter(|o| o.contains(&name)).collect();
    assert_eq!(mentions.len(), 1);
    assert!(mentions[0].starts_with("--config-env=http."));
    std::env::remove_var(name);
}

#[tokio::test]
async fn master_git_invalid_timeout_fails_before_state_is_created() {
    use crate::master_git;
    let (root, _, source, _) = registry_fixture();
    let state = root.path().join("git");
    let options = master_git::Options {
        timeout_seconds: 5,
        ..Default::default()
    };
    let policy = master_git::CommitPolicy::default();
    assert!(matches!(
        master_git::commit_with_options(&source, &state, registry_scope(), &policy, &options).await,
        Err(master_git::Error::TimeoutConfig)
    ));
    let remote = master_git::Remote {
        url: url::Url::from_directory_path(root.path().join("remote.git"))
            .unwrap()
            .to_string(),
        authorization_env: None,
        proxy_url_env: None,
        allow_http: false,
        allow_file: true,
    };
    let options = master_git::Options {
        timeout_seconds: 601,
        ..Default::default()
    };
    assert!(matches!(
        master_git::adopt_with_options(&state, registry_scope(), &remote, &options).await,
        Err(master_git::Error::TimeoutConfig)
    ));
    assert!(!state.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_configured_budget_bounds_stalled_remote() {
    use crate::master_git;
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = hits.clone();
        move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(60)).await;
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let (root, _, source, _) = registry_fixture();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let state = root.path().join("git");
    let remote = master_git::Remote {
        url: format!("{origin}/repository.git"),
        authorization_env: None,
        proxy_url_env: None,
        allow_http: true,
        allow_file: false,
    };
    let options = master_git::Options {
        timeout_seconds: 10,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let result = master_git::publish_with_options(
        &source,
        &state,
        registry_scope(),
        &remote,
        &master_git::CommitPolicy::default(),
        &options,
    )
    .await;
    let elapsed = started.elapsed();
    assert!(matches!(result, Err(master_git::Error::Git)));
    // The configured 10 s budget fired: not the 120 s default and not the 30 s low-speed
    // window.
    assert!(
        elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(25),
        "{elapsed:?}"
    );
    assert!(hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    // The remote check failed before any commit, and the state lock was released.
    assert_eq!(adopt_local_ref(&state, "master-data"), None);
    assert!(master_git::commit(&source, &state, registry_scope())
        .await
        .is_ok());
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_large_budget_publishes_and_adopts_over_file_remote() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    // 600 s is the git_process ceiling for one command, and is accepted.
    let options = master_git::Options {
        timeout_seconds: 600,
        ..Default::default()
    };
    let published = master_git::publish_with_options(
        &source,
        &root.path().join("git"),
        registry_scope(),
        &remote,
        &master_git::CommitPolicy::default(),
        &options,
    )
    .await
    .unwrap();
    assert!(published.changed && published.remote_verified);
    let adoption = master_git::adopt_with_options(
        &root.path().join("adopted"),
        registry_scope(),
        &remote,
        &options,
    )
    .await
    .unwrap();
    assert!(adoption.adopted);
    assert_eq!(adoption.commit, published.commit);
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_policy_signs_with_ssh_and_preserves_refs_when_signer_fails() {
    use crate::master_git::{self, CommitPolicy, Identity, Signing, SigningFormat};
    let (root, input, source, _) = registry_fixture();
    let state = root.path().join("git-state");
    let key = root.path().join("signing-key");
    let generated = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .output()
        .unwrap();
    assert!(generated.status.success());
    let policy = CommitPolicy {
        author: Identity {
            name: "Snapshot Author".into(),
            email: "author@example.test".into(),
        },
        committer: Some(Identity {
            name: "Release Publisher".into(),
            email: "publisher@example.test".into(),
        }),
        signing: Some(Signing {
            format: SigningFormat::Ssh,
            key: key.to_str().unwrap().into(),
            program: None,
        }),
    };
    let first = master_git::commit_with_policy(&source, &state, registry_scope(), &policy)
        .await
        .unwrap();
    let repo = state.join("repository.git");
    let read = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let identities = read(&["show", "-s", "--format=%an|%ae|%cn|%ce", "HEAD"]);
    assert_eq!(
        identities.trim(),
        "Snapshot Author|author@example.test|Release Publisher|publisher@example.test"
    );
    assert!(read(&["cat-file", "commit", "HEAD"]).contains("BEGIN SSH SIGNATURE"));
    let allowed = root.path().join("allowed-signers");
    let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    std::fs::write(&allowed, format!("publisher@example.test {public}")).unwrap();
    let verify = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&repo)
        .arg("-c")
        .arg(format!("gpg.ssh.allowedSignersFile={}", allowed.display()))
        .args(["verify-commit", &first.commit])
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "SSH signature must verify against independently supplied public key"
    );
    // The signature covers the whole message, including the trailer.
    let (message, trailer) = master_git_message(&repo, &first.commit);
    assert_eq!(message.matches("\nSirius-Content-SHA256: ").count(), 1);
    assert_eq!(trailer, first.content_sha256);
    assert!(
        !master_git::commit_with_policy(&source, &state, registry_scope(), &policy)
            .await
            .unwrap()
            .changed
    );
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "signing-failure".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let mut invalid = policy.clone();
    invalid.signing.as_mut().unwrap().program = Some(root.path().join("missing-signer"));
    assert!(
        master_git::commit_with_policy(&source, &state, registry_scope(), &invalid)
            .await
            .is_err()
    );
    assert_eq!(read(&["rev-parse", "HEAD"]).trim(), first.commit);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    let next = master_git::commit_with_policy(&source, &state, registry_scope(), &policy)
        .await
        .unwrap();
    assert!(next.changed);
    assert_eq!(read(&["rev-list", "--count", "HEAD"]).trim(), "2");
    let untrusted = root.path().join("untrusted-signers");
    std::fs::write(&untrusted, "").unwrap();
    assert!(!std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&repo)
        .arg("-c")
        .arg(format!(
            "gpg.ssh.allowedSignersFile={}",
            untrusted.display()
        ))
        .args(["verify-commit", &next.commit])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn master_git_commit_policy_rejects_injected_identity_key_and_signer_program() {
    use crate::master_git::{CommitPolicy, Signing, SigningFormat};
    let mut policy = CommitPolicy::default();
    for name in ["", "a\nb", "a<b", "a>b"] {
        policy.author.name = name.into();
        assert!(policy.validate().is_err());
    }
    policy = CommitPolicy::default();
    for email in ["", "no-address", "a b@example.test", "a\nb@example.test"] {
        policy.author.email = email.into();
        assert!(policy.validate().is_err());
    }
    policy = CommitPolicy::default();
    policy.signing = Some(Signing {
        format: SigningFormat::Openpgp,
        key: "0123456789ABCDEF0123456789ABCDEF01234567".into(),
        program: None,
    });
    assert!(policy.validate().is_ok());
    for program in [
        "gpg",
        "/bin/gpg --extra",
        "/bin/gpg;touch",
        "/bin/$(gpg)",
        "/bin/gpg\n",
    ] {
        policy.signing.as_mut().unwrap().program = Some(program.into());
        assert!(policy.validate().is_err());
    }
    policy.signing.as_mut().unwrap().program = None;
    for key in ["", "-----BEGIN PRIVATE KEY-----", "1234567890ABCDEF\n"] {
        policy.signing.as_mut().unwrap().key = key.into();
        assert!(policy.validate().is_err());
    }
    policy.signing = Some(Signing {
        format: SigningFormat::Ssh,
        key: "relative-key".into(),
        program: None,
    });
    assert!(policy.validate().is_err());
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires SIRIUS_TEST_GPG_PROGRAM and gpgconf for isolated OpenPGP signing"]
async fn master_git_openpgp_policy_signs_and_verifies_with_isolated_keyring() {
    use crate::master_git::{self, CommitPolicy, Signing, SigningFormat};
    use std::os::unix::fs::PermissionsExt;
    let program = std::env::var("SIRIUS_TEST_GPG_PROGRAM").unwrap();
    let home_root = tempfile::tempdir_in("/tmp").unwrap();
    let home = home_root.path().join("keyring");
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    struct AgentCleanup(std::path::PathBuf);
    impl Drop for AgentCleanup {
        fn drop(&mut self) {
            let _ = std::process::Command::new("gpgconf")
                .arg("--homedir")
                .arg(&self.0)
                .args(["--kill", "gpg-agent"])
                .output();
        }
    }
    let _agent = AgentCleanup(home.clone());
    let generated = std::process::Command::new(&program)
        .arg("--homedir")
        .arg(&home)
        .args([
            "--batch",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-generate-key",
            "Sirius Fixture <fixture@example.test>",
            "ed25519",
            "sign",
            "0",
        ])
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "temporary OpenPGP key generation failed"
    );
    let keys = std::process::Command::new(&program)
        .arg("--homedir")
        .arg(&home)
        .args(["--batch", "--with-colons", "--list-secret-keys"])
        .output()
        .unwrap();
    assert!(keys.status.success());
    let listing = String::from_utf8(keys.stdout).unwrap();
    let fingerprint = listing
        .lines()
        .find(|line| line.starts_with("fpr:"))
        .unwrap()
        .split(':')
        .nth(9)
        .unwrap();
    let wrapper = home_root.path().join("signer");
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexec {} --homedir {} --batch --pinentry-mode loopback \"$@\"\n",
            quote(&program),
            quote(home.to_str().unwrap())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_root, _, source, _) = registry_fixture();
    let state = home_root.path().join("git-state");
    let policy = CommitPolicy {
        signing: Some(Signing {
            format: SigningFormat::Openpgp,
            key: fingerprint.into(),
            program: Some(wrapper.clone()),
        }),
        ..Default::default()
    };
    let receipt = master_git::commit_with_policy(&source, &state, registry_scope(), &policy)
        .await
        .unwrap();
    let verified = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(state.join("repository.git"))
        .args(["-c", "gpg.format=openpgp", "-c"])
        .arg(format!("gpg.openpgp.program={}", wrapper.display()))
        .args(["verify-commit", &receipt.commit])
        .output()
        .unwrap();
    assert!(
        verified.status.success(),
        "OpenPGP commit signature verification failed"
    );
    assert_eq!(
        master_git_message(&state.join("repository.git"), &receipt.commit).1,
        receipt.content_sha256
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_proxy_uses_connect_without_origin_authorization_or_direct_fallback() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let mut requests = String::new();
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            loop {
                header.push(socket.read_u8().await.unwrap());
                assert!(header.len() < 16384);
                if header.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            requests.push_str(&String::from_utf8(header).unwrap());
            let response: &[u8] = if attempt == 0 {
                b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            socket.write_all(response).await.unwrap();
        }
        requests
    });
    let proxy_env = format!("SIRIUS_TEST_GIT_PROXY_{}", uuid::Uuid::new_v4().simple());
    let auth_env = format!("SIRIUS_TEST_GIT_AUTH_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&proxy_env, format!("http://proxy-user:proxy-pass@{addr}"));
    std::env::set_var(&auth_env, "Authorization: Bearer origin-only-fixture");
    let (root, _, source, _) = registry_fixture();
    let remote = crate::master_git::Remote {
        url: "https://git.example.invalid/repository.git".into(),
        authorization_env: Some(auth_env.clone()),
        proxy_url_env: Some(proxy_env.clone()),
        allow_http: false,
        allow_file: false,
    };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        crate::master_git::publish(&source, &root.path().join("git"), registry_scope(), &remote),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    let request = tokio::time::timeout(Duration::from_secs(2), proxy)
        .await
        .unwrap()
        .unwrap();
    assert!(request.starts_with("CONNECT git.example.invalid:443 HTTP/1.1\r\n"));
    assert!(request
        .to_ascii_lowercase()
        .contains("proxy-authorization: basic chjvehktdxnlcjpwcm94es1wyxnz"));
    assert!(
        !request.contains("origin-only-fixture"),
        "origin authorization must not be sent in CONNECT"
    );
    let error = result.err().unwrap().to_string();
    assert!(!error.contains("proxy-pass") && !error.contains("origin-only-fixture"));
    std::env::remove_var(proxy_env);
    std::env::remove_var(auth_env);
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_failed_http_proxy_never_falls_back_to_reachable_origin() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = hits.clone();
        move || {
            hits.fetch_add(1, Ordering::SeqCst);
            async { axum::http::StatusCode::SERVICE_UNAVAILABLE }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = proxy_hits.clone();
        move |uri: axum::http::Uri| {
            hits.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(uri.to_string().starts_with("http://127.0.0.1:"));
                axum::http::StatusCode::BAD_GATEWAY
            }
        }
    });
    let (proxy, proxy_server) = peer_http_server(app).await;
    let env = format!("SIRIUS_TEST_PROXY_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&env, proxy);
    let (root, _, source, _) = registry_fixture();
    let remote = crate::master_git::Remote {
        url: format!("{origin}/repo.git"),
        authorization_env: None,
        proxy_url_env: Some(env.clone()),
        allow_http: true,
        allow_file: false,
    };
    assert!(crate::master_git::publish(
        &source,
        &root.path().join("git"),
        registry_scope(),
        &remote
    )
    .await
    .is_err());
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    std::env::remove_var(env);
    server.abort();
    proxy_server.abort();
}

#[test]
fn master_git_proxy_configuration_rejects_invalid_addresses_and_file_remote() {
    let env = format!("SIRIUS_TEST_PROXY_CONFIG_{}", uuid::Uuid::new_v4().simple());
    let mut remote = crate::master_git::Remote {
        url: "https://git.example.invalid/repo.git".into(),
        authorization_env: None,
        proxy_url_env: Some(env.clone()),
        allow_http: false,
        allow_file: false,
    };
    for value in [
        "http://localhost:1080",
        "https://localhost:1080",
        "socks5h://user:pass@localhost:1080",
    ] {
        std::env::set_var(&env, value);
        assert!(remote.validate().is_ok());
    }
    for value in [
        "",
        "file:///tmp/proxy",
        "socks5://localhost",
        "http://localhost/path",
        "http://localhost?token=x",
        "http://localhost/#x",
        "http://user@localhost",
        "http://localhost\n",
    ] {
        std::env::set_var(&env, value);
        assert!(remote.validate().is_err());
    }
    std::env::set_var(&env, "http://localhost:1080");
    remote.url = "file:///tmp/mirror.git".into();
    remote.allow_file = true;
    assert!(remote.validate().is_err());
    remote.url = "https://git.example.invalid/repo.git".into();
    remote.proxy_url_env = Some("NO_PROXY".into());
    assert!(remote.validate().is_err());
    std::env::remove_var(env);
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_socks_proxy_resolves_origin_at_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 5);
        let n = socket.read_u8().await.unwrap();
        let mut methods = vec![0; usize::from(n)];
        socket.read_exact(&mut methods).await.unwrap();
        assert!(methods.contains(&0));
        socket.write_all(&[5, 0]).await.unwrap();
        let mut header = [0; 4];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [5, 1, 0, 3]);
        let size = socket.read_u8().await.unwrap();
        let mut host = vec![0; usize::from(size)];
        socket.read_exact(&mut host).await.unwrap();
        assert_eq!(socket.read_u16().await.unwrap(), 443);
        socket
            .write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        host
    });
    let env = format!("SIRIUS_SOCKS_FIXTURE_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&env, format!("socks5h://{addr}"));
    let (root, _, source, _) = registry_fixture();
    let remote = crate::master_git::Remote {
        url: "https://git.example.invalid/repo.git".into(),
        proxy_url_env: Some(env.clone()),
        authorization_env: None,
        allow_http: false,
        allow_file: false,
    };
    assert!(tokio::time::timeout(
        Duration::from_secs(5),
        crate::master_git::publish(&source, &root.path().join("git"), registry_scope(), &remote)
    )
    .await
    .unwrap()
    .is_err());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap(),
        b"git.example.invalid"
    );
    std::env::remove_var(env);
}

fn archive_dispatch_identity(version: &str) -> crate::asset_outbox::Identity {
    crate::asset_outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: crate::asset_jobs::Request {
            region: crate::region::Region::Jp,
            profile: "full".into(),
            operation: crate::asset_jobs::Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: version.into(),
        platform_hash: "hash".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    }
}
#[test]
fn dispatch_archive_preserves_deduplication_capacity_and_recovers_interrupted_commit() {
    use crate::asset_outbox::{Error, Outbox};
    let root = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(root.path(), 1).unwrap();
    let identity = archive_dispatch_identity("v1");
    let key = store.observe(identity.clone()).unwrap();
    let job = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        store.archive_completed(&key, &job),
        Err(Error::Invalid)
    ));
    store.begin_send(&key).unwrap();
    assert!(store.archive_completed(&key, &job).is_err());
    store.acknowledge(&key, &job).unwrap();
    assert!(store.archive_completed(&key, &job).is_err());
    store.next_batch(1).unwrap(); // Cursor points at the soon-to-be-archived entry.
    store.complete(&key, &job, &"b".repeat(64), None).unwrap();
    assert!(store
        .archive_completed(&key, &uuid::Uuid::new_v4().to_string())
        .is_err());
    assert!(matches!(
        store.observe(archive_dispatch_identity("v2")),
        Err(Error::Full)
    ));
    let path = root.path().join("outbox.json");
    let before = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        store.archive_completed(&key, &job),
        Err(Error::Storage)
    ));
    assert!(store.entries().contains_key(&key));
    assert!(store.archived(&key).unwrap().is_some());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, before).unwrap();
    drop(store);
    let mut store = Outbox::open(root.path(), 1).unwrap();
    let entry = store.archive_completed(&key, &job).unwrap();
    assert!(store.entries().is_empty());
    assert_eq!(store.archive_completed(&key, &job).unwrap(), entry);
    let second = store.observe(archive_dispatch_identity("v2")).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    assert_eq!(store.entries().len(), 1);
    assert_eq!(store.next_batch(1).unwrap()[0].0, second);
    drop(store);
    let mut store = Outbox::open(root.path(), 1).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    assert!(!store.entries().contains_key(&key));
    let archive = root.path().join("completed").join(format!("{key}.json"));
    std::fs::write(&archive, b"corrupt").unwrap();
    assert!(matches!(store.observe(identity), Err(Error::Storage)));
    assert!(store.archived("../../escape").is_err());
    assert!(store.archive_completed(&second, &job).is_err());
    store.fail(&second, "submission_ambiguous").unwrap();
    assert!(store.archive_completed(&second, &job).is_err());
}
#[tokio::test]
async fn dispatch_archive_admin_requires_auth_completion_and_survives_owner_restart() {
    use crate::asset_outbox::Outbox;
    let root = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(root.path(), 2).unwrap();
    let identity = archive_dispatch_identity("v1");
    let key = store.observe(identity.clone()).unwrap();
    let job = uuid::Uuid::new_v4().to_string();
    store.begin_send(&key).unwrap();
    store.acknowledge(&key, &job).unwrap();
    store.complete(&key, &job, &"b".repeat(64), None).unwrap();
    let pending = store.observe(archive_dispatch_identity("v2")).unwrap();
    let (control, mut commands, _) = crate::asset_dispatch_admin::channel(
        crate::asset_dispatch_admin::DispatchStatus::pending(&store, 2),
    );
    let owner = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            crate::asset_dispatch_admin::handle(command, &mut store);
        }
        store
    });
    let app = crate::asset_dispatch_admin::router(
        control,
        "/internal/v1/jp/asset-dispatch",
        "admin".into(),
    );
    let base = "/internal/v1/jp/asset-dispatch/entries";
    let post = |key: &str, token: &str, id: &str| {
        Request::post(format!("{base}/{key}/archive"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({"job_id":id}).to_string()))
            .unwrap()
    };
    for (selected, token, id, status) in [
        (&key, "public", job.as_str(), 401),
        (&pending, "admin", job.as_str(), 409),
        (&key, "admin", "bad", 400),
        (&key, "admin", job.as_str(), 200),
        (&key, "admin", job.as_str(), 200),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(post(selected, token, id))
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let request = Request::get(format!("{base}/{key}"))
        .header("authorization", "Bearer admin")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let value: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(value["archived"], true);
    assert_eq!(value["entry"]["state"]["job_id"], job);
    drop(app);
    let store = owner.await.unwrap();
    assert_eq!(store.entries().len(), 1);
    drop(store);
    let mut store = Outbox::open(root.path(), 2).unwrap();
    assert_eq!(store.observe(identity).unwrap(), key);
    assert_eq!(store.entries().len(), 1);
}

static POSTGRES_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn master_database_config() -> crate::master_database::Config {
    crate::master_database::Config {
        host: "127.0.0.1".into(),
        port: 5432,
        database: "sirius_test".into(),
        username: "postgres".into(),
        password_env: "SIRIUS_TEST_POSTGRES_PASSWORD".into(),
        root_certificate: None,
        plaintext_loopback: true,
        timeout_seconds: 10,
        read_timeout_seconds: None,
        keep_snapshots: 2,
        max_read_connections: 4,
    }
}
#[tokio::test]
async fn master_database_policy_rejects_unsafe_transport_and_source_before_connecting() {
    use crate::master_database::{self as db, Error};
    let good = master_database_config();
    good.validate().unwrap();
    for host in [
        "localhost",
        "db.example",
        "127.0.0.1/other",
        "user@127.0.0.1",
        "",
    ] {
        let mut c = good.clone();
        c.host = host.into();
        assert!(c.validate().is_err());
    }
    for n in [0, 10001] {
        let mut c = good.clone();
        c.keep_snapshots = n;
        assert!(c.validate().is_err());
    }
    for n in [0, 65] {
        let mut c = good.clone();
        c.max_read_connections = n;
        assert!(c.validate().is_err());
    }
    let mut secure = good.clone();
    secure.host = "db.example".into();
    secure.plaintext_loopback = false;
    secure.validate().unwrap();
    let (_root, _input, source, _) = registry_fixture();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let current = String::from_utf8(before.clone()).unwrap();
    let document = crate::master_registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&document.bytes).unwrap();
    std::fs::write(
        source.join(current.trim()).join(&manifest.files[0].name),
        b"{}",
    )
    .unwrap();
    // No database or password is needed to prove corrupt source never reaches a connection.
    assert!(matches!(
        db::publish(&good, &source, registry_scope()).await,
        Err(Error::Snapshot)
    ));
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
}

#[tokio::test]
async fn master_database_read_deadline_is_bounded_defaulted_and_separate_from_writes() {
    use crate::master_database as db;
    use std::time::Duration;
    let password = format!("SIRIUS_TEST_DB_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&password, "fixture-db-secret");
    let mut good = master_database_config();
    good.password_env = password;
    // The client_auth-style literal (no read deadline) keeps validating.
    good.validate().unwrap();
    for seconds in [1, 600] {
        let mut c = good.clone();
        c.read_timeout_seconds = Some(seconds);
        c.validate().unwrap();
    }
    for seconds in [0, 601] {
        let mut c = good.clone();
        c.read_timeout_seconds = Some(seconds);
        assert!(c.validate().is_err());
    }
    let yaml = "host: 127.0.0.1\ndatabase: d\nusername: u\npassword_env: P\n";
    let parsed: db::Config =
        yaml_serde::from_str(&format!("{yaml}read_timeout_seconds: 5\n")).unwrap();
    assert_eq!(parsed.read_timeout_seconds, Some(5));
    assert_eq!(
        yaml_serde::from_str::<db::Config>(yaml)
            .unwrap()
            .read_timeout_seconds,
        None
    );
    assert!(yaml_serde::from_str::<db::Config>(&format!("{yaml}read_timeout_ms: 5\n")).is_err());
    let mut c = good.clone();
    c.timeout_seconds = 120;
    assert_eq!(c.read_timeout(), Duration::from_secs(30));
    c.timeout_seconds = 10;
    assert_eq!(c.read_timeout(), Duration::from_secs(10));
    c.read_timeout_seconds = Some(45);
    assert_eq!(c.read_timeout(), Duration::from_secs(45));
    // Writers keep timeout_seconds for their server deadlines; readers use the read deadline.
    c.timeout_seconds = 120;
    c.read_timeout_seconds = None;
    let write = c.options_named("sirius-master-database").unwrap();
    let write = write.get_options().unwrap();
    assert!(write.contains("statement_timeout=120000"), "{write}");
    assert!(write.contains("lock_timeout=120000"), "{write}");
    let read = c.read_options().unwrap();
    let read = read.get_options().unwrap().to_owned();
    assert!(read.contains("statement_timeout=30000"), "{read}");
    assert!(read.contains("lock_timeout=30000"), "{read}");
    assert!(!read.contains("fixture-db-secret"));
    let (deadline, acquire, options) = db::Reader::new(&c).unwrap().limits().await;
    assert_eq!(
        (deadline, acquire, options.as_deref()),
        (
            Duration::from_secs(30),
            Duration::from_secs(5),
            Some(read.as_str())
        )
    );
    c.read_timeout_seconds = Some(2);
    let (deadline, acquire, options) = db::Reader::new(&c).unwrap().limits().await;
    assert_eq!(
        (deadline, acquire),
        (Duration::from_secs(2), Duration::from_secs(2))
    );
    let options = options.unwrap();
    assert!(options.contains("statement_timeout=2000"), "{options}");
    assert!(options.contains("lock_timeout=2000"), "{options}");
}

#[tokio::test]
async fn master_database_reads_fail_fast_on_unresponsive_server_and_retry() {
    use crate::master_database::{self as db, Error};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    let password = format!("SIRIUS_TEST_DB_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&password, "fixture-db-secret");
    // A black-hole PostgreSQL: connections are accepted and held open, but never answered.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
    });
    let mut c = master_database_config();
    c.password_env = password;
    c.port = port;
    c.timeout_seconds = 600;
    c.read_timeout_seconds = Some(1);
    let reader = db::Reader::new(&c).unwrap();
    let scope = registry_scope();
    let expect_fast = |started: Instant, result: Result<(), Error>| {
        let error = result.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(matches!(error, Error::Timeout | Error::Database));
        let text = error.to_string();
        assert!(!text.contains("127.0.0.1") && !text.contains(&port.to_string()));
    };
    let started = Instant::now();
    expect_fast(
        started,
        reader.document(&scope, None, None).await.map(|_| ()),
    );
    let started = Instant::now();
    expect_fast(started, reader.history(&scope, 20, None).await.map(|_| ()));
    let wait_for = |n: usize| {
        let accepted = accepted.clone();
        async move {
            let started = Instant::now();
            while accepted.load(Ordering::SeqCst) < n && started.elapsed() < Duration::from_secs(2)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            accepted.load(Ordering::SeqCst)
        }
    };
    let seen = wait_for(1).await;
    assert!(seen >= 1);
    // No failure is latched: the next read tries the server again.
    let started = Instant::now();
    expect_fast(
        started,
        reader.document(&scope, None, None).await.map(|_| ()),
    );
    assert!(wait_for(seen + 1).await > seen);
    server.abort();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_postgres_atomic_history_retention_integrity_and_retry() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database as db, master_registry as registry};
    use sqlx::{Connection, Row};
    let mut cfg = master_database_config();
    cfg.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut scope = registry_scope();
    scope.environment = format!("fixture-{}", uuid::Uuid::new_v4().simple());
    let scope_key = serde_json::to_string(&scope).unwrap();
    let (_root, input, source, _) = registry_fixture();
    let local_before = std::fs::read(source.join("CURRENT")).unwrap();
    let first = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    assert!(first.changed);
    let repeated = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    assert!(!repeated.changed);
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    let rows = sqlx::query("SELECT name,bytes,document FROM public.sirius_master_documents WHERE scope=$1 ORDER BY name")
        .bind(&scope_key).fetch_all(&mut conn).await.unwrap();
    assert_eq!(rows.len(), first.tables);
    for row in rows {
        let name: String = row.get("name");
        let bytes: Vec<u8> = row.get("bytes");
        let value: Value = row.get("document");
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), value);
        assert_eq!(
            std::fs::read(
                source
                    .join(String::from_utf8(local_before.clone()).unwrap().trim())
                    .join(name)
            )
            .unwrap(),
            bytes
        );
    }
    // Unrelated scope is independently published and never pruned by this scope.
    let mut other = scope.clone();
    other.environment.push_str("-other");
    let other_key = serde_json::to_string(&other).unwrap();
    db::publish(&cfg, &source, other).await.unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "db-second".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    // Fail after snapshot insertion, during document insertion: neither new snapshot nor
    // history/current may become visible after rollback.
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_fixture_reject CHECK (name <> 'MasterFixture.json') NOT VALID")
        .execute(&mut conn).await.unwrap();
    assert!(matches!(
        db::publish(&cfg, &source, scope.clone()).await,
        Err(db::Error::Database)
    ));
    let retained: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(retained, 1);
    sqlx::query("ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_fixture_reject")
        .execute(&mut conn)
        .await
        .unwrap();
    // A blocked writer times out/cancels, preserving both the published database and local CURRENT.
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut short = cfg.clone();
    short.timeout_seconds = 1;
    assert!(db::publish(&short, &source, scope.clone()).await.is_err());
    assert!(tokio::time::timeout(
        Duration::from_millis(100),
        db::publish(&cfg, &source, scope.clone())
    )
    .await
    .is_err());
    lock.rollback().await.unwrap();
    let current: String =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(current, first.content_sha256);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    let (a, b) = tokio::join!(
        db::publish(&cfg, &source, scope.clone()),
        db::publish(&cfg, &source, scope.clone())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.changed, b.changed);
    assert_eq!(a.content_sha256, b.content_sha256);
    manifest.version = "db-third".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let third = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(count, 2);
    let history: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_history WHERE scope=$1")
            .bind(&scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(history, 3);
    // Event metadata outlives payload retention.
    let page = db::Reader::new(&cfg)
        .unwrap()
        .history(&scope, 20, None)
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].version.as_deref(), Some("db-third"));
    assert_eq!(page.entries[0].file_count, Some(third.tables as u64));
    let oldest = &page.entries[2];
    assert!(!oldest.retained);
    assert_eq!(oldest.content_sha256, first.content_sha256);
    assert_eq!(oldest.version, Some(master_fixture().0.version));
    assert!(oldest.resource_version.is_none());
    assert_eq!(oldest.file_count, Some(first.tables as u64));
    assert_eq!(oldest.total_size, Some(first.bytes));
    assert!(page
        .entries
        .windows(2)
        .all(|pair| pair[0].published_at >= pair[1].published_at));
    let other_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(other_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(other_count, 1);
    let old_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.sirius_master_documents WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope_key)
    .bind(&first.content_sha256)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(old_count, 0);
    sqlx::query(
        "UPDATE public.sirius_master_documents SET bytes=$3 WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope_key)
    .bind(&third.content_sha256)
    .bind(b"corrupt".as_slice())
    .execute(&mut conn)
    .await
    .unwrap();
    assert!(matches!(
        db::publish(&cfg, &source, scope.clone()).await,
        Err(db::Error::Integrity)
    ));
    // Verified TLS is the default; this plaintext-only test server must be refused.
    let mut tls = cfg.clone();
    tls.plaintext_loopback = false;
    assert!(db::publish(&tls, &source, scope).await.is_err());
    assert!(registry::hash_valid(&third.content_sha256));
}

fn master_database_test_config() -> crate::master_database::Config {
    let mut cfg = master_database_config();
    cfg.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_postgres_steady_state_publish_takes_no_history_lock() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database as db};
    use sqlx::Connection;
    let cfg = master_database_test_config();
    let mut scope = registry_scope();
    scope.environment = format!("steady-{}", uuid::Uuid::new_v4().simple());
    let (_root, input, source, _) = registry_fixture();
    // Creates or upgrades the schema; later publications must find nothing to alter.
    db::publish(&cfg, &source, scope.clone()).await.unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "steady-second".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    // An open history read holds ACCESS SHARE, which any ALTER TABLE would wait behind.
    let mut reading = conn.begin().await.unwrap();
    sqlx::query("SELECT id FROM public.sirius_master_history LIMIT 1")
        .fetch_optional(&mut *reading)
        .await
        .unwrap();
    let mut short = cfg.clone();
    short.timeout_seconds = 5;
    let receipt = db::publish(&short, &source, scope.clone()).await.unwrap();
    assert!(receipt.changed);
    reading.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_history_reads_legacy_schema_and_upgrades() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::master_database as db;
    use sqlx::Connection;
    let cfg = master_database_test_config();
    let mut scope = registry_scope();
    scope.environment = format!("legacy-{}", uuid::Uuid::new_v4().simple());
    let (_root, _input, source, _) = registry_fixture();
    let mut schema = scope.clone();
    schema.environment.push_str("-schema");
    db::publish(&cfg, &source, schema).await.unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    // Set the shared table aside (instead of dropping columns, which would leave dropped
    // attributes behind) and recreate the exact 1.2 table for the duration of the test.
    sqlx::raw_sql(
        "ALTER TABLE public.sirius_master_history RENAME TO sirius_master_history_c3_saved;
ALTER INDEX public.sirius_master_history_scope RENAME TO sirius_master_history_scope_c3_saved;
CREATE TABLE public.sirius_master_history (
 id BIGSERIAL PRIMARY KEY, scope TEXT NOT NULL, content_hash TEXT NOT NULL,
 published_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX sirius_master_history_scope ON public.sirius_master_history(scope,id DESC);",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    let outcome = tokio::spawn({
        let (cfg, source) = (cfg.clone(), source.clone());
        async move {
            let key = serde_json::to_string(&scope).unwrap();
            let legacy = "a".repeat(64);
            let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
                .await
                .unwrap();
            sqlx::query("INSERT INTO public.sirius_master_history(scope,content_hash) VALUES($1,$2)")
                .bind(&key)
                .bind(&legacy)
                .execute(&mut conn)
                .await
                .unwrap();
            let reader = db::Reader::new(&cfg).unwrap();
            let page = reader.history(&scope, 10, None).await.unwrap();
            assert_eq!(page.entries.len(), 1);
            let event = serde_json::to_value(&page.entries[0]).unwrap();
            assert!(event["published_at"].is_string());
            for field in ["version", "resource_version", "file_count", "total_size"] {
                assert!(event[field].is_null(), "{field}");
            }
            let receipt = db::publish(&cfg, &source, scope.clone()).await.unwrap();
            assert!(receipt.changed);
            // A 1.2.x writer lists its columns; its events read back without metadata.
            sqlx::query("INSERT INTO public.sirius_master_history(scope,content_hash,published_at) VALUES($1,$2,CURRENT_TIMESTAMP)")
                .bind(&key)
                .bind(&receipt.content_sha256)
                .execute(&mut conn)
                .await
                .unwrap();
            let page = reader.history(&scope, 10, None).await.unwrap();
            assert_eq!(page.entries.len(), 3);
            assert!(page.entries[0].version.is_none() && page.entries[0].retained);
            let published = &page.entries[1];
            assert_eq!(published.version, Some(master_fixture().0.version));
            assert!(published.resource_version.is_none());
            assert_eq!(published.file_count, Some(receipt.tables as u64));
            assert_eq!(published.total_size, Some(receipt.bytes));
            assert_eq!(page.entries[2].content_sha256, legacy);
            assert!(page.entries[2].version.is_none() && page.entries[2].file_count.is_none());
        }
    })
    .await;
    sqlx::raw_sql(
        "DROP TABLE public.sirius_master_history;
ALTER TABLE public.sirius_master_history_c3_saved RENAME TO sirius_master_history;
ALTER INDEX public.sirius_master_history_scope_c3_saved RENAME TO sirius_master_history_scope;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    outcome.unwrap();
}

#[test]
fn master_database_rejects_only_inherited_libpq_client_environment() {
    use crate::master_database::ambient_libpq_configuration as ambient;
    // SQLx 0.9 reads these and nothing in the explicit configuration replaces them.
    for name in ["PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY", "PGOPTIONS"] {
        assert!(ambient(|n| n == name), "{name}");
    }
    // SQLx reads these too, but explicit values always replace them (checked below against the
    // real process environment); PGPASSFILE is never consulted. Server installation variables
    // are set wherever PostgreSQL is installed (GitHub Windows runners also set PGUSER and
    // PGPASSWORD) and must not disable the database transport.
    for name in [
        "PGHOST",
        "PGHOSTADDR",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGPASSFILE",
        "PGDATABASE",
        "PGSSLMODE",
        "PGAPPNAME",
        "PGDATA",
        "PGBIN",
        "PGROOT",
    ] {
        assert!(!ambient(|n| n == name), "{name}");
    }
    assert!(!ambient(|_| false));
    let mut config = master_database_config();
    config.host = "127.0.0.2".into();
    config.port = 5433;
    config.database = "sirius_scope".into();
    config.username = "sirius_scope_user".into();
    config.password_env = format!("SIRIUS_DB_AMBIENT_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&config.password_env, "ambient-scope-password");
    let options = config.options().unwrap();
    assert_eq!(options.get_host(), "127.0.0.2");
    assert_eq!(options.get_port(), 5433);
    assert_eq!(options.get_database(), Some("sirius_scope"));
    assert_eq!(options.get_username(), "sirius_scope_user");
    assert!(options.get_socket().is_none());
    assert!(matches!(
        options.get_ssl_mode(),
        sqlx::postgres::PgSslMode::Disable
    ));
    assert_eq!(
        options.get_application_name(),
        Some("sirius-master-database")
    );
    assert_eq!(
        options.get_options(),
        Some("-c statement_timeout=10000 -c lock_timeout=10000")
    );
    config.plaintext_loopback = false;
    assert!(matches!(
        config.options().unwrap().get_ssl_mode(),
        sqlx::postgres::PgSslMode::VerifyFull
    ));
}

#[test]
fn master_database_worker_config_and_credentials_are_scoped() {
    use crate::master_database_worker::{self as worker, Config as Policy};
    let mut cfg = regional_config(crate::region::Region::Jp);
    let root = tempfile::tempdir().unwrap();
    cfg.master_directory = Some(root.path().into());
    let mut connection = master_database_config();
    connection.password_env = format!("SIRIUS_DB_SCOPE_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&connection.password_env, "separate-database-password");
    cfg.master_database = Some(Policy {
        connection: connection.clone(),
        interval_seconds: 10,
    });
    cfg.validate().unwrap();
    worker::validate_tokens(&[&cfg]).unwrap();
    for interval in [0, 9, 86401] {
        let mut invalid = cfg.clone();
        invalid.master_database.as_mut().unwrap().interval_seconds = interval;
        assert!(invalid.validate().is_err());
    }
    let mut missing = cfg.clone();
    missing.master_directory = None;
    assert!(missing.validate().is_err());
    // Database publication is scope-keyed and region-agnostic; CN stays reserved.
    let mut global = cfg.clone();
    global.region = crate::region::Region::En;
    assert!(global
        .master_database
        .as_ref()
        .unwrap()
        .validate(&global)
        .is_ok());
    global.region = crate::region::Region::Cn;
    assert!(global
        .master_database
        .as_ref()
        .unwrap()
        .validate(&global)
        .is_err());
    let other = regional_config(crate::region::Region::En);
    for name in [
        &cfg.api_token_env,
        &cfg.internal_token_env,
        &other.api_token_env,
    ] {
        std::env::set_var(&connection.password_env, std::env::var(name).unwrap());
        assert!(worker::validate_tokens(&[&cfg, &other]).is_err());
    }
    std::env::set_var(&connection.password_env, "separate-database-password");
    let mut proxy = cfg.clone();
    let proxy_env = format!("SIRIUS_DB_PROXY_{}", uuid::Uuid::new_v4().simple());
    use base64::Engine;
    std::env::set_var(
        &proxy_env,
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:separate-database-password")
        ),
    );
    proxy.upstream.proxy_authorization_env = Some(proxy_env);
    assert!(worker::validate_tokens(&[&cfg, &proxy]).is_err());
    let prepared = crate::deployment::DeploymentConfig::Single(Box::new(cfg))
        .prepare()
        .unwrap();
    assert_eq!(prepared.database_publishers.len(), 1);
}

async fn wait_database_status(game: &GameClient, status: &str, old_hash: Option<&str>) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let state = game.master_database_status().await;
            if state["status"] == status
                && old_hash
                    .is_none_or(|old| state["last_success"]["content_sha256"].as_str() != Some(old))
            {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_worker_start_wake_retry_auth_and_shutdown() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database_worker as worker};
    use sqlx::Connection;
    let (root, input, source, _) = registry_fixture();
    let version_suffix = uuid::Uuid::new_v4().simple().to_string();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(source.clone());
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.master_database = Some(worker::Config {
        connection: connection.clone(),
        interval_seconds: 10,
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker::Worker::new(&cfg, game.clone()).unwrap().run(rx));
    let first = wait_database_status(&game, "ready", None).await;
    let (mut manifest, decoder, _) = master_fixture();
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    sqlx::query(
        "ALTER TABLE public.sirius_master_documents DROP CONSTRAINT IF EXISTS sirius_worker_reject",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_worker_reject CHECK(name <> 'MasterFixture.json') NOT VALID").execute(&mut conn).await.unwrap();
    manifest.version = format!("db-worker-update-{version_suffix}");
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    tokio::time::timeout(Duration::from_secs(1), game.master_publication_notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), game.master_git_notified())
        .await
        .unwrap();
    let failed = wait_database_status(&game, "failed", None).await;
    assert_eq!(failed["last_success"], first["last_success"]);
    assert_eq!(failed["error_code"], "database_operation");
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    sqlx::query("ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_worker_reject")
        .execute(&mut conn)
        .await
        .unwrap();
    // No notification here: actual periodic retry must recover.
    let next = wait_database_status(
        &game,
        "ready",
        first["last_success"]["content_sha256"].as_str(),
    )
    .await;
    let router = api::router(game.clone(), "read".into(), "admin".into());
    for (token, status) in [(None, 401), (Some("read"), 401), (Some("admin"), 200)] {
        let mut req = Request::builder().uri("/internal/v1/master-data/database");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let response = router
            .clone()
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 200 {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(!text.contains(root.path().to_str().unwrap()));
            assert!(!text.contains(&std::env::var(&connection.password_env).unwrap()));
            assert!(!text.contains("postgres"));
        }
    }
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    manifest.version = format!("db-worker-cancel-{version_suffix}");
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    game.record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    wait_database_status(&game, "running", None).await;
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    lock.rollback().await.unwrap();
    assert_eq!(game.master_database_status().await["status"], "stopped");
    let scope_key = serde_json::to_string(&registry_scope()).unwrap();
    let current: String =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(scope_key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(current, next["last_success"]["content_sha256"]);
    let restarted = GameClient::new(cfg.clone()).unwrap();
    let restored = worker::Worker::new(&cfg, restarted.clone())
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert!(restored.changed); // catches the local snapshot that was cancelled before commit
    let again = worker::Worker::new(&cfg, GameClient::new(cfg.clone()).unwrap())
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert!(!again.changed);
    assert_eq!(restored.content_sha256, again.content_sha256);

    assert_eq!(
        GameClient::new(config())
            .unwrap()
            .master_database_status()
            .await["status"],
        "disabled"
    );
}

#[test]
fn exclusive_file_ownership_ends_while_duplicate_description_remains_open() {
    use crate::file_lock::Exclusive;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("owner.lock");
    let open = || {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap()
    };
    let first = Exclusive::acquire(open()).unwrap();
    let inherited = first.duplicate().unwrap();
    assert!(Exclusive::acquire(open()).is_err());
    drop(first);
    let next = Exclusive::acquire(open()).expect("duplicate must not extend logical ownership");
    drop(inherited);
    assert!(
        Exclusive::acquire(open()).is_err(),
        "old duplicate close must not release the next owner"
    );
    drop(next);
    assert!(Exclusive::acquire(open()).is_ok());
}

#[tokio::test]
async fn database_read_routes_require_public_auth_and_never_fallback_when_disabled() {
    let app = api::router(
        GameClient::new(config()).unwrap(),
        "read".into(),
        "admin".into(),
    );
    for (path, token, expected) in [
        ("/api/v1/master-data/database/manifest", None, 401),
        ("/api/v1/master-data/database/manifest", Some("admin"), 401),
        ("/api/v1/master-data/database/manifest", Some("read"), 503),
        (
            "/api/v1/master-data/database/by-hash/bad/manifest",
            Some("read"),
            400,
        ),
        (
            "/api/v1/master-data/database/history?limit=201",
            Some("read"),
            400,
        ),
        (
            "/api/v1/master-data/database/history?before=0",
            Some("read"),
            400,
        ),
        (
            "/api/v1/master-data/database/history?other=1",
            Some("read"),
            400,
        ),
    ] {
        let mut req = Request::builder().uri(path);
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        assert_eq!(
            app.clone()
                .oneshot(req.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
                .as_u16(),
            expected
        );
    }
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_read_http_integrity_retention_history_and_scope() {
    use crate::{master, master_database as db, master_registry as registry};
    use sqlx::Connection;
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    let (_root, input, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.environment = format!("reader-{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source.clone());
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.master_database = Some(crate::master_database_worker::Config {
        connection: connection.clone(),
        interval_seconds: 86400,
    });
    let scope = registry::Scope {
        region: cfg.region,
        environment: cfg.environment.clone(),
        platform: cfg.platform(),
    };
    let scope_key = serde_json::to_string(&scope).unwrap();
    let reader = db::Reader::new(&connection).unwrap();
    let mut hashes = Vec::new();
    let (mut manifest, decoder, _) = master_fixture();
    for n in 0..3 {
        manifest.version = format!("reader-v{n}");
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        master::import_directory(&input, &source, &decoder).unwrap();
        hashes.push(
            db::publish(&connection, &source, scope.clone())
                .await
                .unwrap()
                .content_sha256,
        );
    }
    let table_gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let mut client = GameClient::new(cfg.clone()).unwrap();
    GameClient::set_test_table_gate(&mut client, table_gate.clone());
    let app = api::router(client, "read".into(), "admin".into());
    let request = |path: String, etag: Option<String>| {
        let app = app.clone();
        async move {
            let mut req = Request::builder()
                .uri(path)
                .header("authorization", "Bearer read");
            if let Some(etag) = etag {
                req = req.header("if-none-match", etag);
            }
            let response = app
                .oneshot(req.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (status, headers, bytes)
        }
    };
    let (status, headers, bytes) =
        request("/api/v1/master-data/database/manifest".into(), None).await;
    assert_eq!(status, 200);
    assert_eq!(headers["x-master-version"], "reader-v2");
    let published: registry::PublishedManifest = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(published.content_sha256, hashes[2]);
    let etag = headers["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        request(
            "/api/v1/master-data/database/manifest".into(),
            Some(format!("W/{etag}"))
        )
        .await
        .0,
        304
    );
    let table_path = format!(
        "/api/v1/master-data/database/by-hash/{}/tables/MasterFixture",
        hashes[1]
    );
    // Database reads do not need the corresponding local files or CURRENT.
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    std::fs::remove_file(source.join("CURRENT")).unwrap();
    let (status, headers, bytes) = request(table_path.clone(), None).await;
    assert_eq!(status, 200);
    assert_eq!(
        bytes.as_ref(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(headers["x-master-version"], "reader-v1");
    assert!(headers["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    std::fs::write(source.join("CURRENT"), current).unwrap();
    let table_etag = headers["etag"].to_str().unwrap().to_owned();
    assert_eq!(
        request(table_path.clone(), Some(table_etag.clone()))
            .await
            .0,
        304
    );
    assert_eq!(table_gate.available(), 1);
    // A 200 keeps the table permit until its body is taken; meanwhile table reads are refused.
    let held = app
        .clone()
        .oneshot(table_admission_get(&table_path, "read", None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    assert_eq!(table_gate.available(), 0);
    assert_eq!(request(table_path.clone(), None).await.0, 503);
    drop(held);
    assert_eq!(table_gate.available(), 1);
    assert_eq!(
        request(
            format!(
                "/api/v1/master-data/database/by-hash/{}/manifest",
                hashes[0]
            ),
            None
        )
        .await
        .0,
        404
    );
    assert_eq!(
        request(
            format!(
                "/api/v1/master-data/database/by-hash/{}/tables/Missing",
                hashes[2]
            ),
            None
        )
        .await
        .0,
        404
    );
    let page = reader.history(&scope, 1, None).await.unwrap();
    assert_eq!(page.entries[0].content_sha256, hashes[2]);
    let cursor = page.next_before.unwrap().parse().unwrap();
    manifest.version = "reader-v3".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let fourth = db::publish(&connection, &source, scope.clone())
        .await
        .unwrap();
    let remaining = reader.history(&scope, 200, Some(cursor)).await.unwrap();
    assert_eq!(
        remaining
            .entries
            .iter()
            .map(|e| &e.content_sha256)
            .collect::<Vec<_>>(),
        [&hashes[1], &hashes[0]]
    );
    assert!(remaining.entries.iter().all(|e| !e.retained));
    assert!(remaining.next_before.is_none());
    // A read queued behind a lock ends at the read deadline (client and server side), not at
    // the writer budget; reads that avoid the locked table and later writes are unaffected.
    let mut short = connection.clone();
    short.timeout_seconds = 600;
    short.read_timeout_seconds = Some(1);
    let short_reader = db::Reader::new(&short).unwrap();
    let mut locker = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    let mut lock = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE public.sirius_master_history IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    assert!(short_reader.history(&scope, 20, None).await.is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(
        short_reader
            .document(&scope, None, None)
            .await
            .unwrap()
            .version,
        "reader-v3"
    );
    lock.rollback().await.unwrap();
    assert!(!short_reader
        .history(&scope, 20, None)
        .await
        .unwrap()
        .entries
        .is_empty());
    assert!(
        !db::publish(&connection, &source, scope.clone())
            .await
            .unwrap()
            .changed
    );
    let (status, _, history) =
        request("/api/v1/master-data/database/history?limit=1".into(), None).await;
    assert_eq!(status, 200);
    let newest = &serde_json::from_slice::<Value>(&history).unwrap()["entries"][0];
    assert_eq!(newest["content_sha256"], fourth.content_sha256);
    assert_eq!(newest["version"], "reader-v3");
    assert!(newest["resource_version"].is_null());
    assert_eq!(newest["file_count"], fourth.tables);
    assert_eq!(newest["total_size"], fourth.bytes);
    assert!(chrono::DateTime::parse_from_rfc3339(newest["published_at"].as_str().unwrap()).is_ok());
    let mut other = scope.clone();
    other.environment.push_str("-missing");
    assert!(matches!(
        reader
            .document(&other, Some(&fourth.content_sha256), None)
            .await,
        Err(db::Error::NotFound)
    ));
    assert!(reader
        .history(&other, 200, None)
        .await
        .unwrap()
        .entries
        .is_empty());
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    let current_table = format!(
        "/api/v1/master-data/database/by-hash/{}/tables/MasterFixture",
        fourth.content_sha256
    );
    let (_, headers, _) = request(current_table.clone(), None).await;
    sqlx::query(
        "UPDATE public.sirius_master_documents SET bytes=$3 WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope_key)
    .bind(&fourth.content_sha256)
    .bind(b"corrupt".as_slice())
    .execute(&mut conn)
    .await
    .unwrap();
    assert_eq!(
        request(
            current_table,
            Some(headers["etag"].to_str().unwrap().into())
        )
        .await
        .0,
        503
    );
    sqlx::query("UPDATE public.sirius_master_snapshots SET manifest=repeat('x',1048577)::bytea WHERE scope=$1 AND content_hash=$2")
        .bind(&scope_key).bind(&fourth.content_sha256).execute(&mut conn).await.unwrap();
    assert_eq!(
        request(
            "/api/v1/master-data/database/manifest".into(),
            Some("*".into())
        )
        .await
        .0,
        503
    );
    // A disconnected database never falls back to the still-valid local snapshot.
    let mut down = cfg;
    down.master_database.as_mut().unwrap().connection.port = 1;
    down.master_database
        .as_mut()
        .unwrap()
        .connection
        .timeout_seconds = 1;
    let unavailable = api::router(
        GameClient::new(down).unwrap(),
        "read".into(),
        "admin".into(),
    );
    let response = unavailable
        .oneshot(
            Request::builder()
                .uri("/api/v1/master-data/database/manifest")
                .header("authorization", "Bearer read")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
}

#[tokio::test]
async fn master_database_migration_verifies_committed_chain_before_connection() {
    use crate::{master, master_database as db, master_registry as registry};
    let cfg = master_database_config();
    let (_root, input, source, _) = registry_fixture();
    let first = registry::current_snapshot(&source).unwrap();
    let (_, decoder, _) = master_fixture();
    master::import_directory(&input, &source, &decoder).unwrap();
    let head = registry::current_snapshot(&source).unwrap();
    // A valid but uncommitted directory must not be discovered by scanning.
    master::import_directory(&input, &source, &decoder).unwrap();
    std::fs::write(source.join("CURRENT"), &head).unwrap();
    let chain = registry::committed_history(&source, registry_scope()).unwrap();
    assert_eq!(chain.entries.len(), 2);
    assert_eq!(chain.entries[0].snapshot, head);
    assert_eq!(chain.entries[1].snapshot, first);
    // A corrupt historical table is rejected even though CURRENT itself is valid.
    std::fs::write(source.join(&first).join("MasterFixture.json"), b"{}").unwrap();
    assert!(matches!(
        db::migrate_history(&cfg, &source, registry_scope()).await,
        Err(db::Error::Snapshot)
    ));
    // Cycles fail closed rather than silently truncating the migration.
    let publication = source.join(&head).join("publication.json");
    let mut record: Value = serde_json::from_slice(&std::fs::read(&publication).unwrap()).unwrap();
    record["previous_snapshot"] = json!(head);
    std::fs::write(&publication, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(registry::committed_history(&source, registry_scope()).is_err());
    // A legacy head remains an explicit boundary, not a guessed directory chronology.
    std::fs::remove_file(&publication).unwrap();
    let chain = registry::committed_history(&source, registry_scope()).unwrap();
    assert!(chain.legacy_boundary);
    assert_eq!(chain.entries.len(), 1);
}

/// The migration source-plan hash exactly as 1.2.x computed it: the History serialization of
/// that release, which had no `resource_version` in its entries.
fn legacy_migration_plan_digest(history: &crate::master_registry::History) -> String {
    fn text<T: serde::Serialize + ?Sized>(value: &T) -> String {
        serde_json::to_string(value).unwrap()
    }
    let entries = history
        .entries
        .iter()
        .map(|e| {
            format!(
                r#"{{"snapshot":{},"version":{},"content_sha256":{},"published_at":{},"file_count":{},"total_size":{}}}"#,
                text(&e.snapshot),
                text(&e.version),
                text(&e.content_sha256),
                text(&e.published_at),
                e.file_count,
                e.total_size
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    crate::master_registry::digest(
        format!(
            r#"{{"schema_version":{},"scope":{},"head":{},"entries":[{entries}],"has_more":{},"next_before":{},"legacy_boundary":{}}}"#,
            history.schema_version,
            text(&history.scope),
            text(&history.head),
            history.has_more,
            text(&history.next_before),
            history.legacy_boundary
        )
        .as_bytes(),
    )
}

#[test]
fn master_database_migration_plan_digest_is_frozen() {
    use crate::{master, master_database as db, master_registry as registry};
    let (_root, input, source, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    master::import_directory_with_resource_version(&input, &source, &decoder, Some("asset-7"))
        .unwrap();
    let history = registry::committed_history(&source, registry_scope()).unwrap();
    assert_eq!(history.entries.len(), 2);
    assert_eq!(
        history.entries[0].resource_version.as_deref(),
        Some("asset-7")
    );
    assert!(history.entries[1].resource_version.is_none());
    let digest = db::migration_plan_digest(&history).unwrap();
    assert_eq!(digest, legacy_migration_plan_digest(&history));
    // The public History shape moved on; the durable receipt format did not.
    assert_ne!(
        digest,
        registry::digest(&serde_json::to_vec(&history).unwrap())
    );
}

#[test]
fn master_database_history_rows_validate_metadata() {
    use crate::master_database::{self as db, Error, HistoryRow};
    let hash = "ab".repeat(32);
    let row = || HistoryRow {
        id: 7,
        content_hash: hash.clone(),
        retained: false,
        published_at: Some("2026-10-01T02:03:04.123456Z".into()),
        version: Some("1.2.3/0123456789abcdef0123456789abcdef".into()),
        resource_version: Some("asset-7".into()),
        file_count: Some(2),
        total_size: Some(4096),
    };
    let entry = serde_json::to_value(db::history_entry(row()).ok().unwrap()).unwrap();
    assert_eq!(
        entry,
        json!({
            "sequence": "7",
            "content_sha256": hash,
            "retained": false,
            "published_at": "2026-10-01T02:03:04.123456Z",
            "version": "1.2.3/0123456789abcdef0123456789abcdef",
            "resource_version": "asset-7",
            "file_count": 2,
            "total_size": 4096,
        })
    );
    // Offsets are normalized to UTC.
    let mut offset = row();
    offset.published_at = Some("2026-10-01T11:03:04+09:00".into());
    let entry = serde_json::to_value(db::history_entry(offset).ok().unwrap()).unwrap();
    assert_eq!(entry["published_at"], "2026-10-01T02:03:04Z");
    // Events written before 1.3.0 (or by a 1.2.x writer) carry no metadata.
    let mut legacy = row();
    legacy.version = None;
    legacy.resource_version = None;
    legacy.file_count = None;
    legacy.total_size = None;
    let entry = serde_json::to_value(db::history_entry(legacy).ok().unwrap()).unwrap();
    for field in ["version", "resource_version", "file_count", "total_size"] {
        assert!(entry[field].is_null(), "{field}");
    }
    assert!(entry["published_at"].is_string());
    let mut unrecorded = row();
    unrecorded.resource_version = None;
    let entry = serde_json::to_value(db::history_entry(unrecorded).ok().unwrap()).unwrap();
    assert!(entry["resource_version"].is_null() && entry["version"].is_string());
    let max_total = crate::master_registry::MAX_TOTAL as i64;
    type Mutation = fn(&mut HistoryRow);
    let invalid: [(&str, Mutation); 15] = [
        ("version without totals", |r| r.file_count = None),
        ("totals without version", |r| {
            r.version = None;
            r.resource_version = None;
        }),
        ("asset without version", |r| {
            r.version = None;
            r.file_count = None;
            r.total_size = None;
        }),
        ("path version", |r| {
            r.version = Some("../secret-version".into())
        }),
        ("path asset", |r| {
            r.resource_version = Some("../secret-asset".into())
        }),
        ("long version", |r| r.version = Some("v".repeat(257))),
        ("no files", |r| r.file_count = Some(0)),
        ("negative files", |r| r.file_count = Some(-1)),
        ("negative size", |r| r.total_size = Some(-4096)),
        ("size below count", |r| r.total_size = Some(1)),
        ("size over bound", |r| {
            r.total_size = Some(crate::master_registry::MAX_TOTAL as i64 + 1)
        }),
        ("no time", |r| r.published_at = None),
        ("bad time", |r| {
            r.published_at = Some("not-a-time-4455".into())
        }),
        ("sequence", |r| r.id = 0),
        ("hash", |r| r.content_hash = "secret-hash".into()),
    ];
    for (name, mutate) in invalid {
        let mut bad = row();
        mutate(&mut bad);
        match db::history_entry(bad) {
            Err(error @ Error::Integrity) => {
                let text = error.to_string();
                for value in ["secret", "4455", "vvvv", "4096"] {
                    assert!(!text.contains(value), "{name}");
                }
            }
            _ => panic!("{name} accepted"),
        }
    }
    let mut bound = row();
    bound.total_size = Some(max_total);
    assert!(db::history_entry(bound).is_ok());
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_migration_atomic_order_retention_replay_and_conflict() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master, master_database as db, master_registry as registry};
    use sqlx::{Connection, Row};
    let mut cfg = master_database_config();
    cfg.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut scope = registry_scope();
    scope.environment = format!("migration-{}", uuid::Uuid::new_v4().simple());
    let key = serde_json::to_string(&scope).unwrap();
    let (_root, input, source, _) = registry_fixture();
    let (mut manifest, decoder, _) = master_fixture();
    for version in ["second", "second", "third"] {
        manifest.version = version.into();
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let asset = (version == "third").then_some("migration-asset-3");
        master::import_directory_with_resource_version(&input, &source, &decoder, asset).unwrap();
    }
    let chain = registry::committed_history(&source, scope.clone()).unwrap();
    assert_eq!(chain.entries.len(), 4);
    assert_eq!(
        chain.entries[0].resource_version.as_deref(),
        Some("migration-asset-3")
    );
    let head = chain.head.clone();
    // Establish schema and a populated unrelated scope; migration must not overwrite it.
    let mut other = scope.clone();
    other.environment.push_str("-other");
    let other_receipt = db::publish(&cfg, &source, other.clone()).await.unwrap();
    assert!(matches!(
        db::migrate_history(&cfg, &source, other.clone()).await,
        Err(db::Error::Integrity)
    ));
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    // The refused migration rolled back its DDL. Create the receipt table via a valid
    // independent migration before injecting a failure in the final transaction write.
    let mut schema_scope = scope.clone();
    schema_scope.environment.push_str("-schema");
    db::migrate_history(&cfg, &source, schema_scope)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_migrations ADD CONSTRAINT sirius_migration_fixture_reject CHECK (publications < 0) NOT VALID")
        .execute(&mut conn).await.unwrap();
    assert!(matches!(
        db::migrate_history(&cfg, &source, scope.clone()).await,
        Err(db::Error::Database)
    ));
    sqlx::query("ALTER TABLE public.sirius_master_migrations DROP CONSTRAINT sirius_migration_fixture_reject")
        .execute(&mut conn).await.unwrap();
    for query in [
        "SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_documents WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_current WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_history WHERE scope=$1",
        "SELECT COUNT(*) FROM public.sirius_master_migrations WHERE scope=$1",
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(count, 0, "partial migration: {query}");
    }
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    assert!(tokio::time::timeout(
        Duration::from_millis(100),
        db::migrate_history(&cfg, &source, scope.clone())
    )
    .await
    .is_err());
    lock.rollback().await.unwrap();
    let (a, b) = tokio::join!(
        db::migrate_history(&cfg, &source, scope.clone()),
        db::migrate_history(&cfg, &source, scope.clone())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.changed, b.changed);
    assert_eq!(a.source_sha256, b.source_sha256);
    assert_eq!(a.publications, 4);
    // The durable receipt keeps the 1.2 plan format, so scopes migrated by 1.2.x replay.
    let stored: String = sqlx::query_scalar(
        "SELECT source_hash FROM public.sirius_master_migrations WHERE scope=$1",
    )
    .bind(&key)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(stored, legacy_migration_plan_digest(&chain));
    assert_eq!(a.source_sha256, stored);
    let rows = sqlx::query("SELECT content_hash,published_at::text AS at,version,resource_version,file_count,total_size FROM public.sirius_master_history WHERE scope=$1 ORDER BY id DESC")
        .bind(&key).fetch_all(&mut conn).await.unwrap();
    assert_eq!(rows.len(), 4);
    for (row, entry) in rows.iter().zip(&chain.entries) {
        assert_eq!(row.get::<String, _>("content_hash"), entry.content_sha256);
        assert_eq!(
            row.get::<Option<String>, _>("version"),
            Some(entry.version.clone())
        );
        assert_eq!(
            row.get::<Option<String>, _>("resource_version"),
            entry.resource_version
        );
        assert_eq!(
            row.get::<Option<i64>, _>("file_count"),
            Some(entry.file_count as i64)
        );
        assert_eq!(
            row.get::<Option<i64>, _>("total_size"),
            Some(entry.total_size as i64)
        );
        let at: String = row.get("at");
        let parsed = chrono::DateTime::parse_from_str(&at, "%Y-%m-%d %H:%M:%S%.f%#z").unwrap();
        assert_eq!(
            parsed.timestamp_micros(),
            entry.published_at.unwrap().timestamp_micros()
        );
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.sirius_master_snapshots WHERE scope=$1")
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(count, 2);
    let reader = db::Reader::new(&cfg).unwrap();
    let page = reader.history(&scope, 20, None).await.unwrap();
    assert_eq!(page.entries.iter().filter(|e| e.retained).count(), 3);
    for (event, entry) in page.entries.iter().zip(&chain.entries) {
        assert_eq!(event.version.as_ref(), Some(&entry.version));
        assert_eq!(event.resource_version, entry.resource_version);
        assert_eq!(
            event.published_at.timestamp_micros(),
            entry.published_at.unwrap().timestamp_micros()
        );
    }
    assert_eq!(registry::current_snapshot(&source).unwrap(), head);
    // A later normal publication advances CURRENT. Replaying the old migration receipt
    // must acknowledge it without rewinding that newer database state.
    manifest.version = "after-migration".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let later = db::publish(&cfg, &source, scope.clone()).await.unwrap();
    assert!(matches!(
        db::migrate_history(&cfg, &source, scope.clone()).await,
        Err(db::Error::Integrity)
    ));
    std::fs::write(source.join("CURRENT"), &head).unwrap();
    assert!(
        !db::migrate_history(&cfg, &source, scope.clone())
            .await
            .unwrap()
            .changed
    );
    let current: String =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(&key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(current, later.content_sha256);
    let other_doc = reader.document(&other, None, None).await.unwrap();
    let other_manifest: registry::PublishedManifest =
        serde_json::from_slice(&other_doc.bytes).unwrap();
    assert_eq!(other_manifest.content_sha256, other_receipt.content_sha256);
    assert_eq!(
        reader
            .history(&scope, 20, None)
            .await
            .unwrap()
            .entries
            .len(),
        5
    );
}

fn standalone_registry_config(directory: std::path::PathBuf) -> crate::registry_service::Config {
    let token_env = format!("SIRIUS_REGISTRY_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "owner-read");
    crate::registry_service::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        token_env,
        scope: registry_scope(),
        regional_paths: false,
        backend: crate::registry_service::Backend::Files { directory },
        owner: None,
        notify: None,
        tls: None,
        logging: None,
        access_log: None,
        http_compression: None,
    }
}
#[tokio::test]
async fn standalone_registry_files_auth_integrity_scope_and_real_consumer() {
    use crate::{master_registry as registry, registry_service as service};
    use axum::body::{to_bytes, Body};
    let (_root, input, source, _) = registry_fixture();
    let cfg = standalone_registry_config(source.clone());
    let app = cfg.prepare().unwrap().router;
    let path = "/api/v1/master-data/manifest";
    for headers in [
        vec![],
        vec!["Bearer wrong"],
        vec!["Bearer owner-read", "Bearer owner-read"],
    ] {
        let mut request = Request::get(path);
        for header in headers {
            request = request.header("authorization", header);
        }
        assert_eq!(
            app.clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            401
        );
    }
    let request = || {
        Request::get(path)
            .header("authorization", "Bearer owner-read")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), 200);
    let manifest: registry::PublishedManifest =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    manifest.validate(&cfg.scope).unwrap();
    let table_path = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        manifest.snapshot, manifest.files[0].sha256
    );
    let reply = app
        .clone()
        .oneshot(
            Request::get(&table_path)
                .header("authorization", "Bearer owner-read")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let etag = reply.headers()["etag"].clone();
    assert_eq!(
        to_bytes(reply.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    let (origin, server) = peer_http_server(app.clone()).await;
    let consumer = tempfile::tempdir().unwrap();
    let consumer_config = master_sync_config(origin, consumer.path().join("master"));
    let sync = crate::master_sync::Syncer::new(
        &consumer_config,
        GameClient::new(consumer_config.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    let (mut next, decoder, _) = master_fixture();
    next.version = "standalone-v2".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    assert_eq!(
        sync.update_once().await.unwrap()["receipt"]["version"],
        "standalone-v2"
    );
    // Old pinned reads remain valid after a new CURRENT publication.
    let cached = app
        .clone()
        .oneshot(
            Request::get(&table_path)
                .header("authorization", "Bearer owner-read")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cached.status(), 304);
    std::fs::write(
        source.join(&manifest.snapshot).join("MasterFixture.json"),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        app.clone()
            .oneshot(
                Request::get(&table_path)
                    .header("authorization", "Bearer owner-read")
                    .header("if-none-match", &etag)
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        503
    );
    server.abort();
    let mut bad = cfg.clone();
    bad.scope.region = crate::region::Region::Cn;
    assert!(bad.prepare().is_err());
    // A Global registry is valid, but never serves this JP directory under its own scope.
    for region in [
        crate::region::Region::Hk,
        crate::region::Region::En,
        crate::region::Region::Kr,
    ] {
        let mut other = cfg.clone();
        other.scope.region = region;
        other.regional_paths = true;
        let app = other.prepare().unwrap().router;
        for (p, status) in [
            (
                format!("/api/v1/{}/master-data/manifest", region.name()),
                503,
            ),
            ("/api/v1/jp/master-data/manifest".to_string(), 404),
        ] {
            assert_eq!(
                app.clone()
                    .oneshot(
                        Request::get(&p)
                            .header("authorization", "Bearer owner-read")
                            .body(Body::empty())
                            .unwrap()
                    )
                    .await
                    .unwrap()
                    .status(),
                status,
                "{p}"
            );
        }
    }
    let mut regional = cfg.clone();
    regional.regional_paths = true;
    let app = regional.prepare().unwrap().router;
    for (p, status) in [
        ("/api/v1/master-data/manifest", 404),
        ("/api/v1/jp/master-data/manifest", 200),
        ("/api/v1/cn/master-data/manifest", 404),
        ("/internal/v1/protocol", 404),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::get(p)
                        .header("authorization", "Bearer owner-read")
                        .body(Body::empty())
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let health = |app: axum::Router| async move {
        let response = app
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 1024).await.unwrap())
            .unwrap()
    };
    let first = health(app.clone()).await;
    assert_eq!(first["service"], "sirius-master-registry");
    assert_eq!(first["version"], env!("CARGO_PKG_VERSION"));
    let second = health(app).await;
    assert!(second["uptime_secs"].as_u64().unwrap() >= first["uptime_secs"].as_u64().unwrap());
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("invalid.yaml");
    std::fs::write(&path, vec![b' '; 65537]).unwrap();
    assert!(service::Config::load(&path).is_err());
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn standalone_registry_postgres_pinned_contract_consumer_and_outage() {
    use axum::body::{to_bytes, Body};
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master_database as db, master_registry as registry, registry_service as service};
    use sqlx::Connection;
    let mut connection = master_database_config();
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = standalone_registry_config(source.clone());
    cfg.scope.environment = format!("registry-{}", uuid::Uuid::new_v4().simple());
    db::publish(&connection, &source, cfg.scope.clone())
        .await
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: connection.clone(),
    };
    // No local Master directory or proto path participates in serving the database.
    std::fs::remove_dir_all(&source).unwrap();
    let app = cfg.prepare().unwrap().router;
    let auth = |path: &str| {
        Request::get(path)
            .header("authorization", "Bearer owner-read")
            .body(Body::empty())
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(auth("/api/v1/master-data/manifest"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let manifest: registry::PublishedManifest =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(
        manifest.snapshot,
        format!("master-{}", manifest.content_sha256)
    );
    manifest.validate(&cfg.scope).unwrap();
    let table = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        manifest.snapshot, manifest.files[0].sha256
    );
    let response = app.clone().oneshot(auth(&table)).await.unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].clone();
    assert_eq!(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    for p in [
        format!(
            "/api/v1/master-data/by-hash/{}/manifest",
            manifest.content_sha256
        ),
        format!(
            "/api/v1/master-data/snapshots/{}/manifest",
            manifest.snapshot
        ),
    ] {
        let reply = app.clone().oneshot(auth(&p)).await.unwrap();
        assert_eq!(reply.status(), 200);
        let pinned: registry::PublishedManifest =
            serde_json::from_slice(&to_bytes(reply.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(pinned.snapshot, manifest.snapshot);
    }
    let (origin, server) = peer_http_server(app.clone()).await;
    let consumer = tempfile::tempdir().unwrap();
    let mut cc = master_sync_config(origin, consumer.path().join("master"));
    cc.environment = cfg.scope.environment.clone();
    let sync = crate::master_sync::Syncer::new(&cc, GameClient::new(cc.clone()).unwrap()).unwrap();
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    let key = serde_json::to_string(&cfg.scope).unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    sqlx::query("UPDATE public.sirius_master_documents SET bytes=$2 WHERE scope=$1")
        .bind(&key)
        .bind(b"{}".as_slice())
        .execute(&mut conn)
        .await
        .unwrap();
    let request = Request::get(&table)
        .header("authorization", "Bearer owner-read")
        .header("if-none-match", etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 503);
    assert!(sync.update_once().await.is_ok()); // Already verified local content needs no table redownload.
    let history = app
        .oneshot(auth("/api/v1/master-data/history"))
        .await
        .unwrap();
    assert_eq!(history.status(), 200);
    let body: Value =
        serde_json::from_slice(&to_bytes(history.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["backend"], "postgres");
    let entry = &body["history"]["entries"][0];
    assert_eq!(entry["content_sha256"], manifest.content_sha256);
    assert_eq!(entry["version"], manifest.version);
    assert!(entry["resource_version"].is_null());
    assert_eq!(entry["file_count"], manifest.files.len());
    assert_eq!(
        entry["total_size"],
        manifest.files.iter().map(|f| f.size).sum::<u64>()
    );
    assert!(entry["published_at"].is_string());
    server.abort();
    connection.port = 1;
    cfg.backend = service::Backend::Postgres { connection };
    let app = cfg.prepare().unwrap().router;
    assert_eq!(
        app.oneshot(auth("/api/v1/master-data/manifest"))
            .await
            .unwrap()
            .status(),
        503
    );
}

static BUNDLE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn unpack_master_bundle(bytes: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    use std::io::Read;
    let mut archive = tar::Archive::new(bytes);
    let mut files = std::collections::BTreeMap::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        assert!(entry.header().entry_type().is_file());
        assert_eq!(entry.header().mode().unwrap(), 0o644);
        assert_eq!(entry.header().mtime().unwrap(), 0);
        let path = entry.path().unwrap().to_str().unwrap().to_owned();
        let mut body = Vec::new();
        entry.read_to_end(&mut body).unwrap();
        assert!(files.insert(path, body).is_none());
    }
    files
}
#[tokio::test]
async fn master_bundle_pins_verifies_limits_admission_and_cleans_cancellation() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    use crate::{master_bundle as bundle, master_registry as registry};
    use axum::body::to_bytes;
    let (_root, input, source, _) = registry_fixture();
    let doc = registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: registry::PublishedManifest = serde_json::from_slice(&doc.bytes).unwrap();
    let original = manifest.snapshot.clone();
    std::fs::write(
        source.join(&original).join("unlisted.json"),
        b"{\"private\":true}",
    )
    .unwrap();
    let (mut newer, decoder, _) = master_fixture();
    newer.version = "during-bundle".into();
    let decoder = Arc::new(decoder);
    let archive = bundle::build(
        manifest.clone(),
        |file| {
            let root = source.clone();
            let input = input.clone();
            let id = original.clone();
            let newer = newer.clone();
            let decoder = decoder.clone();
            async move {
                std::fs::write(
                    input.join("MasterManifest.json"),
                    serde_json::to_vec(&newer).unwrap(),
                )
                .unwrap();
                crate::master::import_directory(&input, &root, &decoder).unwrap();
                registry::table(
                    &root,
                    crate::region::Region::Jp,
                    &id,
                    file.name.strip_suffix(".json").unwrap(),
                    &file.sha256,
                )
                .map(|d| d.bytes)
                .map_err(|_| crate::error::AppError::MasterUnavailable)
            }
        },
        bundle::permit().unwrap(),
    )
    .await
    .unwrap();
    assert_ne!(registry::current_snapshot(&source).unwrap(), original);
    let response = archive
        .response(
            Default::default(),
            &manifest.version,
            &manifest.content_sha256,
        )
        .unwrap();
    let length = response.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    // Admission spans both construction and the response body lifetime.
    let second = bundle::permit().unwrap();
    assert!(bundle::permit().is_err());
    drop(second);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(bytes.len(), length);
    assert_eq!(etag, format!("\"{}\"", registry::digest(&bytes)));
    let files = unpack_master_bundle(&bytes);
    assert_eq!(files.len(), 2);
    assert_eq!(
        files["tables/MasterFixture.json"],
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    let packed: registry::PublishedManifest =
        serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
    assert_eq!(packed.snapshot, original);
    assert!(bundle::build(
        manifest.clone(),
        |_| async { Ok(b"{}".to_vec()) },
        bundle::permit().unwrap()
    )
    .await
    .is_err());
    let task = tokio::spawn(bundle::build(
        manifest.clone(),
        |_| async { std::future::pending().await },
        bundle::permit().unwrap(),
    ));
    tokio::task::yield_now().await;
    task.abort();
    let _ = task.await;
    // A canceled blocking write may finish briefly, but must release its anonymous file/permit.
    let both = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(first) = bundle::permit() {
                if let Ok(second) = bundle::permit() {
                    break (first, second);
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(both);
}

#[tokio::test]
async fn master_bundle_file_http_auth_pinned_hash_conditional_and_corruption() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    use axum::body::{to_bytes, Body};
    let (_root, input, source, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(source.clone());
    let proxy = api::router(client(&game, cfg), "owner-read".into(), "admin".into());
    let standalone = standalone_registry_config(source.clone())
        .prepare()
        .unwrap()
        .router;
    let doc = crate::master_registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&doc.bytes).unwrap();
    let (mut newer, decoder, _) = master_fixture();
    newer.version = "bundle-newer".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let path = format!(
        "/api/v1/master-data/by-hash/{}/bundle",
        manifest.content_sha256
    );
    for app in [proxy, standalone] {
        assert_eq!(
            app.clone()
                .oneshot(Request::get(&path).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            401
        );
        let request = || {
            Request::get(&path)
                .header("authorization", "Bearer owner-read")
                .body(Body::empty())
                .unwrap()
        };
        let response = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "application/x-tar");
        let etag = response.headers()["etag"].clone();
        let files =
            unpack_master_bundle(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap());
        let packed: Value = serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
        assert_eq!(packed["snapshot"], manifest.snapshot);
        let cached = || {
            Request::get(&path)
                .header("authorization", "Bearer owner-read")
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(app.clone().oneshot(cached()).await.unwrap().status(), 304);
        let table = source.join(&manifest.snapshot).join("MasterFixture.json");
        let before = std::fs::read(&table).unwrap();
        std::fs::write(&table, b"{}").unwrap();
        let rejected = app.oneshot(cached()).await.unwrap();
        assert_eq!(rejected.status(), 503);
        assert_eq!(rejected.headers()["content-type"], "application/json");
        std::fs::write(table, before).unwrap();
    }
}

/// A proxy router over `registry_fixture()` whose table reads use `gate`.
async fn table_admission_proxy(
    gate: crate::master_admission::Gate,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    String,
    axum::Router,
    Fixture,
) {
    let (root, _input, output, receipt) = registry_fixture();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let mut c = client(&f, cfg);
    GameClient::set_test_table_gate(&mut c, gate);
    let app = api::router(c, "api".into(), "internal".into());
    let manifest = crate::master_registry::manifest(&output, None, registry_scope()).unwrap();
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&manifest.bytes).unwrap();
    let pinned = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        receipt.snapshot, manifest.files[0].sha256
    );
    (root, output.join(receipt.snapshot), pinned, app, f)
}
fn table_admission_get(path: &str, token: &str, etag: Option<&str>) -> Request<axum::body::Body> {
    let mut request = Request::get(path).header("authorization", format!("Bearer {token}"));
    if let Some(etag) = etag {
        request = request.header("if-none-match", etag);
    }
    request.body(axum::body::Body::empty()).unwrap()
}
const TABLE_ADMISSION_CURRENT: &str = "/api/v1/master-data/tables/MasterFixture";
#[tokio::test]
async fn master_table_admission_saturation_rejects_tables_but_serves_manifests() {
    let gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let (_root, snapshot, pinned, app, f) = table_admission_proxy(gate.clone()).await;
    let held = app
        .clone()
        .oneshot(table_admission_get(TABLE_ADMISSION_CURRENT, "api", None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    assert_eq!(gate.available(), 0);
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let started = std::time::Instant::now();
        let (status, headers, bytes) = conditional_get(&app, path, "api", None).await;
        assert_eq!(status, 503, "{path}");
        assert!(started.elapsed() >= Duration::from_millis(50), "{path}");
        assert!(headers.get("etag").is_none());
        let error: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(error["code"], "master_unavailable");
    }
    let snapshot_manifest = format!(
        "/api/v1/master-data/snapshots/{}/manifest",
        snapshot.file_name().unwrap().to_str().unwrap()
    );
    for path in [
        "/api/v1/master-data/manifest",
        "/api/v1/master-data",
        "/api/v1/master-data/history",
        snapshot_manifest.as_str(),
    ] {
        assert_eq!(
            conditional_get(&app, path, "api", None).await.0,
            200,
            "{path}"
        );
    }
    let bytes = held.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        bytes.as_ref(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(gate.available(), 1);
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        assert_eq!(conditional_get(&app, path, "api", None).await.0, 200);
        assert_eq!(gate.available(), 1);
    }
    assert!(f.received.lock().unwrap().is_empty());
}
#[tokio::test]
async fn master_table_admission_releases_on_304_error_and_disconnect() {
    let gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let (_root, snapshot, pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let (status, headers, _) = conditional_get(&app, path, "api", None).await;
        assert_eq!(status, 200);
        let etag = headers["etag"].to_str().unwrap().to_owned();
        let unchanged = app
            .clone()
            .oneshot(table_admission_get(path, "api", Some(&etag)))
            .await
            .unwrap();
        assert_eq!(unchanged.status(), 304, "{path}");
        assert_eq!(gate.available(), 1, "{path}");
        // A dropped 200 (client disconnect or HEAD) releases with its body.
        let full = app
            .clone()
            .oneshot(table_admission_get(path, "api", None))
            .await
            .unwrap();
        assert_eq!(full.status(), 200);
        assert_eq!(gate.available(), 0);
        drop(full);
        assert_eq!(gate.available(), 1);
    }
    let missing = app
        .clone()
        .oneshot(table_admission_get(
            "/api/v1/master-data/tables/MasterMissing",
            "api",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    assert_eq!(gate.available(), 1);
    std::fs::write(snapshot.join("MasterFixture.json"), b"[]").unwrap();
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let corrupt = app
            .clone()
            .oneshot(table_admission_get(path, "api", None))
            .await
            .unwrap();
        assert_eq!(corrupt.status(), 503, "{path}");
        assert_eq!(gate.available(), 1, "{path}");
    }
}
#[tokio::test]
async fn master_table_admission_keeps_content_length() {
    use axum::body::HttpBody;
    let gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let (_root, _snapshot, pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    let fixture = include_bytes!("../tests/fixtures/master-synthetic.json");
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let response = app
            .clone()
            .oneshot(table_admission_get(path, "api", None))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.body().size_hint().exact(),
            Some(fixture.len() as u64),
            "{path}"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), fixture);
        assert_eq!(gate.available(), 1);
    }
}
#[tokio::test]
async fn master_table_admission_waits_fifo_before_rejecting() {
    let gate = crate::master_admission::Gate::new(1, Duration::from_secs(2));
    let (_root, _snapshot, _pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    let held = app
        .clone()
        .oneshot(table_admission_get(TABLE_ADMISSION_CURRENT, "api", None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    let waiting = tokio::spawn(app.clone().oneshot(table_admission_get(
        TABLE_ADMISSION_CURRENT,
        "api",
        None,
    )));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished());
    drop(held);
    let response = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(gate.available(), 0);
    drop(response);
    assert_eq!(gate.available(), 1);
}
#[tokio::test]
async fn master_table_admission_cancelled_request_releases_permit() {
    let gate = crate::master_admission::Gate::new(1, Duration::from_secs(2));
    let (_root, _snapshot, pinned, app, _f) = table_admission_proxy(gate.clone()).await;
    let released = |gate: crate::master_admission::Gate| async move {
        tokio::time::timeout(Duration::from_secs(2), async {
            while gate.available() != 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    };
    // Cancelled during the read: a still-running blocking read may hold the permit briefly.
    for path in [TABLE_ADMISSION_CURRENT, pinned.as_str()] {
        let task = tokio::spawn(app.clone().oneshot(table_admission_get(path, "api", None)));
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        released(gate.clone()).await;
    }
    // Cancelled while queued: the abandoned waiter never takes a permit.
    let held = app
        .clone()
        .oneshot(table_admission_get(TABLE_ADMISSION_CURRENT, "api", None))
        .await
        .unwrap();
    let task = tokio::spawn(app.clone().oneshot(table_admission_get(
        TABLE_ADMISSION_CURRENT,
        "api",
        None,
    )));
    tokio::time::sleep(Duration::from_millis(20)).await;
    task.abort();
    let _ = task.await;
    drop(held);
    released(gate.clone()).await;
    assert_eq!(
        conditional_get(&app, TABLE_ADMISSION_CURRENT, "api", None)
            .await
            .0,
        200
    );
    assert_eq!(gate.available(), 1);
}
/// Through hyper, a 200 keeps its permit while a client that does not read leaves the body
/// unsent. `oneshot` never polls the body, so it cannot see hyper drop a body at its end.
#[tokio::test]
async fn master_table_admission_holds_permit_until_the_connection_takes_the_body() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Larger than loopback socket buffers and hyper's write buffer together.
    const SIZE: usize = 32 * 1024 * 1024;
    let gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let admitted = gate.clone();
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(move || {
            let gate = admitted.clone();
            async move {
                let admission = gate.admit().await.unwrap();
                admission.attach(axum::response::Response::new(axum::body::Body::from(
                    vec![b'x'; SIZE],
                )))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(64 * 1024).unwrap();
    let mut stream = socket.connect(address).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut status = [0u8; 12];
    stream.read_exact(&mut status).await.unwrap();
    assert_eq!(&status, b"HTTP/1.1 200");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        gate.available(),
        0,
        "released while the body was still queued"
    );
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).await.unwrap();
    let head_end = rest.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&rest[..head_end]).to_ascii_lowercase();
    assert!(
        head.contains(&format!("content-length: {SIZE}\r\n")),
        "{head}"
    );
    assert_eq!(rest.len() - head_end, SIZE);
    assert!(rest[head_end..].iter().all(|b| *b == b'x'));
    tokio::time::timeout(Duration::from_secs(2), async {
        while gate.available() != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    server.abort();
}
/// The database table route admits before it contacts PostgreSQL: a listener that drops every
/// connection stands in for the database, and records the free permits at each attempt.
#[tokio::test]
async fn master_database_table_admission_precedes_the_read() {
    let gate = crate::master_admission::Gate::new(1, Duration::from_millis(200));
    let database = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut connection = master_database_config();
    connection.port = database.local_addr().unwrap().port();
    connection.password_env = format!("SIRIUS_TEST_ADMISSION_DB_{}", uuid::Uuid::new_v4().simple());
    connection.read_timeout_seconds = Some(2);
    std::env::set_var(&connection.password_env, "unused-password");
    let (attempts, mut attempted) = tokio::sync::mpsc::unbounded_channel();
    let observed = gate.clone();
    let acceptor = tokio::spawn(async move {
        loop {
            let (socket, _) = database.accept().await.unwrap();
            attempts.send(observed.available()).unwrap();
            drop(socket);
        }
    });
    let directory = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(directory.path().to_path_buf());
    cfg.master_database = Some(crate::master_database_worker::Config {
        connection,
        interval_seconds: 86400,
    });
    let mut client = GameClient::new(cfg).unwrap();
    GameClient::set_test_table_gate(&mut client, gate.clone());
    let app = api::router(client, "read".into(), "admin".into());
    let hash = "a".repeat(64);
    let table = format!("/api/v1/master-data/database/by-hash/{hash}/tables/MasterFixture");
    let manifest = format!("/api/v1/master-data/database/by-hash/{hash}/manifest");
    // Saturated: the table read waits out the gate and never reaches the database.
    let held = gate.admit().await.unwrap();
    let started = std::time::Instant::now();
    let (status, headers, bytes) = conditional_get(&app, &table, "read", None).await;
    assert_eq!(status, 503);
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(headers.get("etag").is_none());
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["code"], "master_unavailable");
    assert!(attempted.try_recv().is_err());
    // Malformed requests are rejected before they could queue.
    let started = std::time::Instant::now();
    let malformed = format!("/api/v1/master-data/database/by-hash/{hash}/tables/..");
    assert_eq!(conditional_get(&app, &malformed, "read", None).await.0, 400);
    assert!(started.elapsed() < Duration::from_millis(200));
    // Manifests are not admitted: they reach the database with the gate still saturated.
    assert_eq!(conditional_get(&app, &manifest, "read", None).await.0, 503);
    assert_eq!(attempted.recv().await, Some(0));
    drop(held);
    while attempted.try_recv().is_ok() {}
    // Admitted: the permit is held while the database is contacted, and the error releases it.
    assert_eq!(conditional_get(&app, &table, "read", None).await.0, 503);
    assert_eq!(gate.available(), 1);
    let mut seen = Vec::new();
    while let Ok(available) = attempted.try_recv() {
        seen.push(available);
    }
    assert!(!seen.is_empty() && seen.iter().all(|a| *a == 0), "{seen:?}");
    acceptor.abort();
}
#[tokio::test]
async fn registry_service_table_admission() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    use crate::master_registry as registry;
    let (_root, _input, source, _) = registry_fixture();
    let gate = crate::master_admission::Gate::new(1, Duration::from_millis(50));
    let app = standalone_registry_config(source.clone())
        .prepare_with_table_gate(gate.clone())
        .unwrap()
        .router;
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&source, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let table = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{}",
        manifest.snapshot, manifest.files[0].sha256
    );
    let token = "owner-read";
    let held = app
        .clone()
        .oneshot(table_admission_get(&table, token, None))
        .await
        .unwrap();
    assert_eq!(held.status(), 200);
    let etag = held.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(gate.available(), 0);
    let (status, _, bytes) = conditional_get(&app, &table, token, None).await;
    assert_eq!(status, 503);
    let error: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error["code"], "master_unavailable");
    // Malformed requests are rejected before they could queue.
    let malformed = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/zz",
        manifest.snapshot
    );
    let started = std::time::Instant::now();
    assert_eq!(conditional_get(&app, &malformed, token, None).await.0, 400);
    assert!(started.elapsed() < Duration::from_millis(50));
    let by_hash = format!(
        "/api/v1/master-data/by-hash/{}/manifest",
        manifest.content_sha256
    );
    let snapshot = format!(
        "/api/v1/master-data/snapshots/{}/manifest",
        manifest.snapshot
    );
    for path in [
        "/api/v1/master-data/manifest",
        "/api/v1/master-data/history",
        by_hash.as_str(),
        snapshot.as_str(),
        // Bundle table loads stay under the bundle gate only.
        "/api/v1/master-data/bundle",
    ] {
        assert_eq!(
            conditional_get(&app, path, token, None).await.0,
            200,
            "{path}"
        );
    }
    let bytes = held.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        bytes.as_ref(),
        include_bytes!("../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(gate.available(), 1);
    let unchanged = app
        .clone()
        .oneshot(table_admission_get(&table, token, Some(&etag)))
        .await
        .unwrap();
    assert_eq!(unchanged.status(), 304);
    assert_eq!(gate.available(), 1);
    assert_eq!(conditional_get(&app, &table, token, None).await.0, 200);
    assert_eq!(gate.available(), 1);
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_bundle_postgres_http_integrity_and_retention() {
    let _database = POSTGRES_TEST_LOCK.lock().await;
    let _bundle = BUNDLE_TEST_LOCK.lock().await;
    use crate::{master_database as db, master_registry as registry, registry_service as service};
    use axum::body::{to_bytes, Body};
    use sqlx::Connection;
    let mut connection = master_database_config();
    connection.keep_snapshots = 1;
    connection.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let (_root, input, source, _) = registry_fixture();
    let mut cfg = standalone_registry_config(source.clone());
    cfg.scope.environment = format!("bundle-{}", uuid::Uuid::new_v4().simple());
    let receipt = db::publish(&connection, &source, cfg.scope.clone())
        .await
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: connection.clone(),
    };
    let app = cfg.prepare().unwrap().router;
    let path = format!(
        "/api/v1/master-data/by-hash/{}/bundle",
        receipt.content_sha256
    );
    let request = |path: &str| {
        Request::get(path)
            .header("authorization", "Bearer owner-read")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request(&path)).await.unwrap();
    assert_eq!(response.status(), 200);
    let etag = response.headers()["etag"].clone();
    let files = unpack_master_bundle(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap());
    let packed: registry::PublishedManifest =
        serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
    assert_eq!(
        packed.snapshot,
        format!("master-{}", receipt.content_sha256)
    );
    packed.validate(&cfg.scope).unwrap();
    assert_eq!(
        registry::digest(&files["tables/MasterFixture.json"]),
        packed.files[0].sha256
    );
    let mut conn = sqlx::PgConnection::connect_with(&connection.options().unwrap())
        .await
        .unwrap();
    let key = serde_json::to_string(&cfg.scope).unwrap();
    sqlx::query("UPDATE public.sirius_master_documents SET bytes=$2 WHERE scope=$1")
        .bind(&key)
        .bind(b"{}".as_slice())
        .execute(&mut conn)
        .await
        .unwrap();
    let cached = Request::get(&path)
        .header("authorization", "Bearer owner-read")
        .header("if-none-match", etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(cached).await.unwrap().status(), 503);
    let (mut next, decoder, _) = master_fixture();
    next.version = "after-bundle".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    db::publish(&connection, &source, cfg.scope.clone())
        .await
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request(&path)).await.unwrap().status(),
        404
    );
    let current = app
        .oneshot(request("/api/v1/master-data/bundle"))
        .await
        .unwrap();
    assert_eq!(current.status(), 200);
    let files = unpack_master_bundle(&to_bytes(current.into_body(), 1024 * 1024).await.unwrap());
    let packed: registry::PublishedManifest =
        serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
    assert_eq!(packed.version, "after-bundle");
}

fn registry_owner_config(
    origin: String,
    directory: std::path::PathBuf,
) -> crate::registry_service::Config {
    let mut cfg = standalone_registry_config(directory.clone());
    std::env::set_var(&cfg.token_env, "registry-read");
    let internal = format!("SIRIUS_REGISTRY_ADMIN_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&internal, "registry-admin");
    cfg.owner = Some(crate::registry_owner::Config {
        source: master_sync_config(origin, directory).master_sync,
        local_interval_seconds: None,
        internal_token_env: internal,
        staging_directory: None,
        retention: None,
    });
    cfg
}
async fn registry_owner_wait(owner: &crate::registry_owner::Worker, status: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = owner.status().await;
            if value["status"] == status {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn standalone_registry_owner_start_hint_recovery_auth_and_shutdown() {
    use axum::{body::Body, response::IntoResponse};
    use std::sync::atomic::{AtomicU8, Ordering};
    let (_root, input, source, _) = registry_fixture();
    let mode = Arc::new(AtomicU8::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let state = mode.clone();
    let signal = entered.clone();
    let app = standalone_registry_config(source.clone())
        .prepare()
        .unwrap()
        .router
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let state = state.clone();
                let signal = signal.clone();
                async move {
                    match state.load(Ordering::SeqCst) {
                        1 => axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        2 => {
                            signal.notify_one();
                            std::future::pending().await
                        }
                        _ => next.run(request).await,
                    }
                }
            },
        ));
    let (origin, server) = peer_http_server(app).await;
    let local = tempfile::tempdir().unwrap();
    let output = local.path().join("master");
    let mut cfg = registry_owner_config(origin, output.clone());
    cfg.owner
        .as_mut()
        .unwrap()
        .source
        .as_mut()
        .unwrap()
        .request_timeout_ms = 60_000;
    cfg.owner
        .as_mut()
        .unwrap()
        .source
        .as_mut()
        .unwrap()
        .timeout_seconds = 60;
    let prepared = cfg.prepare().unwrap();
    let app = prepared.router;
    let worker = prepared.owner.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    let first = registry_owner_wait(&worker, "ready").await;
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let status = "/internal/v1/master-data/updater";
    let refresh = "/internal/v1/master-data/refresh";
    for token in ["registry-read", "owner-read", "wrong"] {
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::get(status)
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            401
        );
    }
    let response = app
        .clone()
        .oneshot(
            Request::get(status)
                .header("authorization", "Bearer registry-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), 16384)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(
        !text.contains("registry-admin")
            && !text.contains("owner-read")
            && !text.contains(&output.to_string_lossy().to_string())
    );
    mode.store(1, Ordering::SeqCst);
    let request = || {
        Request::post(refresh)
            .header("authorization", "Bearer registry-admin")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(app.clone().oneshot(request()).await.unwrap().status(), 202);
    let failed = registry_owner_wait(&worker, "failed").await;
    assert_eq!(failed["last_success"], first["last_success"]);
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "registry-owner-second".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    mode.store(0, Ordering::SeqCst);
    let mut hint = crate::master_sync::UpdateHint {
        scope: cfg.scope.clone(),
        content_sha256: "0".repeat(64),
    };
    hint.scope.environment = "wrong".into();
    let hint_request = |hint: &crate::master_sync::UpdateHint| {
        Request::post("/internal/v1/master-data/sync")
            .header("authorization", "Bearer registry-admin")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(hint).unwrap()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(hint_request(&hint))
            .await
            .unwrap()
            .status(),
        400
    );
    hint.scope = cfg.scope.clone();
    assert_eq!(
        app.clone()
            .oneshot(hint_request(&hint))
            .await
            .unwrap()
            .status(),
        202
    );
    let ready = registry_owner_wait(&worker, "ready").await;
    assert_eq!(
        ready["last_success"]["receipt"]["sync"]["receipt"]["version"],
        "registry-owner-second"
    );
    mode.store(2, Ordering::SeqCst);
    worker.refresh();
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(worker.status().await["status"], "stopped");
    server.abort();
    let mut bad = cfg.clone();
    std::env::set_var(
        &bad.owner.as_ref().unwrap().internal_token_env,
        "registry-read",
    );
    assert!(bad.prepare().is_err());
    std::env::set_var(
        &bad.owner.as_ref().unwrap().internal_token_env,
        "registry-admin",
    );
    bad.owner.as_mut().unwrap().staging_directory = Some(output);
    assert!(bad.prepare().is_err());
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn standalone_registry_owner_database_failure_retry_and_canceled_publish() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master_database as db, registry_service as service};
    use sqlx::Connection;
    let (_root, input, source, _) = registry_fixture();
    let mut upstream = standalone_registry_config(source.clone());
    upstream.scope.environment = format!("owner-{}", uuid::Uuid::new_v4().simple());
    let (origin, server) = peer_http_server(upstream.prepare().unwrap().router).await;
    let local = tempfile::tempdir().unwrap();
    let output = local.path().join("master");
    let mut cfg = registry_owner_config(origin, output.clone());
    cfg.scope = upstream.scope.clone();
    let mut database = master_database_config();
    database.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: database.clone(),
    };
    cfg.owner.as_mut().unwrap().staging_directory = Some(output.clone());
    let worker = cfg.prepare().unwrap().owner.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    let first = registry_owner_wait(&worker, "ready").await;
    let old = first["last_success"]["receipt"]["database"]["content_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut conn = sqlx::PgConnection::connect_with(&database.options().unwrap())
        .await
        .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_owner_fixture_reject CHECK (name <> 'MasterFixture.json') NOT VALID").execute(&mut conn).await.unwrap();
    let (mut next, decoder, _) = master_fixture();
    next.version = format!("owner-next-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    worker.refresh();
    let failed = registry_owner_wait(&worker, "failed").await;
    assert_eq!(failed["error_code"], "database_publish_failed");
    assert_eq!(failed["last_success"], first["last_success"]);
    let reader = db::Reader::new(&database).unwrap();
    let document = reader.document(&cfg.scope, None, None).await.unwrap();
    let saved: Value = serde_json::from_slice(&document.bytes).unwrap();
    assert_eq!(saved["content_sha256"], old);
    let local_current = crate::master_registry::manifest(&output, None, cfg.scope.clone()).unwrap();
    let local_current: Value = serde_json::from_slice(&local_current.bytes).unwrap();
    assert_eq!(local_current["version"], next.version);
    sqlx::query(
        "ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_owner_fixture_reject",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    worker.refresh();
    let ready = registry_owner_wait(&worker, "ready").await;
    assert_eq!(
        ready["last_success"]["receipt"]["sync"]["action"],
        "unchanged"
    );
    assert_ne!(
        ready["last_success"]["receipt"]["database"]["content_sha256"],
        old
    );
    let mut lock = conn.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *lock)
        .await
        .unwrap();
    worker.refresh();
    registry_owner_wait(&worker, "running").await;
    tokio::time::timeout(Duration::from_secs(3),async { loop {
        sqlx::query("SELECT pg_stat_clear_snapshot()").execute(&mut *lock).await.unwrap();
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE application_name='sirius-master-database' AND wait_event_type='Lock' AND wait_event='advisory')").fetch_one(&mut *lock).await.unwrap();
        if waiting {break;}
        tokio::time::sleep(Duration::from_millis(10)).await;
    }}).await.unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    lock.rollback().await.unwrap();
    let restarted = cfg.prepare().unwrap().owner.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(restarted.clone().run(receiver));
    let status = registry_owner_wait(&restarted, "ready").await;
    assert_eq!(
        status["last_success"]["receipt"]["database"]["changed"],
        false
    );
    shutdown.send(true).unwrap();
    task.await.unwrap();
    server.abort();
}

#[tokio::test]
#[ignore = "runs a real 60-second registry owner retry interval"]
async fn standalone_registry_owner_periodic_retry_without_hint() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_root, _input, source, _) = registry_fixture();
    let deny = Arc::new(AtomicBool::new(true));
    let state = deny.clone();
    let app = standalone_registry_config(source)
        .prepare()
        .unwrap()
        .router
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let deny = state.clone();
                async move {
                    if deny.load(Ordering::SeqCst) {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    } else {
                        next.run(request).await
                    }
                }
            },
        ));
    let (origin, server) = peer_http_server(app).await;
    let local = tempfile::tempdir().unwrap();
    let cfg = registry_owner_config(origin, local.path().join("master"));
    let owner = cfg.prepare().unwrap().owner.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(owner.clone().run(receiver));
    registry_owner_wait(&owner, "failed").await;
    let start = tokio::time::Instant::now();
    deny.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(70), async {
        loop {
            if owner.status().await["status"] == "ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(59));
    shutdown.send(true).unwrap();
    task.await.unwrap();
    server.abort();
}

#[tokio::test]
async fn registry_local_publication_requires_admin_and_verifies_without_installing() {
    use axum::body::Body;
    let (_root, input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), source.clone());
    cfg.owner.as_mut().unwrap().source = None;
    let prepared = cfg.prepare().unwrap();
    let worker = prepared.owner.unwrap();
    let app = prepared.router;
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    let initial = registry_owner_wait(&worker, "ready").await;
    let old_hash = initial["last_success"]["receipt"]["local"]["content_sha256"].clone();
    let path = "/internal/v1/master-data/publish";
    let request = |path: &str, token: &str| {
        Request::post(path)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(request(path, "registry-read"))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        app.clone()
            .oneshot(request(
                "/internal/v1/master-data/refresh",
                "registry-admin"
            ))
            .await
            .unwrap()
            .status(),
        404
    );
    let (mut next, decoder, _) = master_fixture();
    next.version = "local-publication".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    assert_eq!(
        app.clone()
            .oneshot(request(path, "registry-admin"))
            .await
            .unwrap()
            .status(),
        202
    );
    let good = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let value = worker.status().await;
            if value["status"] == "ready"
                && value["last_success"]["receipt"]["local"]["content_sha256"] != old_hash
            {
                break value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    let table = source
        .join(String::from_utf8(before.clone()).unwrap())
        .join("MasterFixture.json");
    let bytes = std::fs::read(&table).unwrap();
    std::fs::write(&table, b"{}").unwrap();
    worker.publish_local();
    let failed = registry_owner_wait(&worker, "failed").await;
    assert_eq!(failed["error_code"], "local_verification_failed");
    assert_eq!(failed["last_success"], good["last_success"]);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    std::fs::write(table, bytes).unwrap();
    worker.publish_local();
    registry_owner_wait(&worker, "ready").await;
    shutdown.send(true).unwrap();
    task.await.unwrap();
    let mut bad = cfg.clone();
    bad.owner.as_mut().unwrap().local_interval_seconds = Some(0);
    assert!(bad.prepare().is_err());
}

#[tokio::test]
async fn registry_local_publication_does_not_contact_a_failing_source() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new().fallback(move || {
        count.fetch_add(1, Ordering::SeqCst);
        async { axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response() }
    });
    let (origin, server) = peer_http_server(app).await;
    let (_root, _input, source, _) = registry_fixture();
    let cfg = registry_owner_config(origin, source.clone());
    let worker = cfg.prepare().unwrap().owner.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    registry_owner_wait(&worker, "failed").await;
    let contacted = calls.load(Ordering::SeqCst);
    assert_eq!(contacted, 1);
    worker.publish_local();
    let ready = registry_owner_wait(&worker, "ready").await;
    assert!(ready["last_success"]["receipt"]["sync"].is_null());
    assert_eq!(ready["last_success"]["receipt"]["local"]["tables"], 1);
    assert_eq!(calls.load(Ordering::SeqCst), contacted);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    server.abort();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn registry_local_publication_database_without_source_deduplicates() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master_database as db, registry_service as service};
    let (_root, input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), source.clone());
    cfg.scope.environment = format!("local-publisher-{}", uuid::Uuid::new_v4().simple());
    let mut database = master_database_config();
    database.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: database.clone(),
    };
    cfg.owner.as_mut().unwrap().source = None;
    cfg.owner.as_mut().unwrap().staging_directory = Some(source.clone());
    let worker = cfg.prepare().unwrap().owner.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    let first = registry_owner_wait(&worker, "ready").await;
    assert_eq!(
        first["last_success"]["receipt"]["database"]["changed"],
        true
    );
    let (mut next, decoder, _) = master_fixture();
    next.version = "local-db-next".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    worker.publish_local();
    let ready = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let status = worker.status().await;
            if status["status"] == "ready" && status["last_success"] != first["last_success"] {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        ready["last_success"]["receipt"]["database"]["changed"],
        true
    );
    worker.publish_local();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if worker.status().await["last_success"]["receipt"]["database"]["changed"] == false {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    let reader = db::Reader::new(&database).unwrap();
    assert_eq!(
        reader
            .history(&cfg.scope, 20, None)
            .await
            .unwrap()
            .entries
            .len(),
        2
    );
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

/// Records accepted update hints; `fail` rejects deliveries without recording them.
fn registry_hint_recorder(
    fail: Arc<std::sync::atomic::AtomicBool>,
) -> (axum::Router, Arc<Mutex<Vec<String>>>) {
    let hints = Arc::new(Mutex::new(Vec::new()));
    let seen = hints.clone();
    let app = axum::Router::new().fallback(move |body: axum::body::Bytes| {
        let seen = seen.clone();
        let fail = fail.clone();
        async move {
            if fail.load(std::sync::atomic::Ordering::SeqCst) {
                return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down");
            }
            let hint: crate::master_sync::UpdateHint = serde_json::from_slice(&body).unwrap();
            seen.lock().unwrap().push(hint.content_sha256);
            (
                axum::http::StatusCode::ACCEPTED,
                "{\"status\":\"accepted\"}",
            )
        }
    });
    (app, hints)
}
fn try_served_hash(directory: &std::path::Path) -> Option<String> {
    let document = crate::master_registry::manifest(directory, None, registry_scope()).ok()?;
    let value: Value = serde_json::from_slice(&document.bytes).ok()?;
    value["content_sha256"].as_str().map(str::to_owned)
}
fn served_hash(directory: &std::path::Path) -> String {
    try_served_hash(directory).unwrap()
}
async fn wait_served_hash(directory: &std::path::Path, hash: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while try_served_hash(directory).as_deref() != Some(hash) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn registry_notifications_wake_real_consumer_after_local_publication() {
    use axum::body::Body;
    let (_root, input, source, _) = registry_fixture();
    // Bind first: the consumer pulls from the registry and the registry notifies it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let registry_origin = format!("http://{}", listener.local_addr().unwrap());
    let consumer_root = tempfile::tempdir().unwrap();
    let mut consumer_cfg = master_sync_config(registry_origin, consumer_root.path().join("master"));
    consumer_cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let consumer = GameClient::new(consumer_cfg.clone()).unwrap();
    let (consumer_origin, consumer_server) = peer_http_server(api::router(
        consumer.clone(),
        "consumer-read".into(),
        "consumer-admin".into(),
    ))
    .await;
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), source.clone());
    std::env::set_var(&cfg.token_env, "owner-read");
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(consumer_origin.clone()));
    let prepared = cfg.prepare().unwrap();
    let app = prepared.router.clone();
    let registry_server =
        tokio::spawn(async move { axum::serve(listener, prepared.router).await.unwrap() });
    let owner = prepared.owner.unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let syncer = crate::master_sync::Syncer::new(&consumer_cfg, consumer.clone()).unwrap();
    let tasks = [
        tokio::spawn(owner.clone().run(receiver.clone())),
        tokio::spawn(prepared.notifier.unwrap().run(receiver.clone())),
        tokio::spawn(syncer.run(receiver)),
    ];
    let status = |token: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::get("/internal/v1/master-data/notifications")
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let code = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            (code, bytes)
        }
    };
    let wait_for = move |hash: String| async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (_, bytes) = status("registry-admin").await;
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                if value["status"] == "ready" && value["content_sha256"] == hash.as_str() {
                    break value;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    };
    let first = wait_for(served_hash(&source)).await;
    assert_eq!(first["targets"][0]["name"], "consumer");
    wait_served_hash(
        consumer_cfg.master_directory.as_ref().unwrap(),
        first["content_sha256"].as_str().unwrap(),
    )
    .await;
    for token in ["owner-read", "consumer-admin", "wrong"] {
        assert_eq!(status(token).await.0, 401);
    }
    let text = String::from_utf8(status("registry-admin").await.1.to_vec()).unwrap();
    assert!(
        !text.contains("consumer-admin")
            && !text.contains(&consumer_origin)
            && !text.contains(&source.to_string_lossy().to_string())
    );
    // Neither the consumer's poll nor the notifier's retry interval can explain delivery.
    let (mut next, decoder, _) = master_fixture();
    next.version = "registry-notified".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    let published = app
        .clone()
        .oneshot(
            Request::post("/internal/v1/master-data/publish")
                .header("authorization", "Bearer registry-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(published.status(), 202);
    let hash = served_hash(&source);
    wait_for(hash.clone()).await;
    wait_served_hash(consumer_cfg.master_directory.as_ref().unwrap(), &hash).await;
    stop.send(true).unwrap();
    for task in tasks {
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
    let (_, bytes) = status("registry-admin").await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["status"],
        "stopped"
    );
    registry_server.abort();
    consumer_server.abort();
}

#[tokio::test]
async fn registry_notifications_retry_only_failed_targets_and_require_served_state() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_root, _input, source, _) = registry_fixture();
    let healthy = Arc::new(AtomicBool::new(false));
    let failing = Arc::new(AtomicBool::new(true));
    let (app, accepted) = registry_hint_recorder(healthy);
    let (healthy_origin, healthy_server) = peer_http_server(app).await;
    let (app, retried) = registry_hint_recorder(failing.clone());
    let (failing_origin, failing_server) = peer_http_server(app).await;
    let mut policy = notification_policy(healthy_origin);
    let mut second = notification_policy(failing_origin).targets.remove(0);
    second.name = "failing".into();
    policy.targets.push(second);
    // Without an owner the registry still announces externally written state.
    let mut cfg = standalone_registry_config(source.clone());
    cfg.notify = Some(policy);
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let mut notifier = cfg.prepare().unwrap().notifier.unwrap();
    assert_eq!(notifier.reconcile().await, Err("delivery_incomplete"));
    failing.store(false, Ordering::SeqCst);
    assert_eq!(notifier.reconcile().await, Ok(1));
    assert_eq!(notifier.reconcile().await, Ok(0));
    let hash = served_hash(&source);
    assert_eq!(*accepted.lock().unwrap(), vec![hash.clone()]);
    assert_eq!(*retried.lock().unwrap(), vec![hash]);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    // Missing served state is reported and transmits nothing.
    let empty = tempfile::tempdir().unwrap();
    let mut cfg = standalone_registry_config(empty.path().join("master"));
    // Never contacted: the notifier must stop before any delivery.
    cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let mut unavailable = cfg.prepare().unwrap().notifier.unwrap();
    assert_eq!(
        unavailable.reconcile().await,
        Err("served_state_unavailable")
    );
    assert_eq!(retried.lock().unwrap().len(), 1);
    healthy_server.abort();
    failing_server.abort();
}

#[tokio::test]
async fn registry_notification_shutdown_cancels_stalled_delivery() {
    let (_root, _input, source, _) = registry_fixture();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let app = axum::Router::new().fallback(move || {
        let signal = signal.clone();
        async move {
            signal.notify_one();
            std::future::pending::<&'static str>().await
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut policy = notification_policy(origin);
    policy.request_timeout_ms = 30_000;
    let mut cfg = standalone_registry_config(source.clone());
    cfg.notify = Some(policy);
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let notifier = cfg.prepare().unwrap().notifier.unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(notifier.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    server.abort();
}

#[test]
fn registry_notification_credentials_are_separate_and_policy_is_bounded() {
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("https://owner.example.invalid".into(), source);
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(
        "https://consumer.example.invalid".into(),
    ));
    assert!(cfg.prepare().unwrap().notifier.is_some());
    let target_env = cfg.notify.as_ref().unwrap().targets[0].token_env.clone();
    for reused in ["registry-read", "registry-admin"] {
        std::env::set_var(&target_env, reused);
        assert!(cfg.prepare().is_err(), "{reused} must be rejected");
    }
    let mut with_source = registry_owner_config(
        "https://owner.example.invalid".into(),
        std::path::PathBuf::from("unused"),
    );
    with_source.notify = cfg.notify.clone();
    std::env::set_var(&target_env, "owner-read");
    assert!(with_source.prepare().is_err());
    std::env::set_var(&target_env, "consumer-admin");
    for change in [
        |p: &mut crate::master_notify::Config| p.interval_seconds = 9,
        |p: &mut crate::master_notify::Config| p.request_timeout_ms = 30_001,
        |p: &mut crate::master_notify::Config| p.targets.clear(),
        |p: &mut crate::master_notify::Config| {
            p.targets[0].origin = "ftp://consumer.example.invalid".into()
        },
        |p: &mut crate::master_notify::Config| {
            let copy = p.targets[0].clone();
            p.targets.push(copy)
        },
    ] {
        let mut bad = cfg.clone();
        change(bad.notify.as_mut().unwrap());
        assert!(bad.prepare().is_err());
    }
    let parsed: Result<crate::registry_service::Config, _> = yaml_serde::from_str(
        "listen: 127.0.0.1:0\ntoken_env: X\nscope: {region: jp, environment: production, platform: android}\nbackend: {kind: files, directory: m}\nnotify: {targets: [], unknown: 1}\n",
    );
    assert!(parsed.is_err());
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn registry_notifications_never_announce_unpublished_database_content() {
    use std::sync::atomic::AtomicBool;
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::registry_service as service;
    use sqlx::Connection;
    let (_root, input, source, _) = registry_fixture();
    let mut upstream = standalone_registry_config(source.clone());
    upstream.scope.environment = format!("notify-{}", uuid::Uuid::new_v4().simple());
    let (origin, server) = peer_http_server(upstream.prepare().unwrap().router).await;
    let (app, hints) = registry_hint_recorder(Arc::new(AtomicBool::new(false)));
    let (consumer, consumer_server) = peer_http_server(app).await;
    let local = tempfile::tempdir().unwrap();
    let output = local.path().join("master");
    let mut cfg = registry_owner_config(origin, output.clone());
    cfg.scope = upstream.scope.clone();
    let mut database = master_database_config();
    database.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: database.clone(),
    };
    cfg.owner.as_mut().unwrap().staging_directory = Some(output.clone());
    cfg.notify = Some(notification_policy(consumer));
    let prepared = cfg.prepare().unwrap();
    let worker = prepared.owner.unwrap();
    let mut notifier = prepared.notifier.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    let first = registry_owner_wait(&worker, "ready").await;
    let old = first["last_success"]["receipt"]["database"]["content_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(notifier.reconcile().await, Ok(1));
    let mut conn = sqlx::PgConnection::connect_with(&database.options().unwrap())
        .await
        .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_notify_fixture_reject CHECK (name <> 'MasterFixture.json') NOT VALID").execute(&mut conn).await.unwrap();
    let (mut next, decoder, _) = master_fixture();
    next.version = format!("notify-next-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    worker.refresh();
    let failed = registry_owner_wait(&worker, "failed").await;
    assert_eq!(failed["error_code"], "database_publish_failed");
    let staged: Value = serde_json::from_slice(
        &crate::master_registry::manifest(&output, None, cfg.scope.clone())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let staged = staged["content_sha256"].as_str().unwrap().to_owned();
    assert_ne!(staged, old);
    // The staged snapshot is verified locally but not served, so it is not announced.
    assert_eq!(notifier.reconcile().await, Ok(0));
    assert_eq!(*hints.lock().unwrap(), vec![old.clone()]);
    sqlx::query(
        "ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_notify_fixture_reject",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    worker.refresh();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = worker.status().await;
            if status["status"] == "ready"
                && status["last_success"]["receipt"]["database"]["content_sha256"]
                    == staged.as_str()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(notifier.reconcile().await, Ok(1));
    assert_eq!(*hints.lock().unwrap(), vec![old, staged]);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    server.abort();
    consumer_server.abort();
}

/// Remove the leading `# ` from every commented block that starts with `header`.
/// Checked-in examples are CRLF on Windows checkouts; compare them with LF expectations.
fn lf(source: &str) -> String {
    source.replace("\r\n", "\n")
}
fn uncomment_block(source: &str, header: &str) -> String {
    uncomment_blocks(source, header, None)
}

/// Remove the leading `# ` from the commented block that starts with `header`: every such block,
/// or only the `occurrence`-th one (0-based) when an example documents alternatives.
fn uncomment_blocks(source: &str, header: &str, occurrence: Option<usize>) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    let mut seen = 0;
    for line in source.lines() {
        if line == format!("# {header}") {
            inside = occurrence.is_none_or(|n| n == seen);
            seen += 1;
        } else if inside && !line.starts_with("#   ") {
            inside = false;
        }
        out.push(if inside { &line[2..] } else { line });
    }
    out.join("\n")
}
#[test]
fn every_shipped_example_parses_including_documented_optional_blocks() {
    use crate::deployment::DeploymentConfig;
    let multi = &lf(include_str!("../sirius-multi-region-config.example.yaml"));
    assert!(matches!(
        DeploymentConfig::parse(multi).unwrap(),
        DeploymentConfig::Multi(_)
    ));
    let optional = uncomment_block(
        &uncomment_block(&uncomment_block(multi, "tls:"), "access_log:"),
        "http_compression:",
    );
    assert!(optional.contains("\ntls:\n") && optional.contains("\naccess_log:\n"));
    assert!(optional.contains("\nhttp_compression:\n"));
    let DeploymentConfig::Multi(parsed) = DeploymentConfig::parse(&optional).unwrap() else {
        panic!("multi-region example");
    };
    assert!(parsed.http_compression.unwrap().enabled);
    for (region, source) in [
        ("en", include_str!("../docs/examples/en.yaml")),
        ("hk", include_str!("../docs/examples/hk.yaml")),
        ("kr", include_str!("../docs/examples/kr.yaml")),
    ] {
        let source = &lf(source);
        match DeploymentConfig::parse(source).unwrap() {
            DeploymentConfig::Single(c) => {
                assert_eq!(c.region.name(), region);
                assert!(c.master_update.is_none() && c.cdn_credential_env.is_empty());
                assert!(c.resource_snapshot.is_none());
                assert!(!c.default_cdn_root.contains("example.invalid"));
            }
            DeploymentConfig::Multi(_) => panic!("{region} example must be single-region"),
        }
        // The documented optional Master blocks validate once uncommented.
        let uncommented = source
            .lines()
            .map(
                |line| match line.find("# \"").or_else(|| line.find("#   \"")) {
                    Some(at) if line[..at].trim().is_empty() => line.replacen("# ", "", 1),
                    _ => line.into(),
                },
            )
            .collect::<Vec<_>>()
            .join("\n");
        let repository = if region == "hk" {
            "HK"
        } else {
            &region.to_uppercase()
        };
        std::env::set_var(
            format!("SIRIUS_MASTER_GIT_{repository}_AUTHORIZATION"),
            format!("Authorization: Bearer git-{}", repository.to_lowercase()),
        );
        let DeploymentConfig::Single(c) = DeploymentConfig::parse(&uncommented).unwrap() else {
            panic!("{region} example must be single-region");
        };
        let update = c.master_update.as_ref().unwrap();
        assert_eq!(
            update.cdn_authorization,
            crate::config::CdnAuthorization::None
        );
        assert_eq!(
            c.resource_snapshot.as_ref().unwrap().cdn_authorization,
            crate::config::CdnAuthorization::None
        );
        assert_eq!(
            c.master_git.as_ref().unwrap().layout,
            crate::master_git::Layout::IndentedRoot
        );
        assert!(c.accounts[0].global_identity_file.is_some() && c.global_login.is_some());
    }
    // The identity template has the documented schema (placeholders only).
    let identity = crate::global_account::Identity::parse(include_bytes!(
        "../docs/examples/global-identity.example.json"
    ))
    .unwrap();
    assert!(identity.sdk.uid.starts_with("REPLACE_WITH_"));
    // Every commented optional block of the single-region example parses once uncommented, so
    // a misspelled documented key fails here (unknown fields are rejected). master_update and
    // master_sync are alternatives and are checked one at a time.
    let single = &lf(include_str!("../sirius-api-config.example.yaml"));
    for block in [
        "master_update:",
        "master_sync:",
        "master_retention:",
        "accounts:",
        "tls:",
        "access_log:",
        "http_compression:",
        "logging:",
        "asset_dispatch:",
        "node_routing:",
        "master_notify:",
        "master_git:",
        "master_database:",
        "client_auth:",
    ] {
        let uncommented = uncomment_block(single, block);
        assert!(uncommented.contains(&format!("\n{block}\n")), "{block}");
        yaml_serde::from_str::<Config>(&uncommented).unwrap();
    }
    // The nested commented signing block of master_git parses as well.
    let git = uncomment_block(single, "master_git:")
        .replace("\n    # signing:\n", "\n    signing:\n")
        .replace("\n    #   ", "\n      ");
    let git = yaml_serde::from_str::<Config>(&git)
        .unwrap()
        .master_git
        .unwrap();
    assert!(git.commit.signing.is_some() && git.remote.is_some());
    let registry = &lf(include_str!("../docs/examples/master-registry.yaml"));
    yaml_serde::from_str::<crate::registry_service::Config>(registry).unwrap();
    for block in ["tls:", "access_log:", "http_compression:"] {
        let uncommented = uncomment_block(registry, block);
        assert!(uncommented.contains(&format!("\n{block}\n")), "{block}");
        yaml_serde::from_str::<crate::registry_service::Config>(&uncommented).unwrap();
    }
    let notify = uncomment_block(registry, "notify:");
    assert!(notify.contains("\nnotify:\n"));
    let parsed: crate::registry_service::Config = yaml_serde::from_str(&notify).unwrap();
    assert_eq!(parsed.notify.unwrap().targets.len(), 1);
    // The two documented owner variants (synchronizing and local-only) parse one at a time.
    for (occurrence, synchronizing) in [(0, true), (1, false)] {
        let owner = uncomment_blocks(registry, "owner:", Some(occurrence));
        let parsed: crate::registry_service::Config = yaml_serde::from_str(&owner).unwrap();
        let owner = parsed.owner.unwrap();
        assert_eq!(owner.source.is_some(), synchronizing);
        assert_eq!(owner.local_interval_seconds.is_some(), !synchronizing);
        assert_eq!(owner.retention.is_some(), synchronizing);
    }
    // The documented PostgreSQL backend replaces the files backend.
    let files = "backend:\n  kind: files\n  directory: ./master\n";
    assert!(registry.contains(files));
    let postgres = uncomment_block(&registry.replace(files, ""), "backend:");
    let parsed: crate::registry_service::Config = yaml_serde::from_str(&postgres).unwrap();
    assert!(matches!(
        parsed.backend,
        crate::registry_service::Backend::Postgres { .. }
    ));
    let database = &lf(include_str!("../docs/examples/master-database.yaml"));
    yaml_serde::from_str::<crate::master_database::Import>(database).unwrap();
    let certificate = database.replace("  # root_certificate:", "  root_certificate:");
    assert_ne!(certificate, *database);
    let parsed: crate::master_database::Import = yaml_serde::from_str(&certificate).unwrap();
    assert!(parsed.database.root_certificate.is_some());
}

fn client_token(key: &[u8], header: Value, claims: Value) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let signed = format!(
        "{}.{}",
        b64.encode(serde_json::to_vec(&header).unwrap()),
        b64.encode(serde_json::to_vec(&claims).unwrap())
    );
    let signature = crate::client_auth::hmac_sha256(key, signed.as_bytes());
    format!("{signed}.{}", b64.encode(signature))
}
const CLIENT_KEY: &str = "client-signing-key-0123456789abcdef";
fn client_auth_config(port: u16) -> crate::client_auth::Config {
    let key = format!("SIRIUS_CLIENT_KEY_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&key, CLIENT_KEY);
    let password = format!("SIRIUS_CLIENT_DB_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(
        &password,
        std::env::var("SIRIUS_TEST_POSTGRES_PASSWORD").unwrap_or_else(|_| "unused-db-pass".into()),
    );
    crate::client_auth::Config {
        signing_key_env: key,
        cache_seconds: 60,
        cache_entries: 16,
        database: crate::client_auth::Database {
            host: "127.0.0.1".into(),
            port,
            database: "sirius_test".into(),
            username: "postgres".into(),
            password_env: password,
            root_certificate: None,
            plaintext_loopback: true,
            timeout_seconds: 2,
            max_connections: 2,
        },
    }
}

#[test]
fn client_token_hmac_matches_rfc4231_and_verification_is_strict() {
    use crate::client_auth::{hmac_sha256, verify};
    let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(
        hex(hmac_sha256(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hex(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        hex(hmac_sha256(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    let key = CLIENT_KEY.as_bytes();
    let hs256 = json!({"alg":"HS256","typ":"JWT"});
    let good = client_token(
        key,
        hs256.clone(),
        json!({"uid":"u1","credential":"c1","iat":1}),
    );
    let claims = verify(&good, key, 1000).unwrap();
    assert_eq!(
        (claims.uid.as_str(), claims.credential.as_str()),
        ("u1", "c1")
    );
    // Future expiry passes; past or current expiry fails (the original ignored `exp`).
    assert!(verify(
        &client_token(
            key,
            hs256.clone(),
            json!({"uid":"u","credential":"c","exp":1001})
        ),
        key,
        1000
    )
    .is_some());
    assert!(verify(
        &client_token(
            key,
            hs256.clone(),
            json!({"uid":"u","credential":"c","exp":1000})
        ),
        key,
        1000
    )
    .is_none());
    for (header, claims) in [
        (json!({"alg":"none"}), json!({"uid":"u","credential":"c"})),
        (json!({"alg":"HS512"}), json!({"uid":"u","credential":"c"})),
        (
            json!({"alg":"HS256","typ":"JWS"}),
            json!({"uid":"u","credential":"c"}),
        ),
        (hs256.clone(), json!({"uid":"","credential":"c"})),
        (hs256.clone(), json!({"uid":"u"})),
        (hs256.clone(), json!({"uid":"u","credential":7})),
    ] {
        assert!(verify(&client_token(key, header, claims), key, 1000).is_none());
    }
    assert!(verify(&good, b"another-key-another-key-another-key", 1000).is_none());
    let (head, rest) = good.split_once('.').unwrap();
    let (_, signature) = rest.split_once('.').unwrap();
    use base64::Engine;
    let forged = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(br#"{"uid":"admin","credential":"c1"}"#);
    assert!(verify(&format!("{head}.{forged}.{signature}"), key, 1000).is_none());
    assert!(verify(&format!("{good}.extra"), key, 1000).is_none());
    assert!(verify(&format!("{head}.{}", "a".repeat(9000)), key, 1000).is_none());
}

#[tokio::test]
async fn client_tokens_are_fail_closed_and_never_reach_internal_routes() {
    use axum::body::Body;
    let request = |path: &str, headers: &[(&str, &str)]| {
        let mut builder = Request::get(path);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).unwrap()
    };
    // A profile without client_auth rejects user tokens instead of ignoring them.
    let plain = api::router(
        GameClient::for_test(config()),
        "read".into(),
        "admin".into(),
    );
    let token = client_token(
        CLIENT_KEY.as_bytes(),
        json!({"alg":"HS256"}),
        json!({"uid":"u1","credential":"c1"}),
    );
    let status = |app: axum::Router, req: Request<Body>| async move {
        app.oneshot(req).await.unwrap().status()
    };
    assert_eq!(
        status(
            plain.clone(),
            request("/api/v1/regions", &[("x-sirius-token", &token)])
        )
        .await,
        401
    );
    assert_eq!(
        status(
            plain,
            request("/api/v1/regions", &[("authorization", "Bearer read")])
        )
        .await,
        200
    );
    // An unreachable user store: static bearer keeps working, bad tokens fail before any
    // database access, and a well-formed token yields 503 rather than open access.
    let mut cfg = config();
    cfg.client_auth = Some(client_auth_config(1));
    let client = GameClient::for_test(cfg);
    let app = api::router(client.clone(), "read".into(), "admin".into());
    assert_eq!(
        status(
            app.clone(),
            request("/api/v1/regions", &[("authorization", "Bearer read")])
        )
        .await,
        200
    );
    assert_eq!(
        status(app.clone(), request("/api/v1/regions", &[])).await,
        401
    );
    let start = std::time::Instant::now();
    assert_eq!(
        status(
            app.clone(),
            request("/api/v1/regions", &[("x-sirius-token", "a.b.c")])
        )
        .await,
        401
    );
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(
        status(
            app.clone(),
            request("/api/v1/regions", &[("x-sirius-token", &token)])
        )
        .await,
        503
    );
    assert_eq!(client.client_auth().unwrap().cached_entries(), 0);
    for headers in [
        vec![
            ("x-sirius-token", token.as_str()),
            ("authorization", "Bearer read"),
        ],
        vec![
            ("x-sirius-token", token.as_str()),
            ("x-sirius-token", token.as_str()),
        ],
    ] {
        assert_eq!(
            status(app.clone(), request("/api/v1/regions", &headers)).await,
            401
        );
    }
    assert_eq!(
        status(
            app,
            request("/internal/v1/protocol", &[("x-sirius-token", &token)])
        )
        .await,
        401
    );
}

#[test]
fn client_auth_secrets_are_bounded_and_independent() {
    let mut cfg = config();
    let auth = client_auth_config(5432);
    cfg.client_auth = Some(auth.clone());
    cfg.validate().unwrap();
    let mut shared = cfg.clone();
    shared.client_auth.as_mut().unwrap().signing_key_env = shared.api_token_env.clone();
    assert!(shared.validate().is_err());
    for change in [
        |a: &mut crate::client_auth::Config| a.cache_seconds = 3601,
        |a: &mut crate::client_auth::Config| a.cache_entries = 0,
        |a: &mut crate::client_auth::Config| a.database.timeout_seconds = 0,
        |a: &mut crate::client_auth::Config| a.database.max_connections = 65,
        |a: &mut crate::client_auth::Config| a.database.host = "db.example/x".into(),
        |a: &mut crate::client_auth::Config| a.signing_key_env = "BAD-NAME".into(),
    ] {
        let mut bad = auth.clone();
        change(&mut bad);
        assert!(bad.validate().is_err());
    }
    let region = crate::region::Region::Jp;
    crate::client_auth::Authenticator::new(&auth, region, &[]).unwrap();
    std::env::set_var(&auth.signing_key_env, "too-short");
    assert!(crate::client_auth::Authenticator::new(&auth, region, &[]).is_err());
    std::env::set_var(&auth.signing_key_env, CLIENT_KEY);
    assert!(crate::client_auth::Authenticator::new(&auth, region, &[CLIENT_KEY.into()]).is_err());
    let yaml = "signing_key_env: K\ndatabase: {host: 127.0.0.1, database: d, username: u, password_env: P}\nunknown: 1\n";
    assert!(yaml_serde::from_str::<crate::client_auth::Config>(yaml).is_err());
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn client_tokens_check_credentials_region_grants_and_cache_against_postgres() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use axum::body::Body;
    use sqlx::Connection;
    let port: u16 = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut database = master_database_config();
    database.port = port;
    let mut conn = sqlx::PgConnection::connect_with(&database.options().unwrap())
        .await
        .unwrap();
    for sql in [
        "DROP TABLE IF EXISTS sirius_api_user_regions",
        "DROP TABLE IF EXISTS sirius_api_users",
        "CREATE TABLE sirius_api_users (id TEXT PRIMARY KEY, credential TEXT NOT NULL, remark TEXT NOT NULL DEFAULT '')",
        "CREATE TABLE sirius_api_user_regions (user_id TEXT NOT NULL REFERENCES sirius_api_users(id) ON DELETE CASCADE, region TEXT NOT NULL, PRIMARY KEY (user_id, region))",
        "INSERT INTO sirius_api_users (id, credential) VALUES ('granted', 'secret-a'), ('elsewhere', 'secret-b')",
        "INSERT INTO sirius_api_user_regions VALUES ('granted', 'jp'), ('elsewhere', 'hk')",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
    let token = |uid: &str, credential: &str| {
        client_token(
            CLIENT_KEY.as_bytes(),
            json!({"alg":"HS256","typ":"JWT"}),
            json!({"uid":uid,"credential":credential}),
        )
    };
    let build = |cache_seconds: u64| {
        let mut cfg = config();
        let mut auth = client_auth_config(port);
        auth.cache_seconds = cache_seconds;
        cfg.client_auth = Some(auth);
        let client = GameClient::for_test(cfg);
        (
            client.clone(),
            api::router(client, "read".into(), "admin".into()),
        )
    };
    let status = |app: axum::Router, token: String| async move {
        app.oneshot(
            Request::get("/api/v1/regions")
                .header("x-sirius-token", token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
    };
    let (client, app) = build(60);
    assert_eq!(status(app.clone(), token("granted", "secret-a")).await, 200);
    assert_eq!(status(app.clone(), token("granted", "secret-x")).await, 401);
    assert_eq!(status(app.clone(), token("missing", "secret-a")).await, 401);
    assert_eq!(
        status(app.clone(), token("elsewhere", "secret-b")).await,
        403
    );
    assert_eq!(client.client_auth().unwrap().cached_entries(), 1);
    // Revocation takes effect after the cache lifetime; with caching disabled, immediately.
    sqlx::query("DELETE FROM sirius_api_user_regions WHERE user_id = 'granted'")
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(status(app, token("granted", "secret-a")).await, 200);
    let (_, uncached) = build(0);
    assert_eq!(status(uncached, token("granted", "secret-a")).await, 403);
    for sql in [
        "DROP TABLE sirius_api_user_regions",
        "DROP TABLE sirius_api_users",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
}

/// Remove insignificant whitespace (outside strings) without interpreting any token.
fn strip_json_whitespace(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut in_string, mut escaped) = (false, false);
    for &b in input {
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if !matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            in_string = b == b'"';
            out.push(b);
        }
    }
    out
}

fn assert_reindent_preserves_tokens(input: &[u8]) -> Vec<u8> {
    let output = crate::master_git::reindent(input).unwrap();
    assert_eq!(strip_json_whitespace(&output), strip_json_whitespace(input));
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        serde_json::from_slice::<Value>(input).unwrap()
    );
    assert!(output.ends_with(b"\n") && !output.ends_with(b"\n\n"));
    // Idempotent: formatting the formatted document changes nothing.
    assert_eq!(crate::master_git::reindent(&output).unwrap(), output);
    output
}

const INDENT_FIXTURE: &str = concat!(
    "{\"b\":1,\"a\":[1.0,1e3,-0,1E+3,0.5e-7,-12.50],\"a\":\"dup\",",
    "\"s\":\"q\\\"uote\\nline\\u00e9\\ud83d\\ude00\\\\\",\"e\":{},\"f\":[ ],",
    "\"n\":{\"x\":[[],[{}],[1,[2,[3]]]],\"y\":null,\"z\":true},",
    "\"u\":\"日本\", \"p\":\" a, b: {c} [d] \\t\" ,\r\n \"w\": { \"k\" : false }}"
);
const INDENT_EXPECTED: &str = r#"{
  "b": 1,
  "a": [
    1.0,
    1e3,
    -0,
    1E+3,
    0.5e-7,
    -12.50
  ],
  "a": "dup",
  "s": "q\"uote\nline\u00e9\ud83d\ude00\\",
  "e": {},
  "f": [],
  "n": {
    "x": [
      [],
      [
        {}
      ],
      [
        1,
        [
          2,
          [
            3
          ]
        ]
      ]
    ],
    "y": null,
    "z": true
  },
  "u": "日本",
  "p": " a, b: {c} [d] \t",
  "w": {
    "k": false
  }
}
"#;

#[test]
fn master_git_reindent_changes_whitespace_only_with_exact_bytes() {
    use crate::master_git::reindent;
    let output = assert_reindent_preserves_tokens(INDENT_FIXTURE.as_bytes());
    assert_eq!(std::str::from_utf8(&output).unwrap(), INDENT_EXPECTED);
    for (input, expected) in [
        ("[]", "[]\n"),
        (" { } ", "{}\n"),
        ("[\n]", "[]\n"),
        ("-0", "-0\n"),
        ("\"\\u0000\\/\"", "\"\\u0000\\/\"\n"),
        ("[{\"a\":[]}]", "[\n  {\n    \"a\": []\n  }\n]\n"),
        (
            "{\"\\\"k\\\\\":{\"\":1}}",
            "{\n  \"\\\"k\\\\\": {\n    \"\": 1\n  }\n}\n",
        ),
    ] {
        assert_eq!(
            std::str::from_utf8(&assert_reindent_preserves_tokens(input.as_bytes())).unwrap(),
            expected
        );
    }
    for invalid in ["", "   ", "[", "]", "{\"a\":[1}", "\"open"] {
        assert!(reindent(invalid.as_bytes()).is_none(), "{invalid:?}");
    }
    assert_eq!(
        crate::master_git::version_document("1.2.3/0123456789abcdef0123456789abcdef", "a.1_b-2"),
        b"{\n  \"dataVersion\": \"1.2.3/0123456789abcdef0123456789abcdef\",\n  \"assetVersion\": \"a.1_b-2\"\n}\n"
    );
}

#[test]
fn master_git_reindent_property_preserves_every_token_of_generated_documents() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound
        }
    }
    fn space(rng: &mut Rng, out: &mut String) {
        for _ in 0..rng.next(3) {
            out.push([' ', '\t', '\n', '\r'][rng.next(4) as usize]);
        }
    }
    fn string(rng: &mut Rng, out: &mut String) {
        const PARTS: [&str; 12] = [
            "a",
            "Z",
            "\\\"",
            "\\\\",
            "\\n",
            "\\u00e9",
            "\\ud83d\\ude00",
            " ",
            "{",
            "]",
            ",:",
            "日",
        ];
        out.push('"');
        for _ in 0..rng.next(5) {
            out.push_str(PARTS[rng.next(PARTS.len() as u64) as usize]);
        }
        out.push('"');
    }
    fn value(rng: &mut Rng, depth: u32, out: &mut String) {
        const SCALARS: [&str; 12] = [
            "0",
            "-0",
            "1.0",
            "1e3",
            "1E+3",
            "-2.50e-7",
            "123456789012345678901234567890",
            "true",
            "false",
            "null",
            "0.1",
            "-1",
        ];
        match if depth > 4 {
            2 + rng.next(2)
        } else {
            rng.next(4)
        } {
            0 => {
                out.push('{');
                let keys = rng.next(4);
                space(rng, out);
                for i in 0..keys {
                    if i > 0 {
                        out.push(',');
                        space(rng, out);
                    }
                    if rng.next(3) == 0 {
                        out.push_str("\"dup\"");
                    } else {
                        string(rng, out);
                    }
                    space(rng, out);
                    out.push(':');
                    space(rng, out);
                    value(rng, depth + 1, out);
                    space(rng, out);
                }
                out.push('}');
            }
            1 => {
                out.push('[');
                space(rng, out);
                for i in 0..rng.next(4) {
                    if i > 0 {
                        out.push(',');
                        space(rng, out);
                    }
                    value(rng, depth + 1, out);
                    space(rng, out);
                }
                out.push(']');
            }
            2 => string(rng, out),
            _ => out.push_str(SCALARS[rng.next(SCALARS.len() as u64) as usize]),
        }
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..2000 {
        let mut document = String::new();
        space(&mut rng, &mut document);
        value(&mut rng, 0, &mut document);
        space(&mut rng, &mut document);
        assert_reindent_preserves_tokens(document.as_bytes());
        // For canonical serde_json output the result is exactly serde_json's pretty format.
        let canonical: Value = serde_json::from_str(&document).unwrap();
        let pretty = [
            serde_json::to_vec_pretty(&canonical).unwrap(),
            b"\n".to_vec(),
        ]
        .concat();
        assert_eq!(
            crate::master_git::reindent(&serde_json::to_vec(&canonical).unwrap()).unwrap(),
            pretty
        );
    }
}

/// Install a verified snapshot from plaintext tables (the owner/consumer install path).
fn install_plain_master(
    output: &std::path::Path,
    version: &str,
    resource_version: Option<&str>,
    tables: &[(&str, &[u8])],
) -> crate::master::ImportReceipt {
    use crate::master_registry as registry;
    let mut tables = tables.to_vec();
    tables.sort_by_key(|(name, _)| *name);
    let source = crate::master::Manifest {
        version: version.into(),
        release_version: None,
        files: tables
            .iter()
            .map(|(name, _)| crate::master::Entry {
                name: format!("{name}.bin"),
                hash: registry::digest(name.as_bytes()),
                size: 96,
            })
            .collect(),
    };
    let files: Vec<_> = tables
        .iter()
        .map(|(name, bytes)| registry::file(format!("{name}.json"), bytes))
        .collect();
    let inventory = registry::Inventory {
        schema_version: 1,
        version: version.into(),
        files: files.clone(),
    };
    let manifest = registry::PublishedManifest {
        schema_version: 1,
        scope: registry_scope(),
        snapshot: "master-owner".into(),
        version: version.into(),
        resource_version: resource_version.map(Into::into),
        content_sha256: registry::content_hash(&registry_scope(), &source, &inventory).unwrap(),
        files,
        source_manifest: source,
    };
    std::fs::create_dir_all(output).unwrap();
    let _writer = crate::master::WriterLock::acquire(output).unwrap();
    let staging = tempfile::Builder::new()
        .prefix(".master-sync-")
        .tempdir_in(output)
        .unwrap();
    for (name, bytes) in &tables {
        std::fs::write(staging.path().join(format!("{name}.json")), bytes).unwrap();
    }
    crate::master::prepare_registry(staging, &manifest)
        .unwrap()
        .publish(output)
        .unwrap()
}

fn git_output(repository: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(repository)
        .args(args)
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap())
}
/// The raw message of `commit` (after its headers) and its parsed content trailer values.
fn master_git_message(repository: &std::path::Path, commit: &str) -> (String, String) {
    let raw = git_output(repository, &["cat-file", "commit", commit]).unwrap();
    let message = raw.split_once("\n\n").unwrap().1.to_owned();
    let trailer = git_output(
        repository,
        &[
            "log",
            "-1",
            "--format=%(trailers:key=Sirius-Content-SHA256,valueonly)",
            commit,
        ],
    )
    .unwrap();
    (message, trailer.trim().to_owned())
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_indented_root_publishes_only_tables_and_version_on_configured_branch() {
    use crate::{master_git, master_registry as registry};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let repository = state.join("repository.git");
    let options = master_git::Options {
        layout: master_git::Layout::IndentedRoot,
        branch: "main".into(),
        ..Default::default()
    };
    let policy = master_git::CommitPolicy::default();
    let commit = |options: master_git::Options| {
        let (source, state, policy) = (source.clone(), state.clone(), policy.clone());
        async move {
            master_git::commit_with_options(&source, &state, registry_scope(), &policy, &options)
                .await
        }
    };
    let git = |args: &[&str]| git_output(&repository, args).unwrap();
    let alpha = INDENT_FIXTURE.as_bytes();
    let beta: &[u8] = b"[{\"id\":1,\"v\":1.0}]";
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-1"),
        &[("MasterAlpha", alpha), ("MasterBeta", beta)],
    );
    let first = commit(options.clone()).await.unwrap();
    assert!(first.changed);
    assert_eq!(git(&["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
    assert!(git_output(
        &repository,
        &["rev-parse", "--verify", "refs/heads/master-data"]
    )
    .is_none());
    assert_eq!(git(&["rev-parse", "refs/heads/main"]).trim(), first.commit);
    assert_eq!(
        git(&[
            "ls-tree",
            "-r",
            "--format=%(objectmode) %(objecttype) %(path)",
            "main"
        ]),
        "100644 blob MasterAlpha.json\n100644 blob MasterBeta.json\n100644 blob version.json\n"
    );
    assert_eq!(git(&["show", "main:MasterAlpha.json"]), INDENT_EXPECTED);
    assert_eq!(
        git(&["show", "main:MasterBeta.json"]),
        "[\n  {\n    \"id\": 1,\n    \"v\": 1.0\n  }\n]\n"
    );
    assert_eq!(
        git(&["show", "main:version.json"]),
        "{\n  \"dataVersion\": \"1.0.0\",\n  \"assetVersion\": \"asset-1\"\n}\n"
    );
    assert_eq!(
        git(&["log", "-1", "--format=%s", "main"]).trim(),
        "Sirius Master jp 1.0.0"
    );
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&source, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(first.content_sha256, manifest.content_sha256);
    assert_eq!(
        master_git_message(&repository, &first.commit),
        (
            format!(
                "Sirius Master jp 1.0.0\n\nSirius-Content-SHA256: {}\n",
                first.content_sha256
            ),
            first.content_sha256.clone()
        )
    );
    // Repeated publication and an identical reinstall (new snapshot UUID) reuse the commit.
    assert!(!commit(options.clone()).await.unwrap().changed);
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-1"),
        &[("MasterAlpha", alpha), ("MasterBeta", beta)],
    );
    let repeated = commit(options.clone()).await.unwrap();
    assert!(!repeated.changed);
    assert_eq!(repeated.commit, first.commit);
    // Only the asset version changed: version.json differs, so a new commit carries the same
    // content identity as its predecessor. The trailer is not a one-to-one link.
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-2"),
        &[("MasterAlpha", alpha), ("MasterBeta", beta)],
    );
    let asset_only = commit(options.clone()).await.unwrap();
    assert!(asset_only.changed);
    assert_eq!(asset_only.content_sha256, first.content_sha256);
    assert_eq!(git(&["rev-parse", "main^"]).trim(), first.commit);
    assert_eq!(
        master_git_message(&repository, &asset_only.commit),
        master_git_message(&repository, &first.commit)
    );
    assert_eq!(
        git(&["log", "-1", "--format=%s", "main"]).trim(),
        "Sirius Master jp 1.0.0"
    );
    // A table removed upstream disappears from the tree; history is linear.
    install_plain_master(&source, "1.0.1", Some("asset-2"), &[("MasterAlpha", alpha)]);
    let next = commit(options.clone()).await.unwrap();
    assert!(next.changed);
    assert_ne!(next.content_sha256, first.content_sha256);
    assert_eq!(git(&["rev-parse", "main^"]).trim(), asset_only.commit);
    assert_eq!(
        master_git_message(&repository, &next.commit),
        (
            format!(
                "Sirius Master jp 1.0.1\n\nSirius-Content-SHA256: {}\n",
                next.content_sha256
            ),
            next.content_sha256.clone()
        )
    );
    assert_eq!(
        git(&["ls-tree", "--name-only", "main"]),
        "MasterAlpha.json\nversion.json\n"
    );
    assert_eq!(
        git(&["show", "main:version.json"]),
        "{\n  \"dataVersion\": \"1.0.1\",\n  \"assetVersion\": \"asset-2\"\n}\n"
    );
    // The native layout keeps its 1.2.0 tree: provenance never enters sirius-publication.json.
    let native = commit(master_git::Options::default()).await.unwrap();
    assert!(native.changed);
    assert_eq!(
        git(&["ls-tree", "--name-only", "refs/heads/master-data"]),
        "MasterAlpha.json\nsirius-publication.json\n"
    );
    assert_eq!(
        git(&["show", "refs/heads/master-data:MasterAlpha.json"]),
        INDENT_FIXTURE
    );
    let metadata: Value = serde_json::from_str(&git(&[
        "show",
        "refs/heads/master-data:sirius-publication.json",
    ]))
    .unwrap();
    assert!(metadata.get("resource_version").is_none() && metadata.get("snapshot").is_none());
    assert_eq!(git(&["rev-parse", "main"]).trim(), next.commit);
    // Identical tables without recorded provenance: the native tree is unchanged, while the
    // indented publication fails before touching any ref.
    install_plain_master(&source, "1.0.1", None, &[("MasterAlpha", alpha)]);
    let native_again = commit(master_git::Options::default()).await.unwrap();
    assert!(!native_again.changed);
    assert_eq!(native_again.commit, native.commit);
    assert!(matches!(
        commit(options.clone()).await,
        Err(master_git::Error::AssetVersion)
    ));
    assert_eq!(git(&["rev-parse", "main"]).trim(), next.commit);
    assert_eq!(
        git(&["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main\nrefs/heads/master-data\n"
    );
    for branch in [
        "", "HEAD", "-x", ".x", "a..b", "a/", "/a", "a//b", "x.lock", "a b", "a~1", "é",
    ] {
        let invalid = master_git::Options {
            layout: master_git::Layout::IndentedRoot,
            branch: branch.into(),
            ..Default::default()
        };
        assert!(
            matches!(commit(invalid).await, Err(master_git::Error::LayoutConfig)),
            "{branch:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_indented_root_pushes_configured_branch_to_remote() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let remote_path = root.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&remote_path)
        .status()
        .unwrap()
        .success());
    let remote = master_git::Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(&remote_path)
            .unwrap()
            .to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    };
    let options = master_git::Options {
        layout: master_git::Layout::IndentedRoot,
        branch: "release/main".into(),
        ..Default::default()
    };
    install_plain_master(
        &source,
        "2.0.0",
        Some("r9"),
        &[("MasterOnly", b"{\"a\":{}}")],
    );
    let policy = master_git::CommitPolicy::default();
    let publish = || {
        master_git::publish_with_options(
            &source,
            &state,
            registry_scope(),
            &remote,
            &policy,
            &options,
        )
    };
    let receipt = publish().await.unwrap();
    assert!(receipt.changed && receipt.remote_verified);
    assert_eq!(
        git_output(
            &remote_path,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        )
        .unwrap(),
        format!("refs/heads/release/main {}\n", receipt.commit)
    );
    assert_eq!(
        git_output(&remote_path, &["show", "release/main:MasterOnly.json"]).unwrap(),
        "{\n  \"a\": {}\n}\n"
    );
    // The pushed commit keeps its trailer.
    assert_eq!(
        master_git_message(&remote_path, &receipt.commit),
        (
            format!(
                "Sirius Master jp 2.0.0\n\nSirius-Content-SHA256: {}\n",
                receipt.content_sha256
            ),
            receipt.content_sha256.clone()
        )
    );
    let again = publish().await.unwrap();
    assert!(!again.changed && again.remote_verified);
    assert_eq!(again.commit, receipt.commit);
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_trailer_is_not_added_to_reused_pre_1_3_commits() {
    use crate::master_git;
    let (root, _, source, _) = registry_fixture();
    let state = root.path().join("git-state");
    let repository = state.join("repository.git");
    let first = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(first.changed);
    // A 1.2.x publication of the same tree: subject only, no trailer.
    let subject = git_output(&repository, &["log", "-1", "--format=%s", &first.commit]).unwrap();
    let legacy = adopt_fixture_commit(
        &repository,
        "master-data",
        &adopt_tree_entries(&repository, &first.commit),
        None,
        subject.trim(),
    );
    assert_ne!(legacy, first.commit);
    assert_eq!(
        master_git_message(&repository, &legacy),
        (format!("{}\n", subject.trim()), String::new())
    );
    let reused = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(!reused.changed);
    assert_eq!(reused.commit, legacy);
    assert_eq!(reused.content_sha256, first.content_sha256);
    assert_eq!(
        git_output(&repository, &["rev-parse", "refs/heads/master-data"])
            .unwrap()
            .trim(),
        legacy
    );
    assert_eq!(
        git_output(&repository, &["rev-list", "--count", "master-data"])
            .unwrap()
            .trim(),
        "1"
    );
    assert_eq!(master_git_message(&repository, &legacy).1, "");
}

/// A local bare repository reached over `file://`, for offline remote Git tests.
#[cfg(unix)]
fn adopt_remote(path: &std::path::Path) -> crate::master_git::Remote {
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(path)
        .status()
        .unwrap()
        .success());
    crate::master_git::Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(path).unwrap().to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    }
}
#[cfg(unix)]
fn adopt_git(repository: &std::path::Path, args: &[&str], input: &[u8]) -> String {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(repository)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@localhost",
        ])
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
/// Commit `entries` (`mode type oid\tname` lines) on `parent` and point `branch` at it.
#[cfg(unix)]
fn adopt_fixture_commit(
    repository: &std::path::Path,
    branch: &str,
    entries: &[String],
    parent: Option<&str>,
    message: &str,
) -> String {
    let tree = adopt_git(repository, &["mktree"], entries.join("\n").as_bytes());
    let mut args = vec!["commit-tree", &tree, "-m", message];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let commit = adopt_git(repository, &args, b"");
    adopt_git(
        repository,
        &["update-ref", &format!("refs/heads/{branch}"), &commit],
        b"",
    );
    commit
}
#[cfg(unix)]
fn adopt_tree_entries(repository: &std::path::Path, commit: &str) -> Vec<String> {
    adopt_git(repository, &["ls-tree", commit], b"")
        .lines()
        .map(str::to_owned)
        .collect()
}
#[cfg(unix)]
fn adopt_blob(repository: &std::path::Path, bytes: &[u8]) -> String {
    adopt_git(repository, &["hash-object", "-w", "--stdin"], bytes)
}
#[cfg(unix)]
fn adopt_local_ref(state: &std::path::Path, branch: &str) -> Option<String> {
    git_output(
        &state.join("repository.git"),
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .map(|s| s.trim().to_owned())
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_recovers_lost_state() {
    use crate::{master_git, master_registry as registry};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let published = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(published.changed && published.remote_verified);
    std::fs::remove_dir_all(&state).unwrap();
    // A fresh store never overwrites the remote branch...
    assert!(matches!(
        master_git::publish(&source, &state, registry_scope(), &remote).await,
        Err(master_git::Error::RemoteChanged)
    ));
    assert_eq!(adopt_local_ref(&state, "master-data"), None);
    // ...until the operator adopts it; adoption itself never touches the remote.
    let adoption = master_git::adopt(&state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(adoption.adopted);
    assert_eq!(adoption.previous, None);
    assert_eq!(adoption.commit, published.commit);
    assert_eq!(
        adoption.publication.as_deref(),
        Some(published.commit.as_str())
    );
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&source, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(adoption.version.as_deref(), Some(manifest.version.as_str()));
    assert_eq!(
        adopt_local_ref(&state, "master-data").as_deref(),
        Some(published.commit.as_str())
    );
    assert_eq!(
        git_output(&remote_path, &["rev-parse", "refs/heads/master-data"])
            .unwrap()
            .trim(),
        published.commit
    );
    let json = serde_json::to_value(&adoption).unwrap();
    assert_eq!(
        json.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["adopted", "commit", "previous", "publication", "version"]
    );
    let after = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!after.changed && after.remote_verified);
    assert_eq!(after.commit, published.commit);
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_fast_forwards_over_manual_readme_commit() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let first = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    let mut entries = adopt_tree_entries(&remote_path, &first.commit);
    entries.push(format!(
        "100644 blob {}\tREADME.md",
        adopt_blob(&remote_path, b"# Master data\n")
    ));
    let readme = adopt_fixture_commit(
        &remote_path,
        "master-data",
        &entries,
        Some(&first.commit),
        "Add README",
    );
    assert!(matches!(
        master_git::publish(&source, &state, registry_scope(), &remote).await,
        Err(master_git::Error::RemoteChanged)
    ));
    let adoption = master_git::adopt(&state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(adoption.adopted);
    assert_eq!(adoption.previous.as_deref(), Some(first.commit.as_str()));
    assert_eq!(adoption.commit, readme);
    assert_eq!(adoption.publication.as_deref(), Some(first.commit.as_str()));
    assert_eq!(adoption.version.as_deref(), Some("1.0.0"));
    install_plain_master(&source, "1.0.1", None, &[("MasterAlpha", b"[2]")]);
    let next = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(next.changed && next.remote_verified);
    let git = |args: &[&str]| git_output(&remote_path, args).unwrap();
    assert_eq!(
        git(&["rev-parse", &format!("{}^", next.commit)]).trim(),
        readme
    );
    // Manually added files leave the published tree; history keeps them.
    assert_eq!(
        git(&["ls-tree", "--name-only", "master-data"]),
        "MasterAlpha.json\nsirius-publication.json\n"
    );
    assert_eq!(
        git(&["log", "-1", "--format=%s", "master-data"]).trim(),
        "Sirius Master jp 1.0.1"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_refuses_divergence() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let x = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap()
        .commit;
    install_plain_master(&source, "1.0.1", None, &[("MasterAlpha", b"[2]")]);
    let y = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap()
        .commit;
    let entries = adopt_tree_entries(&remote_path, &x);
    let z = adopt_fixture_commit(&remote_path, "master-data", &entries, Some(&x), "manual");
    assert!(matches!(
        master_git::adopt(&state, registry_scope(), &remote).await,
        Err(master_git::Error::RemoteChanged)
    ));
    assert_eq!(adopt_local_ref(&state, "master-data"), Some(y));
    assert_eq!(
        git_output(&remote_path, &["rev-parse", "refs/heads/master-data"])
            .unwrap()
            .trim(),
        z
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_refuses_unrecognized_history() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    let not_adoptable = |state: std::path::PathBuf| {
        let remote = remote.clone();
        async move {
            let result = master_git::adopt(&state, registry_scope(), &remote).await;
            assert!(
                matches!(result, Err(master_git::Error::NotAdoptable)),
                "{:?}",
                result.map(|a| a.commit)
            );
            assert_eq!(adopt_local_ref(&state, "master-data"), None);
        }
    };
    // (a) A README-only repository has no Sirius publication.
    let readme = format!(
        "100644 blob {}\tREADME.md",
        adopt_blob(&remote_path, b"# Master data\n")
    );
    adopt_fixture_commit(
        &remote_path,
        "master-data",
        std::slice::from_ref(&readme),
        None,
        "Initial commit",
    );
    not_adoptable(root.path().join("a")).await;
    // (b) Only 64 first-parent commits are inspected.
    adopt_git(
        &remote_path,
        &["update-ref", "-d", "refs/heads/master-data"],
        b"",
    );
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let x = master_git::publish(
        &source,
        &root.path().join("owner"),
        registry_scope(),
        &remote,
    )
    .await
    .unwrap()
    .commit;
    let entries = adopt_tree_entries(&remote_path, &x);
    let mut manual = vec![x.clone()];
    for index in 0..64 {
        let parent = manual.last().unwrap().clone();
        manual.push(adopt_fixture_commit(
            &remote_path,
            "master-data",
            &entries,
            Some(&parent),
            &format!("manual {index}"),
        ));
    }
    not_adoptable(root.path().join("b")).await;
    adopt_git(
        &remote_path,
        &["update-ref", "refs/heads/master-data", &manual[63]],
        b"",
    );
    let deep = master_git::adopt(&root.path().join("b"), registry_scope(), &remote)
        .await
        .unwrap();
    assert!(deep.adopted);
    assert_eq!(deep.publication.as_deref(), Some(x.as_str()));
    // (c) A Sirius subject over a tree that is not exactly a publication decides the
    // walk: the valid publication beneath it is never consulted.
    let table = entries
        .iter()
        .find(|e| e.ends_with("\tMasterAlpha.json"))
        .unwrap()
        .clone();
    let metadata = entries
        .iter()
        .find(|e| e.ends_with("\tsirius-publication.json"))
        .unwrap()
        .clone();
    let subtree = adopt_git(&remote_path, &["mktree"], table.as_bytes());
    let blob = adopt_blob(&remote_path, b"[]");
    let forged: [Vec<String>; 6] = [
        vec![
            table.clone(),
            metadata.clone(),
            format!("040000 tree {subtree}\tnested.json"),
        ],
        vec![table.replace("100644", "100755"), metadata.clone()],
        vec![table.clone()],
        vec![
            table.clone(),
            metadata.clone(),
            format!("100644 blob {blob}\tMasterExtra.json"),
        ],
        vec![metadata.clone()],
        vec![
            table.clone(),
            metadata.clone(),
            format!("100644 blob {blob}\tversion.json"),
        ],
    ];
    for (index, entries) in forged.iter().enumerate() {
        adopt_fixture_commit(
            &remote_path,
            "master-data",
            entries,
            Some(&x),
            "Sirius Master jp 1.0.0",
        );
        not_adoptable(root.path().join(format!("c{index}"))).await;
    }
    // Subject version and region must match the recorded publication.
    for subject in [
        "Sirius Master jp 1.0.1",
        "Sirius Master jp ../x",
        "Sirius Master jp",
        "Sirius Master en 1.0.0",
    ] {
        adopt_fixture_commit(&remote_path, "master-data", &entries, Some(&x), subject);
        not_adoptable(root.path().join("subject")).await;
    }
    // The same tree with a correct subject is a recognizable publication.
    let copy = adopt_fixture_commit(
        &remote_path,
        "master-data",
        &entries,
        Some(&x),
        "Sirius Master jp 1.0.0",
    );
    let adoption = master_git::adopt(&root.path().join("subject"), registry_scope(), &remote)
        .await
        .unwrap();
    assert_eq!(adoption.publication.as_deref(), Some(copy.as_str()));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_checks_region_scope_and_layout() {
    use crate::{master_git, region::Region};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let native_path = root.path().join("native.git");
    let native = adopt_remote(&native_path);
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-1"),
        &[("MasterAlpha", b"[1]")],
    );
    master_git::publish(
        &source,
        &root.path().join("owner"),
        registry_scope(),
        &native,
    )
    .await
    .unwrap();
    let indented = master_git::Options {
        layout: master_git::Layout::IndentedRoot,
        branch: "main".into(),
        ..Default::default()
    };
    let native_on_indented_branch = master_git::Options {
        layout: master_git::Layout::IndentedRoot,
        branch: master_git::DEFAULT_BRANCH.into(),
        ..Default::default()
    };
    let mut en = registry_scope();
    en.region = Region::En;
    let mut review = registry_scope();
    review.environment = "review".into();
    let mut android = registry_scope();
    android.platform = crate::region::Platform::Android;
    for (index, (scope, options)) in [
        (en.clone(), master_git::Options::default()),
        (review.clone(), master_git::Options::default()),
        (android, master_git::Options::default()),
        (registry_scope(), native_on_indented_branch),
    ]
    .into_iter()
    .enumerate()
    {
        let state = root.path().join(format!("native-{index}"));
        assert!(matches!(
            master_git::adopt_with_options(&state, scope, &native, &options).await,
            Err(master_git::Error::NotAdoptable)
        ));
        assert_eq!(adopt_local_ref(&state, &options.branch), None);
    }
    let indented_path = root.path().join("indented.git");
    let indented_remote = adopt_remote(&indented_path);
    let policy = master_git::CommitPolicy::default();
    let published = master_git::publish_with_options(
        &source,
        &root.path().join("indented-owner"),
        registry_scope(),
        &indented_remote,
        &policy,
        &indented,
    )
    .await
    .unwrap();
    let native_main = master_git::Options {
        layout: master_git::Layout::Native,
        branch: "main".into(),
        ..Default::default()
    };
    assert!(matches!(
        master_git::adopt_with_options(
            &root.path().join("indented-native"),
            registry_scope(),
            &indented_remote,
            &native_main,
        )
        .await,
        Err(master_git::Error::NotAdoptable)
    ));
    assert!(matches!(
        master_git::adopt_with_options(
            &root.path().join("indented-en"),
            en,
            &indented_remote,
            &indented,
        )
        .await,
        Err(master_git::Error::NotAdoptable)
    ));
    let state = root.path().join("indented");
    let adoption =
        master_git::adopt_with_options(&state, registry_scope(), &indented_remote, &indented)
            .await
            .unwrap();
    assert!(adoption.adopted);
    assert_eq!(adoption.commit, published.commit);
    assert_eq!(adoption.version.as_deref(), Some("1.0.0"));
    let after = master_git::publish_with_options(
        &source,
        &state,
        registry_scope(),
        &indented_remote,
        &policy,
        &indented,
    )
    .await
    .unwrap();
    assert!(!after.changed && after.remote_verified);
    assert_eq!(after.commit, published.commit);
    // version.json must be exactly the published document, not merely equivalent JSON.
    let entries: Vec<String> = adopt_tree_entries(&indented_path, &published.commit)
        .into_iter()
        .filter(|e| !e.ends_with("\tversion.json"))
        .chain([format!(
            "100644 blob {}\tversion.json",
            adopt_blob(
                &indented_path,
                b"{\"dataVersion\":\"1.0.0\",\"assetVersion\":\"asset-1\"}"
            )
        )])
        .collect();
    adopt_fixture_commit(
        &indented_path,
        "main",
        &entries,
        Some(&published.commit),
        "Sirius Master jp 1.0.0",
    );
    assert!(matches!(
        master_git::adopt_with_options(
            &root.path().join("indented-compact"),
            registry_scope(),
            &indented_remote,
            &indented,
        )
        .await,
        Err(master_git::Error::NotAdoptable)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_accepts_legacy_hk_alias() {
    use crate::{master_git, region::Region};
    let root = tempfile::tempdir().unwrap();
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    let table = adopt_blob(&remote_path, b"[]");
    let metadata = serde_json::to_vec_pretty(&json!({
        "schema_version": 1,
        "scope": {"region": "tw", "environment": "release", "platform": "iOS"},
        "version": "9.9.9",
        "content_sha256": "0".repeat(64),
        "files": [{"name": "MasterA.json", "size": 2, "sha256": "0".repeat(64)}],
        "source_manifest": {"version": "9.9.9", "files": []},
    }))
    .unwrap();
    let metadata = adopt_blob(&remote_path, &metadata);
    let commit = adopt_fixture_commit(
        &remote_path,
        "master-data",
        &[
            format!("100644 blob {table}\tMasterA.json"),
            format!("100644 blob {metadata}\tsirius-publication.json"),
        ],
        None,
        "Sirius Master tw 9.9.9",
    );
    let mut hk = registry_scope();
    hk.region = Region::Hk;
    let state = root.path().join("hk");
    let adoption = master_git::adopt(&state, hk, &remote).await.unwrap();
    assert!(adoption.adopted);
    assert_eq!(adoption.commit, commit);
    assert_eq!(adoption.version.as_deref(), Some("9.9.9"));
    assert!(matches!(
        master_git::adopt(&root.path().join("jp"), registry_scope(), &remote).await,
        Err(master_git::Error::NotAdoptable)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_remote_absent_and_noop_cases() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    assert!(matches!(
        master_git::adopt(&root.path().join("empty"), registry_scope(), &remote).await,
        Err(master_git::Error::NotAdoptable)
    ));
    let missing = master_git::Remote {
        url: url::Url::from_directory_path(root.path().join("missing.git"))
            .unwrap()
            .to_string(),
        ..remote.clone()
    };
    assert!(matches!(
        master_git::adopt(&root.path().join("missing"), registry_scope(), &missing).await,
        Err(master_git::Error::Git)
    ));
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let x = master_git::publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap()
        .commit;
    let equal = master_git::adopt(&state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!equal.adopted && equal.publication.is_none() && equal.version.is_none());
    assert_eq!(equal.commit, x);
    assert_eq!(equal.previous.as_deref(), Some(x.as_str()));
    install_plain_master(&source, "1.0.1", None, &[("MasterAlpha", b"[2]")]);
    let y = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap()
        .commit;
    let behind = master_git::adopt(&state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!behind.adopted && behind.publication.is_none());
    assert_eq!(behind.commit, y);
    assert_eq!(adopt_local_ref(&state, "master-data"), Some(y));
    assert_eq!(
        git_output(&remote_path, &["rev-parse", "refs/heads/master-data"])
            .unwrap()
            .trim(),
        x
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_cas_rejects_stale_expected_value() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    let x = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap()
        .commit;
    install_plain_master(&source, "1.0.1", None, &[("MasterAlpha", b"[2]")]);
    let y = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap()
        .commit;
    let options = master_git::Options::default();
    for stale in [Some(x.as_str()), None] {
        assert!(matches!(
            master_git::advance_for_test(&state, registry_scope(), &options, &x, stale).await,
            Err(master_git::Error::Git)
        ));
        assert_eq!(
            adopt_local_ref(&state, "master-data").as_deref(),
            Some(y.as_str())
        );
    }
    master_git::advance_for_test(&state, registry_scope(), &options, &x, Some(&y))
        .await
        .unwrap();
    assert_eq!(adopt_local_ref(&state, "master-data"), Some(x));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_adopt_respects_owner_lock_and_ownership() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    // The remote does not exist: reaching it would be `Git`, not the local refusal.
    let unreachable = master_git::Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(root.path().join("missing.git"))
            .unwrap()
            .to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    };
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("owner.lock"))
        .unwrap();
    owner.try_lock().unwrap();
    assert!(matches!(
        master_git::adopt(&state, registry_scope(), &unreachable).await,
        Err(master_git::Error::Locked)
    ));
    // Explicit unlock: see master_git_refuses_unowned_locked_and_linked_destinations.
    owner.unlock().unwrap();
    drop(owner);
    let occupied = root.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"user-data").unwrap();
    assert!(matches!(
        master_git::adopt(&occupied, registry_scope(), &unreachable).await,
        Err(master_git::Error::Ownership)
    ));
    // As for publication, only the lock file may be created; no marker or repository.
    assert!(!occupied.join("sirius-git.json").exists());
    assert!(!occupied.join("repository.git").exists());
    assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"user-data");
    let linked = root.path().join("linked");
    std::os::unix::fs::symlink(&state, &linked).unwrap();
    assert!(matches!(
        master_git::adopt(&linked, registry_scope(), &unreachable).await,
        Err(master_git::Error::Ownership)
    ));
    let mut wrong = registry_scope();
    wrong.environment = "review".into();
    assert!(matches!(
        master_git::adopt(&state, wrong, &unreachable).await,
        Err(master_git::Error::Ownership)
    ));
    assert!(matches!(
        master_git::adopt(
            &state,
            registry_scope(),
            &master_git::Remote {
                allow_file: false,
                ..unreachable.clone()
            }
        )
        .await,
        Err(master_git::Error::RemoteConfig)
    ));
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_worker_reports_missing_asset_version_and_retries_after_installation() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    install_plain_master(&source, "3.0.0", None, &[("MasterA", b"[]")]);
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: crate::master_git::Layout::IndentedRoot,
        branch: "main".into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 86400,
        timeout_seconds: 120,
        remote: None,
    });
    let game = GameClient::new(cfg.clone()).unwrap();
    let mut worker = crate::master_git_worker::Worker::new(&cfg, game.clone()).unwrap();
    assert!(matches!(
        worker.update_once().await,
        Err(crate::master_git::Error::AssetVersion)
    ));
    let status = game.master_git_status().await;
    assert_eq!(status["status"], "failed");
    assert_eq!(status["error_code"], "asset_version_unavailable");
    let repository = root.path().join("git/repository.git");
    assert_eq!(
        git_output(&repository, &["for-each-ref"]).unwrap_or_default(),
        ""
    );
    install_plain_master(&source, "3.0.1", Some("a-3"), &[("MasterA", b"[]")]);
    let receipt = worker.update_once().await.unwrap();
    assert!(receipt.changed);
    assert_eq!(game.master_git_status().await["status"], "ready");
    assert_eq!(
        git_output(&repository, &["show", "main:version.json"]).unwrap(),
        "{\n  \"dataVersion\": \"3.0.1\",\n  \"assetVersion\": \"a-3\"\n}\n"
    );
}

#[test]
fn master_git_layout_and_branch_configuration_is_strict_and_defaults_to_native() {
    use crate::master_git_worker::Config as GitConfig;
    let parsed: GitConfig = yaml_serde::from_str("state_directory: ./git\n").unwrap();
    assert_eq!(parsed.layout, crate::master_git::Layout::Native);
    assert_eq!(parsed.branch, "master-data");
    assert_eq!(parsed.options(), crate::master_git::Options::default());
    let parsed: GitConfig =
        yaml_serde::from_str("state_directory: ./git\nlayout: indented_root\nbranch: main\n")
            .unwrap();
    assert_eq!(parsed.layout, crate::master_git::Layout::IndentedRoot);
    assert_eq!(parsed.branch, "main");
    for invalid in [
        "state_directory: ./git\nlayout: pretty\n",
        "state_directory: ./git\nlayout: IndentedRoot\n",
        "state_directory: ./git\nbranches: main\n",
    ] {
        assert!(
            yaml_serde::from_str::<GitConfig>(invalid).is_err(),
            "{invalid}"
        );
    }
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(crate::region::Region::Jp);
    cfg.master_directory = Some(source);
    cfg.master_git = Some(parsed);
    cfg.master_git.as_mut().unwrap().state_directory = root.path().join("git");
    assert!(cfg.validate().is_ok());
    for branch in ["feature/x-1.2", "a_b"] {
        cfg.master_git.as_mut().unwrap().branch = branch.into();
        assert!(cfg.validate().is_ok(), "{branch}");
    }
    for branch in [
        "",
        "refs/heads/../x",
        "main.lock",
        "main\n",
        "a:b",
        "a@{1}",
        "a*",
    ] {
        cfg.master_git.as_mut().unwrap().branch = branch.into();
        assert!(cfg.validate().is_err(), "{branch:?}");
    }
}

#[tokio::test]
async fn master_update_records_asset_version_from_the_same_version_observation() {
    use crate::{master_registry as registry, master_update::MasterUpdater};
    let asset = |version: &str| {
        Reply::version().header(
            "x-asset-version",
            &format!(r#"{{"version":"{version}","iOS":"hash-{version}"}}"#),
        )
    };
    // Legacy installation of the same Master version without provenance.
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (mut manifest, decoder, bytes) = master_fixture();
    manifest.version = "master-fixture".into();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let legacy = crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
    assert!(legacy.resource_version.is_none());
    let legacy_manifest = registry::manifest(root.path(), None, registry_scope()).unwrap();
    assert!(!String::from_utf8_lossy(&legacy_manifest.bytes).contains("resource_version"));
    let legacy_manifest: registry::PublishedManifest =
        serde_json::from_slice(&legacy_manifest.bytes).unwrap();
    // A game response without an asset version keeps the legacy snapshot unchanged.
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
    ])
    .await;
    let game = fixture(vec![
        Reply::version(),
        asset("a1"),
        asset("a1"),
        asset("a2"),
        asset("a3"),
        asset("a4"),
    ])
    .await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = client(&game, cfg.clone());
    let updater = MasterUpdater::new(&cfg, c.clone()).unwrap();
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(
        std::fs::read_to_string(root.path().join("CURRENT")).unwrap(),
        legacy.snapshot
    );
    // Once reported, the same Master version is reinstalled once with its provenance.
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["receipt"]["resource_version"], "a1");
    let status: Value = serde_json::from_slice(
        &crate::master::read_current(root.path(), None)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(status["resource_version"], "a1");
    let installed: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(root.path(), None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(installed.resource_version.as_deref(), Some("a1"));
    installed.validate(&registry_scope()).unwrap();
    // Provenance does not change table content identity.
    assert_eq!(installed.content_sha256, legacy_manifest.content_sha256);
    // A later asset-only observation does not rewrite the recorded installation provenance.
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    // The final check must observe the same pair; a changed asset version aborts publication.
    let current = std::fs::read(root.path().join("CURRENT")).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let cfg = remote_master_config(&cdn, fresh.path());
    let changed = MasterUpdater::new(&cfg, client(&game, cfg.clone()))
        .unwrap()
        .update_once()
        .await;
    assert!(matches!(
        changed,
        Err(crate::master_update::UpdateError::Changed)
    ));
    assert!(!fresh.path().join("CURRENT").exists());
    assert_eq!(std::fs::read(root.path().join("CURRENT")).unwrap(), current);
    // A manifest carrying an unsafe asset version is rejected.
    let mut unsafe_manifest = installed.clone();
    unsafe_manifest.resource_version = Some("../x".into());
    assert!(unsafe_manifest.validate(&registry_scope()).is_err());
}

#[tokio::test]
async fn master_sync_propagates_owner_asset_version_without_redownloading_tables() {
    let (_owner_root, _, output, _) = registry_fixture();
    let owner_game = fixture(vec![]).await;
    let mut owner_cfg = config();
    owner_cfg.master_directory = Some(output.clone());
    let app = api::router(
        client(&owner_game, owner_cfg),
        "owner-read".into(),
        "owner-admin".into(),
    );
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let cfg = master_sync_config(origin, consumer.path().join("master"));
    let consumer_root = cfg.master_directory.clone().unwrap();
    let sync =
        crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let installed = |root: &std::path::Path| -> crate::master_registry::PublishedManifest {
        serde_json::from_slice(
            &crate::master_registry::manifest(root, None, registry_scope())
                .unwrap()
                .bytes,
        )
        .unwrap()
    };
    let first = sync.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert!(installed(&consumer_root).resource_version.is_none());
    // The owner records provenance for identical tables: consumers adopt it by local reuse.
    let (mut manifest, decoder, data) = master_fixture();
    let input = tempfile::tempdir().unwrap();
    manifest.version = "fixture-v1".into();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), data).unwrap();
    crate::master::import_directory_with_resource_version(
        input.path(),
        &output,
        &decoder,
        Some("owner-asset-7"),
    )
    .unwrap();
    assert!(crate::master::import_directory_with_resource_version(
        input.path(),
        &output,
        &decoder,
        Some("../bad")
    )
    .is_err());
    let owner = installed(&output);
    assert_eq!(owner.resource_version.as_deref(), Some("owner-asset-7"));
    assert_eq!(owner.content_sha256, first["content_sha256"]);
    let adopted = sync.update_once().await.unwrap();
    assert_eq!(adopted["action"], "updated");
    assert_eq!(adopted["downloaded_files"], 0);
    assert_eq!(adopted["receipt"]["resource_version"], "owner-asset-7");
    assert_eq!(adopted["receipt"]["source"], "registry");
    let local = installed(&consumer_root);
    assert_eq!(local.resource_version.as_deref(), Some("owner-asset-7"));
    assert_eq!(local.content_sha256, owner.content_sha256);
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    // A consumer can publish the indented layout from the propagated provenance.
    let state = consumer.path().join("git");
    crate::master_git::commit_with_options(
        &consumer_root,
        &state,
        registry_scope(),
        &Default::default(),
        &crate::master_git::Options {
            layout: crate::master_git::Layout::IndentedRoot,
            branch: "main".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        git_output(
            &state.join("repository.git"),
            &["show", "main:version.json"]
        )
        .unwrap(),
        "{\n  \"dataVersion\": \"fixture-v1\",\n  \"assetVersion\": \"owner-asset-7\"\n}\n"
    );
    server.abort();
}

/// Verified public server-list CDN roots (first line) and API origins per Global region.
const GLOBAL_SERVICES: [(crate::region::Region, &str, &str); 3] = [
    (
        crate::region::Region::Hk,
        "https://l12-prod-hk-all-gs-sirius.gamerfusiontech.com",
        "https://l14-prod-hk-patch-sirius.gamerfusiontech.com/prod/hk_27f3c91e8b62d6056c7a19f2e83b6d10",
    ),
    (
        crate::region::Region::En,
        "https://l14-prod-va-all-gs-sirius.bilibiligame.net",
        "https://l14-prod-sg-patch-sirius.bilibiligame.net/prod/en_3e8a72c5f1d9066b9a37c2e85f619db0",
    ),
    (
        crate::region::Region::Kr,
        "https://l14-prod-kr-all-gs-sirius.bilibiligame.net",
        "https://l14-prod-sg-patch-sirius.bilibiligame.net/prod/kr_461b4e9a7c2385f0e2d966a1b73c8f52",
    ),
];
/// Global VersionResponse: #1 master version, #2 resource (asset) version in the body.
fn global_version_reply(version: &str, resource: &str) -> Reply {
    let mut body = Vec::new();
    for (tag, value) in [(0x0a, version), (0x12, resource)] {
        body.push(tag);
        body.push(value.len() as u8);
        body.extend_from_slice(value.as_bytes());
    }
    let mut reply = Reply::version();
    reply.bytes = framed(body);
    reply
}
fn master_key_env() -> (String, String) {
    let name = format!("SIRIUS_GLOBAL_MASTER_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(
        format!("{name}_KEY"),
        (0..32).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    std::env::set_var(
        format!("{name}_IV"),
        (32..64).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    (format!("{name}_KEY"), format!("{name}_IV"))
}
/// Anonymous Global Master updater against a local mock CDN root.
fn global_master_config(
    region: crate::region::Region,
    cdn_root: &str,
    directory: &std::path::Path,
) -> Config {
    let mut cfg = regional_config(region);
    cfg.default_cdn_root = cdn_root.into();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.master_directory = Some(directory.into());
    let (key_hex_env, iv_hex_env) = master_key_env();
    cfg.master_update = Some(crate::config::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: crate::config::CdnAuthorization::None,
        username_env: None,
        key_hex_env,
        iv_hex_env,
        interval_seconds: 60,
    });
    cfg
}
fn global_scope(region: crate::region::Region) -> crate::master_registry::Scope {
    crate::master_registry::Scope {
        region,
        environment: "release".into(),
        platform: crate::region::Platform::Android,
    }
}
async fn get_json(app: &axum::Router, path: &str, token: &str) -> (u16, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::get(path)
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn global_master_pipeline_installs_serves_publishes_and_syncs_per_region() {
    use crate::{master, master_git, master_registry as registry, master_sync, region::Region};
    for (index, region) in [Region::Hk, Region::En, Region::Kr].into_iter().enumerate() {
        let n = region.name();
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("master");
        // Mock game (Global VERSION with body resourceVersion) and mock CDN without auth.
        let cdn = cdn_fixture(vec![
            cdn_reply(remote_master_manifest()),
            cdn_reply(master_fixture().2.to_vec()),
        ])
        .await;
        let game = fixture(vec![
            global_version_reply("master-fixture", "1.0.0.104"),
            global_version_reply("master-fixture", "1.0.0.104"),
            global_version_reply("master-fixture", "1.0.0.104"),
        ])
        .await;
        let cfg = global_master_config(region, &cdn.url, &directory);
        let c = client(&game, cfg.clone());
        let updater = crate::master_update::MasterUpdater::new(&cfg, c.clone()).unwrap();
        let result = updater.update_once().await.unwrap();
        assert_eq!(result["action"], "updated", "{n}");
        assert_eq!(result["receipt"]["region"], n);
        assert_eq!(result["receipt"]["resource_version"], "1.0.0.104");
        assert_eq!(result["receipt"]["source"], "remote");
        assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
        {
            let seen = cdn.received.lock().unwrap();
            assert_eq!(
                seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "/master/master-fixture/MasterManifest.json",
                    "/master/master-fixture/MasterFixture.bin"
                ]
            );
            assert!(seen
                .iter()
                .all(|(_, headers, _)| !headers.contains_key("authorization")));
        }
        assert_eq!(game.received.lock().unwrap()[0].1["x-platform"], "android");
        // Receipt and status carry the region; another region's view of the directory fails.
        let snapshot = std::fs::read_to_string(directory.join("CURRENT")).unwrap();
        let receipt: Value = serde_json::from_slice(
            &std::fs::read(directory.join(&snapshot).join("receipt.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt["region"], n);
        let status: Value = serde_json::from_slice(
            &master::read_current_in(&directory, None, region)
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert_eq!(status["region"], n);
        assert_eq!(status["resource_version"], "1.0.0.104");
        assert!(master::read_current_in(&directory, None, Region::Jp).is_err());
        assert!(master::read_current_in(&directory, Some("MasterFixture"), Region::Jp).is_err());
        let manifest: registry::PublishedManifest = serde_json::from_slice(
            &registry::manifest(&directory, None, global_scope(region))
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert_eq!(manifest.scope.region, region);
        assert_eq!(manifest.resource_version.as_deref(), Some("1.0.0.104"));
        assert!(registry::manifest(&directory, None, registry_scope()).is_err());
        assert!(registry::table(
            &directory,
            Region::Jp,
            &manifest.snapshot,
            "MasterFixture",
            &manifest.files[0].sha256
        )
        .is_err());
        // Content identity is region scoped: the same tables differ from JP's identity.
        let (_jp_root, _, jp_output, _) = registry_fixture();
        let jp: registry::PublishedManifest = serde_json::from_slice(
            &registry::manifest(&jp_output, None, registry_scope())
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert!(jp.files == manifest.files);
        assert_ne!(jp.content_sha256, manifest.content_sha256);

        // Proxy registry routes under /api/v1/{region}.
        let app = crate::api::router_at(
            c.clone(),
            format!("public-{n}"),
            format!("internal-{n}"),
            &format!("/api/v1/{n}"),
            &format!("/internal/v1/{n}"),
            None,
        );
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/{n}/master-data/manifest"),
            &format!("public-{n}"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["scope"]["region"], n);
        assert_eq!(body["content_sha256"], manifest.content_sha256);
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/{n}/master-data"),
            &format!("public-{n}"),
        )
        .await;
        assert_eq!((status, body["region"].as_str()), (200, Some(n)));
        let (status, _) = get_json(
            &app,
            &format!(
                "/api/v1/{n}/master-data/snapshots/{}/tables/MasterFixture/{}",
                manifest.snapshot, manifest.files[0].sha256
            ),
            &format!("public-{n}"),
        )
        .await;
        assert_eq!(status, 200);

        // Standalone registry with regional paths serves the same identity.
        let mut registry_cfg = standalone_registry_config(directory.clone());
        registry_cfg.scope = global_scope(region);
        registry_cfg.regional_paths = true;
        let owner_app = registry_cfg.prepare().unwrap().router;
        let (status, body) = get_json(
            &owner_app,
            &format!("/api/v1/{n}/master-data/manifest"),
            "owner-read",
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["content_sha256"], manifest.content_sha256);
        assert_eq!(
            get_json(&owner_app, "/api/v1/jp/master-data/manifest", "owner-read")
                .await
                .0,
            404
        );

        // indented_root Git publication with version.json and region-named commits.
        let state = root.path().join("git");
        let options = master_git::Options {
            layout: master_git::Layout::IndentedRoot,
            branch: "main".into(),
            ..Default::default()
        };
        let policy = master_git::CommitPolicy::default();
        let receipt = master_git::commit_with_options(
            &directory,
            &state,
            global_scope(region),
            &policy,
            &options,
        )
        .await
        .unwrap();
        assert!(receipt.changed);
        assert_eq!(receipt.content_sha256, manifest.content_sha256);
        let repository = state.join("repository.git");
        assert_eq!(
            git_output(&repository, &["show", "main:version.json"]).unwrap(),
            String::from_utf8(master_git::version_document("master-fixture", "1.0.0.104")).unwrap()
        );
        assert_eq!(
            git_output(&repository, &["log", "-1", "--format=%s", "main"]).unwrap(),
            format!("Sirius Master {n} master-fixture\n")
        );
        assert_eq!(
            master_git_message(&repository, &receipt.commit).0,
            format!(
                "Sirius Master {n} master-fixture\n\nSirius-Content-SHA256: {}\n",
                manifest.content_sha256
            )
        );
        // The Git state is owned by this region; another region's scope is refused.
        let other = [Region::Jp, Region::Hk, Region::En, Region::Kr][(index + 2) % 4];
        assert!(matches!(
            master_git::commit_with_options(
                &directory,
                &state,
                global_scope(other),
                &policy,
                &options
            )
            .await,
            Err(master_git::Error::Ownership)
        ));
        #[cfg(unix)]
        {
            let remote_path = root.path().join("remote.git");
            assert!(std::process::Command::new("git")
                .args(["init", "--bare", "--quiet"])
                .arg(&remote_path)
                .status()
                .unwrap()
                .success());
            let remote = master_git::Remote {
                proxy_url_env: None,
                url: url::Url::from_directory_path(&remote_path)
                    .unwrap()
                    .to_string(),
                authorization_env: None,
                allow_http: false,
                allow_file: true,
            };
            let pushed = master_git::publish_with_options(
                &directory,
                &root.path().join("git-remote"),
                global_scope(region),
                &remote,
                &policy,
                &options,
            )
            .await
            .unwrap();
            assert!(pushed.remote_verified);
            assert_eq!(
                git_output(&remote_path, &["show", "main:version.json"]).unwrap(),
                "{\n  \"dataVersion\": \"master-fixture\",\n  \"assetVersion\": \"1.0.0.104\"\n}\n"
            );
        }

        // Same-region owner/consumer synchronization carries region and asset version.
        let (origin, server) = peer_http_server(owner_app.clone()).await;
        let token_env = format!("SIRIUS_GLOBAL_SYNC_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&token_env, "owner-read");
        let policy_for = |regional_paths| master_sync::Config {
            origin: origin.clone(),
            token_env: token_env.clone(),
            regional_paths,
            allow_http: true,
            interval_seconds: 60,
            timeout_seconds: 5,
            request_timeout_ms: 2000,
        };
        let consumer = root.path().join("consumer");
        let syncer = master_sync::Syncer::standalone(
            policy_for(true),
            global_scope(region),
            consumer.clone(),
            None,
        )
        .unwrap();
        let synced = syncer.update_once().await.unwrap();
        assert_eq!(synced["action"], "updated");
        assert_eq!(synced["receipt"]["region"], n);
        assert_eq!(synced["receipt"]["source"], "registry");
        assert_eq!(synced["receipt"]["resource_version"], "1.0.0.104");
        assert_eq!(synced["content_sha256"], manifest.content_sha256);
        assert_eq!(syncer.update_once().await.unwrap()["action"], "unchanged");
        // Cross-region consumers are rejected: another region's regional path does not exist,
        // and a non-regional owner's manifest fails the consumer's scope check.
        let wrong = master_sync::Syncer::standalone(
            policy_for(true),
            global_scope(other),
            root.path().join("x"),
            None,
        )
        .unwrap();
        assert!(wrong.update_once().await.is_err());
        server.abort();
        let mut flat_cfg = standalone_registry_config(directory.clone());
        flat_cfg.scope = global_scope(region);
        let (flat_origin, flat_server) = peer_http_server(flat_cfg.prepare().unwrap().router).await;
        let mut flat = policy_for(false);
        flat.origin = flat_origin;
        let wrong_scope = master_sync::Syncer::standalone(
            flat.clone(),
            global_scope(other),
            root.path().join("y"),
            None,
        )
        .unwrap();
        assert!(matches!(
            wrong_scope.update_once().await,
            Err(master_sync::Error::Integrity)
        ));
        assert!(!root.path().join("y/CURRENT").exists());
        // A same-scope owner never installs on top of another region's directory history.
        let before = std::fs::read(jp_output.join("CURRENT")).unwrap();
        let onto_jp =
            master_sync::Syncer::standalone(flat, global_scope(region), jp_output.clone(), None)
                .unwrap();
        assert!(matches!(
            onto_jp.update_once().await,
            Err(master_sync::Error::Storage)
        ));
        assert_eq!(std::fs::read(jp_output.join("CURRENT")).unwrap(), before);
        flat_server.abort();

        // Notifications use the region's internal path and scope.
        let hints = Arc::new(Mutex::new(Vec::new()));
        let seen = hints.clone();
        let notify_app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let seen = seen.clone();
            async move {
                let path = request.uri().path().to_owned();
                let body = request.into_body().collect().await.unwrap().to_bytes();
                seen.lock()
                    .unwrap()
                    .push((path, serde_json::from_slice::<Value>(&body).unwrap()));
                (
                    axum::http::StatusCode::ACCEPTED,
                    axum::Json(json!({"status":"accepted"})),
                )
            }
        });
        let (notify_origin, notify_server) = peer_http_server(notify_app).await;
        let mut target = crate::master_notify::Target::new(
            &notify_origin,
            "consumer-hint",
            global_scope(region),
            true,
            true,
            2000,
        )
        .unwrap();
        assert!(target.deliver(&manifest.content_sha256).await.unwrap());
        {
            let hints = hints.lock().unwrap();
            assert_eq!(hints[0].0, format!("/internal/v1/{n}/master-data/sync"));
            assert_eq!(hints[0].1["scope"]["region"], n);
        }
        notify_server.abort();
    }
}

#[test]
fn global_master_cdn_authorization_is_explicit_and_jp_keeps_its_credential() {
    use crate::{config::CdnAuthorization, region::Region};
    let root = tempfile::tempdir().unwrap();
    for (region, endpoint, cdn) in GLOBAL_SERVICES {
        let mut cfg = global_master_config(region, cdn, &root.path().join(region.name()));
        cfg.endpoint = endpoint.into();
        cfg.validate().unwrap();
        // A credential for the anonymous root is ambiguous; a username is meaningless.
        let mut bad = cfg.clone();
        bad.cdn_credential_env = BTreeMap::from([(cdn.into(), "SIRIUS_UNUSED_CDN".into())]);
        assert!(bad.validate().is_err());
        let mut bad = cfg.clone();
        bad.master_update.as_mut().unwrap().username_env = Some("SIRIUS_UNUSED_USER".into());
        assert!(bad.validate().is_err());
        // Basic remains available for Global, but requires the credential reference.
        let mut basic = cfg.clone();
        let update = basic.master_update.as_mut().unwrap();
        update.cdn_authorization = CdnAuthorization::Basic;
        update.username_env = Some("SIRIUS_UNUSED_USER".into());
        assert!(basic.validate().is_err());
        basic.cdn_credential_env = BTreeMap::from([(cdn.into(), "SIRIUS_UNUSED_CDN".into())]);
        basic.validate().unwrap();
        // Discovery-only Global profiles no longer need a CDN credential reference.
        let mut discovery = cfg.clone();
        discovery.master_update = None;
        discovery.master_directory = None;
        discovery.validate().unwrap();
        // Region-mismatched CDN roots stay rejected.
        for (other, _, other_cdn) in GLOBAL_SERVICES {
            if other != region {
                let mut wrong = cfg.clone();
                wrong.default_cdn_root = other_cdn.into();
                assert!(wrong.validate().is_err());
            }
        }
        // CN stays reserved.
        let mut cn = cfg.clone();
        cn.region = Region::Cn;
        assert!(cn.validate().is_err());
    }
    // JP Master always requires Basic with its credential reference.
    let jp = remote_master_config_at("https://static.bang-dream-on.jp", root.path());
    jp.validate().unwrap();
    let parsed: crate::config::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60\n",
    )
    .unwrap();
    assert_eq!(parsed.cdn_authorization, CdnAuthorization::Basic);
    let mut anonymous = jp.clone();
    let update = anonymous.master_update.as_mut().unwrap();
    update.cdn_authorization = CdnAuthorization::None;
    update.username_env = None;
    assert!(anonymous.validate().is_err());
    anonymous.cdn_credential_env.clear();
    assert!(anonymous.validate().is_err());
    let mut missing = jp.clone();
    missing.cdn_credential_env.clear();
    assert!(missing.validate().is_err());
    let mut missing = jp.clone();
    missing.master_update.as_mut().unwrap().username_env = None;
    assert!(missing.validate().is_err());
    let mut discovery = jp.clone();
    discovery.master_update = None;
    discovery.cdn_credential_env.clear();
    assert!(discovery.validate().is_err());
}

#[tokio::test]
async fn jp_master_download_still_requires_its_credential_and_global_ignores_announced_roots() {
    use crate::{master_update::MasterUpdater, region::Region};
    let root = tempfile::tempdir().unwrap();
    // JP without the referenced CDN secret never contacts the CDN.
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![Reply::version(), Reply::version()]).await;
    let mut cfg = remote_master_config(&cdn, &root.path().join("jp"));
    let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
    std::env::remove_var(&reference);
    let c = client(&game, cfg.clone());
    let updater = MasterUpdater::new(&cfg, c).unwrap();
    assert!(matches!(
        updater.update_once().await,
        Err(crate::master_update::UpdateError::Target)
    ));
    assert!(cdn.received.lock().unwrap().is_empty());
    // An anonymous JP (or CN) updater cannot be constructed, even bypassing validation.
    let update = cfg.master_update.as_mut().unwrap();
    update.cdn_authorization = crate::config::CdnAuthorization::None;
    update.username_env = None;
    for region in [Region::Jp, Region::Cn] {
        cfg.region = region;
        let c = client(&game, regional_config(Region::Jp));
        assert!(MasterUpdater::new(&cfg, c).is_err());
    }
    // Global anonymous access follows only the configured root, never a server-announced one.
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")
        .header("x-sirius-env", "https://elsewhere.example/prod/en_x")])
    .await;
    let cfg = global_master_config(Region::En, &cdn.url, &root.path().join("en"));
    let c = client(&game, cfg.clone());
    let updater = MasterUpdater::new(&cfg, c).unwrap();
    assert!(matches!(
        updater.update_once().await,
        Err(crate::master_update::UpdateError::Target)
    ));
    assert!(cdn.received.lock().unwrap().is_empty());
}

#[test]
fn master_import_records_region_and_directories_never_mix_regions() {
    use crate::{master, master_registry as registry, region::Region};
    let (_root, input, jp_output, first) = registry_fixture();
    assert_eq!(first.region, Region::Jp);
    let (_, decoder, _) = master_fixture();
    // A JP directory never accepts another region's import.
    assert!(
        master::import_directory_for_region(&input, &jp_output, &decoder, None, Region::Hk)
            .is_err()
    );
    assert!(
        master::import_directory_for_region(&input, &jp_output, &decoder, None, Region::Cn)
            .is_err()
    );
    let root = tempfile::tempdir().unwrap();
    let kr = root.path().join("kr");
    let receipt =
        master::import_directory_for_region(&input, &kr, &decoder, Some("1.0.0.104"), Region::Kr)
            .unwrap();
    assert_eq!(receipt.region, Region::Kr);
    registry::manifest(&kr, None, global_scope(Region::Kr)).unwrap();
    let history = registry::history(&kr, global_scope(Region::Kr), 10).unwrap();
    assert_eq!(history.entries.len(), 1);
    assert!(registry::history(&kr, global_scope(Region::En), 10).is_err());
    assert!(master::import_directory(&input, &kr, &decoder).is_err());
    // Legacy JP receipts (no region field) remain JP snapshots and keep their identity.
    let snapshot = std::fs::read_to_string(jp_output.join("CURRENT")).unwrap();
    let path = jp_output.join(&snapshot).join("receipt.json");
    let mut legacy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(legacy["region"], "jp");
    let before = registry::manifest(&jp_output, None, registry_scope()).unwrap();
    legacy.as_object_mut().unwrap().remove("region");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let after = registry::manifest(&jp_output, None, registry_scope()).unwrap();
    assert_eq!(before.bytes, after.bytes);
    assert!(registry::manifest(&jp_output, None, global_scope(Region::Hk)).is_err());
    let status: Value = serde_json::from_slice(
        &master::read_current_in(&jp_output, None, Region::Jp)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(status["region"], "jp");
    master::import_directory(&input, &jp_output, &decoder).unwrap();
    for bad in [json!("cn"), json!("global"), json!(1)] {
        legacy["region"] = bad;
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(registry::history(&jp_output, registry_scope(), 10).is_err());
    }
}

#[test]
fn multi_region_master_publishers_validate_with_distinct_state() {
    use crate::deployment::DeploymentConfig;
    let source = include_str!("../docs/examples/master-publisher.yaml");
    for (name, value) in [
        ("SIRIUS_JP_API_TOKEN", "publisher-public-jp"),
        ("SIRIUS_JP_INTERNAL_TOKEN", "publisher-internal-jp"),
        ("SIRIUS_HK_API_TOKEN", "publisher-public-hk"),
        ("SIRIUS_HK_INTERNAL_TOKEN", "publisher-internal-hk"),
        ("SIRIUS_EN_API_TOKEN", "publisher-public-en"),
        ("SIRIUS_EN_INTERNAL_TOKEN", "publisher-internal-en"),
        ("SIRIUS_KR_API_TOKEN", "publisher-public-kr"),
        ("SIRIUS_KR_INTERNAL_TOKEN", "publisher-internal-kr"),
        ("SIRIUS_JP_CDN_USERNAME", "publisher-cdn-user"),
        ("SIRIUS_JP_CDN_CREDENTIAL", "publisher-cdn-secret"),
        (
            "SIRIUS_MASTER_KEY_HEX",
            &(0..32).map(|i| format!("{i:02x}")).collect::<String>(),
        ),
        (
            "SIRIUS_MASTER_IV_HEX",
            &(32..64).map(|i| format!("{i:02x}")).collect::<String>(),
        ),
        (
            "SIRIUS_MASTER_GIT_JP_AUTHORIZATION",
            "Authorization: Bearer git-jp",
        ),
        (
            "SIRIUS_MASTER_GIT_HK_AUTHORIZATION",
            "Authorization: Bearer git-hk",
        ),
        (
            "SIRIUS_MASTER_GIT_EN_AUTHORIZATION",
            "Authorization: Bearer git-en",
        ),
        (
            "SIRIUS_MASTER_GIT_KR_AUTHORIZATION",
            "Authorization: Bearer git-kr",
        ),
    ] {
        std::env::set_var(name, value);
    }
    let deployment = DeploymentConfig::parse(source).unwrap();
    let DeploymentConfig::Multi(multi) = &deployment else {
        panic!("publisher example must be multi-region");
    };
    for (name, c) in &multi.regions {
        let update = c.master_update.as_ref().unwrap();
        let git = c.master_git.as_ref().unwrap();
        assert_eq!(git.layout, crate::master_git::Layout::IndentedRoot);
        assert_eq!(git.branch, "main");
        let repository = name.as_str();
        assert_eq!(
            git.remote.as_ref().unwrap().url,
            format!("https://github.com/Srirus-Project/sirius-{repository}-master.git")
        );
        assert_eq!(
            update.cdn_authorization == crate::config::CdnAuthorization::Basic,
            name == "jp"
        );
    }
    let prepared = deployment.prepare().unwrap();
    assert_eq!(prepared.updaters.len(), 4);
    assert_eq!(prepared.git_publishers.len(), 4);
    // Shared directories, remotes or Git credentials across regions are rejected.
    let mutate = |edit: &dyn Fn(&mut crate::deployment::MultiConfig)| {
        let mut changed = multi.as_ref().clone();
        edit(&mut changed);
        DeploymentConfig::Multi(Box::new(changed))
    };
    let shared_directory = mutate(&|m| {
        let jp = m.regions["jp"].master_directory.clone();
        m.regions.get_mut("kr").unwrap().master_directory = jp;
    });
    assert!(shared_directory.validate().is_err());
    let shared_state = mutate(&|m| {
        let state = m.regions["en"]
            .master_git
            .as_ref()
            .unwrap()
            .state_directory
            .clone();
        m.regions
            .get_mut("hk")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .state_directory = state;
    });
    assert!(shared_state.validate().is_err());
    let state_is_snapshot = mutate(&|m| {
        let directory = m.regions["en"].master_directory.clone().unwrap();
        m.regions
            .get_mut("kr")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .state_directory = directory;
    });
    assert!(state_is_snapshot.validate().is_err());
    // Regions share one SDK session per identity, so one SDK state directory.
    let sdk_state = |hk: &str, en: &str| {
        let (hk, en) = (hk.to_owned(), en.to_owned());
        mutate(&move |m| {
            for (region, directory) in [("hk", &hk), ("en", &en)] {
                m.regions.get_mut(region).unwrap().global_login =
                    Some(crate::global_account::LoginConfig {
                        state_directory: Some(directory.into()),
                        ..Default::default()
                    });
            }
        })
    };
    assert!(sdk_state("/data/sdk", "/data/sdk").validate().is_ok());
    assert!(sdk_state("/data/sdk", "/data/other").validate().is_err());
    let shared_remote = mutate(&|m| {
        let remote = m.regions["jp"].master_git.as_ref().unwrap().remote.clone();
        m.regions
            .get_mut("en")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .remote = remote;
    });
    assert!(shared_remote.validate().is_err());
    let shared_token = mutate(&|m| {
        m.regions
            .get_mut("kr")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .remote
            .as_mut()
            .unwrap()
            .authorization_env = Some("SIRIUS_MASTER_GIT_EN_AUTHORIZATION".into());
    });
    shared_token.validate().unwrap();
    assert!(shared_token.prepare().is_err());
    let anonymous_jp = mutate(&|m| {
        let jp = m.regions.get_mut("jp").unwrap();
        let update = jp.master_update.as_mut().unwrap();
        update.cdn_authorization = crate::config::CdnAuthorization::None;
        update.username_env = None;
        jp.cdn_credential_env.clear();
    });
    assert!(anonymous_jp.validate().is_err());
}

#[test]
fn hk_is_canonical_and_the_deprecated_alias_is_configuration_input_only() {
    use crate::{master_registry as registry, region::Region};
    assert_eq!(Region::Hk.name(), "hk");
    assert_eq!(Region::Hk.area_id(), Some("2"));
    assert_eq!(serde_json::to_value(Region::Hk).unwrap(), json!("hk"));
    assert_eq!(Region::from_name("hk"), Some(Region::Hk));
    assert_eq!(Region::from_name("tw"), None);
    // Wire formats (peer identities, hints, manifests, jobs) never accept the alias.
    assert!(serde_json::from_value::<Region>(json!("tw")).is_err());
    assert!(serde_json::from_value::<registry::Scope>(
        json!({"region":"tw","environment":"release","platform":"Android"})
    )
    .is_err());
    // Configuration and CLI input accept it as hk.
    assert_eq!(Region::from_config_name("tw"), Some(Region::Hk));
    assert!(crate::region::deprecated_alias_used());
    let example = include_str!("../docs/examples/hk.yaml");
    let legacy = example.replacen("\"region\": \"hk\"", "\"region\": \"tw\"", 1);
    assert_ne!(legacy, example);
    let parsed = crate::deployment::DeploymentConfig::parse(&legacy).unwrap();
    assert_eq!(parsed.single().unwrap().region, Region::Hk);
    let standalone: crate::registry_service::Config = yaml_serde::from_str(
        "listen: 127.0.0.1:0\ntoken_env: SIRIUS_UNUSED\nscope: {region: tw, environment: release, platform: Android}\nbackend: {kind: files, directory: data/hk/master}\n",
    )
    .unwrap();
    assert!(
        standalone.scope
            == registry::Scope {
                region: Region::Hk,
                environment: "release".into(),
                platform: crate::region::Platform::Android,
            }
    );
    assert!(yaml_serde::from_str::<crate::registry_service::Config>(
        "listen: 127.0.0.1:0\ntoken_env: SIRIUS_UNUSED\nscope: {region: global, environment: release, platform: Android}\nbackend: {kind: files, directory: data/hk/master}\n",
    )
    .is_err());
    // One warning per process, after logging starts, that never spells the alias.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("application.log");
    let config = crate::application_log::Config {
        level: crate::application_log::Level::Info,
        format: crate::access_log::Format::Json,
        output: crate::access_log::Output::File {
            path: path.clone(),
            rotation: crate::access_log::Rotation::Never,
            max_files: 1,
        },
        queue_capacity: 16,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    let logged = tracing::subscriber::with_default(subscriber, || {
        [
            crate::region::warn_deprecated_alias(),
            crate::region::warn_deprecated_alias(),
        ]
    });
    drop(guard);
    assert_eq!(logged, [true, false]);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("deprecated_region_alias") && text.contains("WARN"));
    assert!(!text.contains("tw"));
}

#[test]
fn multi_region_alias_key_maps_to_hk_and_both_keys_are_rejected() {
    use crate::{deployment::DeploymentConfig, region::Region};
    let source = include_str!("../sirius-multi-region-config.example.yaml");
    let example: yaml_serde::Value = yaml_serde::from_str(source).unwrap();
    // Rename the hk entry's key (and optionally its region) to the deprecated alias.
    let with_alias = |region: &str| {
        let mut value = example.clone();
        let regions = value["regions"].as_mapping_mut().unwrap();
        let mut hk = regions.remove("hk").unwrap();
        hk["region"] = region.into();
        regions.insert("tw".into(), hk);
        yaml_serde::to_string(&value).unwrap()
    };
    for text in [with_alias("tw"), with_alias("hk")] {
        match DeploymentConfig::parse(&text).unwrap() {
            DeploymentConfig::Multi(m) => {
                assert!(m.regions.keys().eq(["en", "hk", "jp", "kr"]));
                assert_eq!(m.regions["hk"].region, Region::Hk);
            }
            DeploymentConfig::Single(_) => panic!("multi-region example"),
        }
    }
    assert!(crate::region::deprecated_alias_used());
    // Both spellings in one map are rejected, never merged.
    let mut value = example.clone();
    let hk = value["regions"]["hk"].clone();
    value["regions"]
        .as_mapping_mut()
        .unwrap()
        .insert("tw".into(), hk);
    let both = yaml_serde::to_string(&value).unwrap();
    let error = DeploymentConfig::parse(&both).err().unwrap().to_string();
    assert!(error.contains("hk"), "{error}");
    assert!(!error.contains("tw"), "{error}");
}

#[tokio::test]
async fn legacy_hk_receipts_and_git_state_are_read_as_hk_and_never_written_back() {
    use crate::{master, master_git, master_registry as registry, region::Region};
    let (_fixture_root, input, _, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("hk");
    master::import_directory_for_region(
        &input,
        &directory,
        &decoder,
        Some("1.0.0.104"),
        Region::Hk,
    )
    .unwrap();
    let state = root.path().join("git");
    master_git::commit(&directory, &state, global_scope(Region::Hk))
        .await
        .unwrap();
    let before = registry::manifest(&directory, None, global_scope(Region::Hk)).unwrap();
    // Rewrite the receipt and the Git ownership marker as a pre-1.2.1 build recorded them.
    let snapshot = std::fs::read_to_string(directory.join("CURRENT")).unwrap();
    let receipt_path = directory.join(&snapshot).join("receipt.json");
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["region"], "hk");
    receipt["region"] = json!("tw");
    std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let marker = state.join("sirius-git.json");
    let mut owner: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(owner["scope"]["region"], "hk");
    owner["scope"]["region"] = json!("tw");
    std::fs::write(&marker, serde_json::to_vec(&owner).unwrap()).unwrap();
    // Reads treat the legacy receipt as hk, with an unchanged identity.
    let after = registry::manifest(&directory, None, global_scope(Region::Hk)).unwrap();
    assert_eq!(before.bytes, after.bytes);
    assert!(!String::from_utf8(after.bytes).unwrap().contains("\"tw\""));
    assert!(registry::manifest(&directory, None, registry_scope()).is_err());
    let status = master::read_current_in(&directory, None, Region::Hk).unwrap();
    let status: Value = serde_json::from_slice(&status.bytes).unwrap();
    assert_eq!(status["region"], "hk");
    assert!(master::read_current_in(&directory, None, Region::Jp).is_err());
    // A new installation into the directory records hk; the legacy one is left as it was.
    let next = master::import_directory_for_region(
        &input,
        &directory,
        &decoder,
        Some("1.0.0.105"),
        Region::Hk,
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&next).unwrap()["region"], "hk");
    // Git state recorded with the alias is accepted and its marker rewritten to hk.
    let published = master_git::commit(&directory, &state, global_scope(Region::Hk))
        .await
        .unwrap();
    let owner: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(owner["scope"]["region"], "hk");
    assert!(!serde_json::to_string(&published)
        .unwrap()
        .contains("\"tw\""));
    assert_eq!(
        git_output(
            &state.join("repository.git"),
            &["log", "--format=%s", "master-data"]
        )
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .split(' ')
        .nth(2),
        Some("hk")
    );
    // Another region's Git state is still refused.
    owner_marker_region(&marker, "en");
    assert!(
        master_git::commit(&directory, &state, global_scope(Region::Hk))
            .await
            .is_err()
    );
}
fn owner_marker_region(marker: &std::path::Path, region: &str) {
    let mut owner: Value = serde_json::from_slice(&std::fs::read(marker).unwrap()).unwrap();
    owner["scope"]["region"] = json!(region);
    std::fs::write(marker, serde_json::to_vec(&owner).unwrap()).unwrap();
}

#[tokio::test]
async fn hk_routes_serve_hk_and_alias_paths_are_not_found() {
    use crate::{
        deployment::{DeploymentConfig, MultiConfig},
        region::Region,
    };
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        regions: BTreeMap::from([("hk".into(), regional_config(Region::Hk))]),
    }));
    let app = deployment.prepare().unwrap().router;
    let (status, body) = get_json(&app, "/api/v1/hk/regions", "public-hk").await;
    assert_eq!(status, 200);
    assert_eq!(body["selected"], "hk");
    let text = body.to_string();
    assert!(text.contains("\"hk\"") && !text.contains("tw"), "{text}");
    let (status, body) = get_json(&app, "/internal/v1/hk/protocol", "internal-hk").await;
    assert_eq!(status, 200, "{body}");
    for (path, token) in [
        ("/api/v1/tw/regions", "public-hk"),
        ("/api/v1/tw/system", "public-hk"),
        ("/api/v1/tw/master-data/manifest", "public-hk"),
        ("/internal/v1/tw/protocol", "internal-hk"),
    ] {
        assert_eq!(get_json(&app, path, token).await.0, 404, "{path}");
    }
    // The standalone registry's regional paths use hk only.
    let (_root, input, _, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let directory = tempfile::tempdir().unwrap();
    let master = directory.path().join("hk");
    crate::master::import_directory_for_region(&input, &master, &decoder, None, Region::Hk)
        .unwrap();
    let mut registry_cfg = standalone_registry_config(master);
    registry_cfg.scope = global_scope(Region::Hk);
    registry_cfg.regional_paths = true;
    let registry = registry_cfg.prepare().unwrap().router;
    let (status, body) = get_json(&registry, "/api/v1/hk/master-data/manifest", "owner-read").await;
    assert_eq!(status, 200);
    assert_eq!(body["scope"]["region"], "hk");
    assert!(!body.to_string().contains("\"tw\""));
    assert_eq!(
        get_json(&registry, "/api/v1/tw/master-data/manifest", "owner-read")
            .await
            .0,
        404
    );
}

/// Anonymous Global resource snapshots against a local mock CDN root.
fn global_snapshot_config(region: crate::region::Region, cdn_root: &str) -> Config {
    let mut cfg = regional_config(region);
    cfg.default_cdn_root = cdn_root.into();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.resource_snapshot = Some(crate::config::ResourceSnapshotConfig {
        cdn_authorization: crate::config::CdnAuthorization::None,
        username_env: None,
        catalog_hash_ttl_seconds: 60,
        network: Default::default(),
    });
    cfg
}
const SYNTHETIC_CATALOG_HASH: &str = "0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn global_resource_snapshot_uses_version_body_and_anonymous_catalog_hash() {
    use crate::region::Region;
    for region in [Region::Hk, Region::En, Region::Kr] {
        let n = region.name();
        // The client trims the body; case is normalized.
        let cdn = cdn_fixture(vec![
            cdn_reply(format!(" {}\r\n", SYNTHETIC_CATALOG_HASH.to_uppercase()).into_bytes()),
            cdn_reply(b"fedcba9876543210fedcba9876543210".to_vec()),
        ])
        .await;
        let reply = |rv: &str| {
            global_version_reply("master-fixture", rv).header("x-asset-version", "unknown")
        };
        let game = fixture(vec![
            reply("1.0.0.104"),
            reply("1.0.0.104"),
            reply("1.0.0.105"),
        ])
        .await;
        let c = client(&game, global_snapshot_config(region, &cdn.url));
        let snapshot = c.refresh_resource_snapshot().await.unwrap();
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["schema_version"], 3, "{n}");
        assert_eq!(value["region"], n);
        assert_eq!(value["platform"], "Android");
        assert_eq!(value["protocol_version"], "1.0.3");
        assert_eq!(value["master_version"], "master-fixture");
        assert_eq!(value["resource_version"], "1.0.0.104");
        assert_eq!(value["platform_hash"], SYNTHETIC_CATALOG_HASH);
        assert_eq!(value["effective_cdn_root"], cdn.url);
        assert_eq!(value["credential_ref"], "");
        assert_eq!(value["cdn_authorization"], "none");
        assert_eq!(value["catalog_layout"], "global");
        assert_eq!(
            value["catalog_url"],
            format!("{}/asset/Android/catalog_1.0.0.104.bin", cdn.url)
        );
        assert_eq!(
            value["bundle_base_url"],
            format!("{}/asset/Android", cdn.url)
        );
        // The internal snapshot route reuses the build; the hash is memoized per version.
        let served = c.snapshot().await.unwrap();
        assert_eq!(served["stale"], false);
        assert_eq!(served["snapshot"], value);
        let again = c.refresh_resource_snapshot().await.unwrap();
        assert_eq!(again.platform_hash, SYNTHETIC_CATALOG_HASH);
        assert!(again.observed_at >= snapshot.observed_at);
        assert_eq!(cdn.received.lock().unwrap().len(), 1);
        // A new resource version fetches its own catalog hash.
        let newer = c.refresh_resource_snapshot().await.unwrap();
        assert_eq!(newer.resource_version, "1.0.0.105");
        assert_eq!(newer.platform_hash, "fedcba9876543210fedcba9876543210");
        let seen = cdn.received.lock().unwrap();
        assert_eq!(
            seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            [
                "/asset/Android/catalog_1.0.0.104.hash",
                "/asset/Android/catalog_1.0.0.105.hash"
            ]
        );
        assert!(seen
            .iter()
            .all(|(_, headers, _)| !headers.contains_key("authorization")));
    }
}

#[tokio::test]
async fn global_resource_snapshot_rejects_unknown_versions_bad_hashes_and_other_roots() {
    use crate::region::Region;
    // `unknown`, a missing body field and unsafe values never reach the CDN.
    for resource in ["unknown", "", "../1"] {
        let cdn = cdn_fixture(vec![]).await;
        let game = fixture(vec![global_version_reply("master-fixture", resource)]).await;
        let c = client(&game, global_snapshot_config(Region::En, &cdn.url));
        assert!(matches!(
            c.refresh_resource_snapshot().await,
            Err(AppError::SnapshotUnavailable)
        ));
        assert!(c.snapshot().await.is_err());
        assert!(cdn.received.lock().unwrap().is_empty(), "{resource}");
    }
    // Invalid, oversized or missing `.hash` bodies produce no snapshot.
    let mut not_found = cdn_reply(Vec::new());
    not_found.http_status = 404;
    let mut redirect = cdn_reply(Vec::new());
    redirect.http_status = 302;
    redirect = redirect.header("location", "https://elsewhere.example/catalog.hash");
    for reply in [
        cdn_reply(b"not-a-hash".to_vec()),
        cdn_reply(format!("{SYNTHETIC_CATALOG_HASH}0").into_bytes()),
        cdn_reply(vec![b'a'; 300]),
        not_found,
        redirect,
    ] {
        let cdn = cdn_fixture(vec![reply]).await;
        let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")]).await;
        let c = client(&game, global_snapshot_config(Region::Kr, &cdn.url));
        assert!(matches!(
            c.refresh_resource_snapshot().await,
            Err(AppError::SnapshotUnavailable)
        ));
        assert!(c.snapshot().await.is_err());
        assert_eq!(cdn.received.lock().unwrap().len(), 1);
    }
    // A server-announced root is never followed.
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")
        .header("x-sirius-env", "https://other.example/prod/hk_other")])
    .await;
    let c = client(&game, global_snapshot_config(Region::Hk, &cdn.url));
    assert!(c.refresh_resource_snapshot().await.is_err());
    assert!(cdn.received.lock().unwrap().is_empty());
    // Without `resource_snapshot`, Global keeps reporting no snapshot and never calls the CDN.
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")]).await;
    let mut cfg = global_snapshot_config(Region::Hk, "https://cdn.example");
    cfg.resource_snapshot = None;
    let c = client(&game, cfg);
    assert!(c.refresh_resource_snapshot().await.is_err());
    assert!(c.snapshot().await.is_err());
}

#[tokio::test]
async fn global_basic_resource_snapshot_uses_only_the_configured_credential() {
    let cdn = cdn_fixture(vec![cdn_reply(SYNTHETIC_CATALOG_HASH.as_bytes().to_vec())]).await;
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")]).await;
    let mut cfg = global_snapshot_config(crate::region::Region::Hk, &cdn.url);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let (user, pass) = (
        format!("SIRIUS_RS_USER_{id}"),
        format!("SIRIUS_RS_PASS_{id}"),
    );
    std::env::set_var(&user, "fixture-user");
    std::env::set_var(&pass, "fixture-global-secret");
    cfg.cdn_credential_env = BTreeMap::from([(cdn.url.clone(), pass.clone())]);
    let snapshot_config = cfg.resource_snapshot.as_mut().unwrap();
    snapshot_config.cdn_authorization = crate::config::CdnAuthorization::Basic;
    snapshot_config.username_env = Some(user);
    let c = client(&game, cfg);
    let snapshot = c.refresh_resource_snapshot().await.unwrap();
    assert_eq!(snapshot.cdn_authorization, Some("basic"));
    assert_eq!(snapshot.credential_ref, pass);
    let text = serde_json::to_string(&snapshot).unwrap();
    assert!(!text.contains("fixture-global-secret") && !text.contains("fixture-user"));
    let seen = cdn.received.lock().unwrap();
    assert_eq!(
        seen[0].1["authorization"],
        format!(
            "Basic {}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                "fixture-user:fixture-global-secret"
            )
        )
    );
}

#[test]
fn resource_snapshot_authorization_is_explicit_and_jp_keeps_schema_2() {
    use crate::{config::CdnAuthorization, region::Region};
    let root = "https://l14-prod-sg-patch-sirius.bilibiligame.net/prod/en_fixture";
    let valid = global_snapshot_config(Region::En, root);
    assert!(valid.validate().is_ok());
    // none + a credential reference for the root is ambiguous.
    let mut cfg = valid.clone();
    cfg.cdn_credential_env = BTreeMap::from([(root.into(), "SIRIUS_X".into())]);
    assert!(cfg.validate().is_err());
    // basic needs username_env and a credential reference.
    cfg.resource_snapshot.as_mut().unwrap().cdn_authorization = CdnAuthorization::Basic;
    assert!(cfg.validate().is_err());
    cfg.resource_snapshot.as_mut().unwrap().username_env = Some("SIRIUS_U".into());
    assert!(cfg.validate().is_ok());
    cfg.cdn_credential_env.clear();
    assert!(cfg.validate().is_err());
    // none rejects username_env; TTL is bounded.
    let mut cfg = valid.clone();
    cfg.resource_snapshot.as_mut().unwrap().username_env = Some("SIRIUS_U".into());
    assert!(cfg.validate().is_err());
    for ttl in [0, 9, 301] {
        let mut cfg = valid.clone();
        cfg.resource_snapshot
            .as_mut()
            .unwrap()
            .catalog_hash_ttl_seconds = ttl;
        assert!(cfg.validate().is_err(), "{ttl}");
    }
    // JP keeps its x-asset-version snapshots; the Global section is refused there.
    let mut jp = config();
    jp.resource_snapshot = valid.resource_snapshot.clone();
    assert!(jp.validate().is_err());
    let parsed: crate::config::ResourceSnapshotConfig =
        yaml_serde::from_str("cdn_authorization: none\n").unwrap();
    assert_eq!(parsed.cdn_authorization, CdnAuthorization::None);
    assert_eq!(parsed.catalog_hash_ttl_seconds, 60);
    assert!(yaml_serde::from_str::<crate::config::ResourceSnapshotConfig>("layout: x\n").is_err());
}

#[tokio::test]
async fn jp_snapshot_stays_schema_2_without_layout_fields() {
    let f = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret")])
    .await;
    let c = client(&f, config());
    c.call(VERSION, json!({})).await.unwrap();
    let v = c.snapshot().await.unwrap();
    let snapshot = v["snapshot"].as_object().unwrap();
    assert_eq!(snapshot["schema_version"], 2);
    for field in [
        "catalog_layout",
        "catalog_url",
        "bundle_base_url",
        "cdn_authorization",
    ] {
        assert!(!snapshot.contains_key(field), "{field}");
    }
}

/// Global (HK/EN/KR) accounts: SDK identity files, lazy PlayerLogin, signals and redaction.
/// Only local mocks are used: an HTTP SDK mock and an h2c game mock per region.
mod global_accounts {
    use super::*;
    use crate::{
        accounts::AccountConfig,
        global_account::LoginConfig,
        global_sdk,
        region::Region,
        routes::{
            EVENT_RANKING, PLAYER_DATA, PLAYER_LOGIN, PROFILE, SERVER_LIST, VERSION as V, WHOAMI,
        },
    };
    use std::{
        collections::VecDeque,
        path::{Path, PathBuf},
        sync::atomic::{AtomicUsize, Ordering},
    };

    const UID: &str = "7318842196";
    const ACCESS_KEY: &str = "SECRETACCESSKEY-a1";
    const ID_TOKEN: &str = "SECRETIDTOKEN-b2";
    const REFRESHED_ID_TOKEN: &str = "SECRETIDTOKEN-refreshed";
    const UDID: &str = "SECRETUDID-c3";
    const UNITY_ID: &str = "5ec2e7a11d0000000000000000000abc";
    const APP_KEY: &str = "fixture-app-key";

    fn global_pool() -> &'static DescriptorPool {
        static POOL: std::sync::OnceLock<DescriptorPool> = std::sync::OnceLock::new();
        POOL.get_or_init(|| {
            crate::protocol::ProtocolBundle::load(
                &crate::config::default_global_protocol_directory(),
            )
            .unwrap()
            .pool
        })
    }
    fn gmsg(name: &str, value: Value) -> Vec<u8> {
        DynamicMessage::deserialize(global_pool().get_message_by_name(name).unwrap(), value)
            .unwrap()
            .encode_to_vec()
    }
    fn ok(bytes: Vec<u8>) -> Reply {
        let mut reply = Reply::version();
        reply.bytes = framed(bytes);
        reply
    }
    fn fail(status: u16, code: &str) -> Reply {
        let mut reply = Reply::version();
        reply.bytes.clear();
        reply
            .trailers
            .insert("grpc-status", status.to_string().parse().unwrap());
        reply
            .trailers
            .insert("grpc-message", "SECRET-upstream-message".parse().unwrap());
        if !code.is_empty() {
            reply
                .trailers
                .insert("x-sirius-error-code", code.parse().unwrap());
        }
        reply
    }

    /// A scripted Global game server for one region.
    struct Upstream {
        region: &'static str,
        logins: AtomicUsize,
        login_errors: Mutex<VecDeque<(u16, &'static str)>>,
        call_errors: Mutex<VecDeque<(u16, &'static str)>>,
    }
    impl Upstream {
        fn new(region: &'static str) -> Arc<Self> {
            Arc::new(Self {
                region,
                logins: AtomicUsize::new(0),
                login_errors: Mutex::new(VecDeque::new()),
                call_errors: Mutex::new(VecDeque::new()),
            })
        }
        fn player(&self) -> String {
            format!("PLAYERID-{}", self.region)
        }
        fn credential(&self, n: usize) -> String {
            format!("SECRETCRED-{}-{n}", self.region)
        }
        fn reply(&self, path: &str) -> Reply {
            match path {
                V => ok(gmsg(
                    "app.masterdata.VersionResponse",
                    json!({"version": format!("master-{}", self.region), "resourceVersion": "1.0.0.104"}),
                )),
                PLAYER_LOGIN => {
                    if let Some((status, code)) = self.login_errors.lock().unwrap().pop_front() {
                        return fail(status, code);
                    }
                    let n = self.logins.fetch_add(1, Ordering::SeqCst) + 1;
                    ok(gmsg(
                        "app.playerlogin.PlayerLoginResponse",
                        json!({"credential": {"id": self.player(), "credential": self.credential(n)},
                               "cpServerId": "16841", "cpServerName": "global server", "isNewUser": 1}),
                    ))
                }
                // Global production rejects Whoami; the proxy must never send it.
                WHOAMI => fail(7, ""),
                _ => {
                    if let Some((status, code)) = self.call_errors.lock().unwrap().pop_front() {
                        return fail(status, code);
                    }
                    match path {
                        PLAYER_DATA => ok(gmsg(
                            "app.player.GetPlayerDataResponse",
                            json!({"chatReportUsedToday": 3}),
                        )),
                        EVENT_RANKING => ok(gmsg(
                            "app.event.GetRankingListResponse",
                            json!({"ranking": [{"rank": 1, "point": 10}]}),
                        )),
                        PROFILE => ok(gmsg(
                            "app.friend.FindByProfileIDResponse",
                            json!({"playerProfile": {"id": "someone", "profileId": "9007199254740993"}}),
                        )),
                        SERVER_LIST => ok(gmsg(
                            "app.playerlogin.GetServerListResponse",
                            json!({"servers": [{"name": "EN Region", "areaID": "3"}]}),
                        )),
                        _ => fail(12, ""),
                    }
                }
            }
        }
    }
    async fn upstream(script: Arc<Upstream>) -> Fixture {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let received: ReceivedRequests = Arc::new(Mutex::new(Vec::new()));
        let seen = received.clone();
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let seen = seen.clone();
                let script = script.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                        let seen = seen.clone();
                        let script = script.clone();
                        async move {
                            let (parts, body) = request.into_parts();
                            let body = body.collect().await.unwrap().to_bytes();
                            let path = parts.uri.path().to_owned();
                            seen.lock()
                                .unwrap()
                                .push((path.clone(), parts.headers, body.to_vec()));
                            let reply = script.reply(&path);
                            let frames = vec![
                                Ok::<_, Infallible>(Frame::data(Bytes::from(reply.bytes))),
                                Ok(Frame::trailers(reply.trailers)),
                            ];
                            let response = Response::builder()
                                .status(200)
                                .header("content-type", "application/grpc+proto")
                                .body(StreamBody::new(stream::iter(frames)))
                                .unwrap();
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                });
            }
        });
        Fixture {
            url,
            received,
            task,
        }
    }
    fn paths(f: &Fixture) -> Vec<String> {
        f.received
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.0.clone())
            .collect()
    }
    fn count(f: &Fixture, path: &str) -> usize {
        paths(f).iter().filter(|p| *p == path).count()
    }

    /// Scripted SDK "code" answered with HTTP 502 instead of an envelope (SDK_PROTOCOL).
    const SDK_HTTP_ERROR: i64 = i64::MIN;
    /// Local OneSDK mock: verifies every signature and answers tourist/cache login.
    type SdkRequests = Arc<Mutex<Vec<(String, HeaderMap, BTreeMap<String, String>)>>>;
    struct SdkMock {
        url: String,
        requests: SdkRequests,
        codes: Arc<Mutex<VecDeque<i64>>>,
        /// Scripted `id_token`s of successful `cache.login` answers (default REFRESHED_ID_TOKEN).
        tokens: Arc<Mutex<VecDeque<String>>>,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for SdkMock {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl SdkMock {
        fn count(&self, path: &str) -> usize {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.0 == path)
                .count()
        }
    }
    async fn sdk_mock() -> SdkMock {
        let requests: SdkRequests = Arc::new(Mutex::new(Vec::new()));
        let codes = Arc::new(Mutex::new(VecDeque::new()));
        let tokens = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let (seen, scripted, scripted_tokens) = (requests.clone(), codes.clone(), tokens.clone());
        let app = axum::Router::new().fallback(
            move |uri: axum::http::Uri, headers: HeaderMap, body: Bytes| {
                let seen = seen.clone();
                let scripted = scripted.clone();
                let scripted_tokens = scripted_tokens.clone();
                async move {
                    let form = url::form_urlencoded::parse(&body)
                        .into_owned()
                        .collect::<Vec<(String, String)>>();
                    let map = form.iter().cloned().collect::<BTreeMap<_, _>>();
                    seen.lock()
                        .unwrap()
                        .push((uri.path().to_owned(), headers, map.clone()));
                    let unsigned = form
                        .iter()
                        .filter(|(k, _)| k != "sign")
                        .cloned()
                        .collect::<Vec<_>>();
                    let signed = map.get("sign") == Some(&global_sdk::sign(&unsigned, APP_KEY));
                    let code = scripted.lock().unwrap().pop_front().unwrap_or(0);
                    if code == SDK_HTTP_ERROR {
                        use axum::response::IntoResponse;
                        return axum::http::StatusCode::BAD_GATEWAY.into_response();
                    }
                    let body = if !signed {
                        json!({"code": -999, "message": "bad sign"})
                    } else if code != 0 {
                        json!({"code": code, "message": "scripted"})
                    } else if uri.path() == global_sdk::TOURIST_LOGIN {
                        json!({"code": 0, "data": {"uid": UID.parse::<u64>().unwrap(), "access_key": ACCESS_KEY,
                               "id_token": ID_TOKEN, "is_tourist": 1}})
                    } else {
                        let id_token = scripted_tokens
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or_else(|| REFRESHED_ID_TOKEN.into());
                        json!({"code": 0, "data": {"uid": map.get("uid").cloned().unwrap_or_default(),
                               "id_token": id_token}})
                    };
                    axum::response::IntoResponse::into_response(axum::Json(body))
                }
            },
        );
        let (url, task) = super::peer_http_server(app).await;
        SdkMock {
            url,
            requests,
            codes,
            tokens,
            task,
        }
    }

    fn device() -> Value {
        json!({"udid": UDID, "model": "SM-FIXTURE", "pf_ver": "12", "dp": "1080*1920", "net": "4",
               "operators": "5", "adid": "", "lang": "en", "time_zone": "UTC", "isRoot": "0",
               "unity_device_model": "Fixture SM-FIXTURE",
               "unity_operating_system": "Android OS 12 / API-32 (FIXTURE)",
               "unity_device_id": UNITY_ID})
    }
    fn write_private(path: &Path, value: &Value) {
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    fn identity_file(dir: &Path, players: Value) -> PathBuf {
        let path = dir.join(format!("identity-{}.json", uuid::Uuid::new_v4().simple()));
        write_private(
            &path,
            &json!({"schema": 1, "sdk": {"uid": UID, "access_key": ACCESS_KEY, "id_token": ID_TOKEN},
                    "device": device(), "players": players}),
        );
        path
    }
    fn app_key_env() -> String {
        let name = format!("SIRIUS_TEST_SDK_KEY_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&name, APP_KEY);
        name
    }
    fn login_config(sdk: &SdkMock) -> LoginConfig {
        LoginConfig {
            sdk_origin: sdk.url.clone(),
            sdk_app_key_env: app_key_env(),
            login_min_interval_seconds: 0,
            ..LoginConfig::default()
        }
    }
    fn global_config(region: Region, f: &Fixture, sdk: &SdkMock, identity: &Path) -> Config {
        let mut cfg = super::regional_config(region);
        cfg.endpoint = f.url.clone();
        cfg.cdn_credential_env = BTreeMap::new();
        cfg.accounts.push(AccountConfig {
            name: format!("{}-guest", region.name()),
            player_id_env: None,
            credential_env: None,
            credentials_file: None,
            global_identity_file: Some(identity.to_path_buf()),
        });
        cfg.global_login = Some(login_config(sdk));
        cfg
    }
    struct Env {
        _dir: tempfile::TempDir,
        sdk: SdkMock,
        script: Arc<Upstream>,
        f: Fixture,
        cfg: Config,
    }
    async fn env(region: Region) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let sdk = sdk_mock().await;
        let script = Upstream::new(region.name());
        let f = upstream(script.clone()).await;
        let identity = identity_file(dir.path(), json!({}));
        let cfg = global_config(region, &f, &sdk, &identity);
        Env {
            _dir: dir,
            sdk,
            script,
            f,
            cfg,
        }
    }
    fn x_headers(headers: &HeaderMap) -> std::collections::BTreeSet<String> {
        headers
            .keys()
            .map(|k| k.as_str().to_owned())
            .filter(|k| k.starts_with("x-"))
            .collect()
    }
    fn status(c: &GameClient) -> Value {
        c.account_status().unwrap()["accounts"][0].clone()
    }

    #[test]
    fn sdk_signing_and_form_encoding_match_python_vectors() {
        // Generated by global_guest.py `sign`/`prepare` with synthetic inputs and key.
        type Vector<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a str);
        let vectors: [Vector; 3] = [
            (
                &[("z", "中文 +%"), ("a", "A"), ("item_name", "ignore")],
                "test",
                "6297f541372af375e5bd121d5379ea2f",
            ),
            (
                &[
                    ("b", "2"),
                    ("B", "1"),
                    ("_", "u"),
                    ("ä", "x"),
                    ("Item_Desc", "skip"),
                    ("timestamp", "123"),
                ],
                "synthetic-secret",
                "17a23f23ac7b2b8f0768f3a79a13436f",
            ),
            (
                &[("\u{1F600}", "emoji"), ("\u{FF01}", "fw"), ("z", "")],
                "k",
                "6fb84d06e7355fd7ec2a9c2a3a3159f0",
            ),
        ];
        for (parameters, key, expected) in vectors {
            let parameters = parameters
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>();
            assert_eq!(global_sdk::sign(&parameters, key), expected);
        }
        let device: global_sdk::Device = serde_json::from_value(json!({
            "udid": "fixture-udid-0001", "model": "Model + 1%", "pf_ver": "12", "dp": "3840*2160",
            "net": "4", "operators": "5", "adid": "", "lang": "en", "time_zone": "Asia/Hong_Kong",
            "isRoot": "0", "unity_device_model": "m", "unity_operating_system": "o",
            "unity_device_id": "i"}))
        .unwrap();
        let common = "game_id=17703&server_id=16841&merchant_id=1045&app_ver=1.0.1&sdk_ver=4.2.12&channel_id=100&platform=google&platform_type=3&sdk_log_type=1&ad_ext=&web_code=6&udid=fixture-udid-0001&model=Model+%2B+1%25&pf_ver=12&dp=3840%2A2160&net=4&operators=5&adid=&lang=en&time_zone=Asia%2FHong_Kong&isRoot=0&timestamp=1700000000123";
        assert_eq!(
            global_sdk::form_encode(&global_sdk::prepare(
                &device,
                "1.0.1",
                "synthetic-secret",
                1_700_000_000_123,
                None
            )),
            format!("{common}&sign=e9c703bd07fdfdd0bc3c7f025a028f25")
        );
        let cached = global_sdk::SdkAccount {
            uid: "4242".into(),
            access_key: "ak~x y*z".into(),
            id_token: String::new(),
            mid: None,
        };
        assert_eq!(
            global_sdk::form_encode(&global_sdk::prepare(
                &device,
                "1.0.1",
                "synthetic-secret",
                1_700_000_000_123,
                Some(&cached)
            )),
            format!(
                "{common}&access_key=ak~x+y%2Az&uid=4242&sign=515fcbfb0f68cb9be8b5a6cda3e0c176"
            )
        );
    }

    #[test]
    fn player_login_wire_format_matches_verified_probe_bytes() {
        let bundle = crate::protocol::ProtocolBundle::load(
            &crate::config::default_global_protocol_directory(),
        )
        .unwrap();
        assert_eq!(bundle.status.codec, "native");
        let sdk = global_sdk::SdkAccount {
            uid: "4242".into(),
            access_key: "ak~x y*z".into(),
            id_token: "idt".into(),
            mid: None,
        };
        let device: global_sdk::Device = serde_json::from_value(json!({
            "udid": "u", "model": "m", "pf_ver": "12", "dp": "1*1", "net": "4", "lang": "en",
            "time_zone": "UTC", "isRoot": "0", "unity_device_model": "Samsung SM-S9180",
            "unity_operating_system": "Android OS 12 / API-32 (W528JS/224)",
            "unity_device_id": "0123456789abcdef0123456789abcdef"}))
        .unwrap();
        let request = crate::global_account::login_request(&sdk, &device, "1.0.1");
        // global_login_probe.py encode_message(LOGIN_REQ_SCHEMA, ...) for the same values:
        // platform 0 and uuid.adId "" are omitted, area 6, channel 2001, brand 5.
        let expected = "0a04343234321208616b7e7820792a7a221053616d73756e6720534d2d53393138302a23416e64726f6964204f53203132202f204150492d33322028573532384a532f323234293205312e302e313a22122030313233343536373839616263646566303132333435363738396162636465664213636f6d2e62696c6962696c692e73697269757350d10f580560066a03696474";
        let encoded = bundle.encode(PLAYER_LOGIN, request).unwrap();
        let hex = encoded
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(hex, expected);
        let hex =
            "0a0f0a057069642d311206637265642d31120531363834311a0d676c6f62616c207365727665722001";
        let response = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let session =
            crate::global_account::parse_login(&bundle.decode(PLAYER_LOGIN, &response).unwrap())
                .unwrap();
        assert_eq!(
            (session.player_id.as_str(), session.credential.as_str()),
            ("pid-1", "cred-1")
        );
        assert!(session.is_new_user);
        assert_eq!(session.cp_server_name, "global server");
        // The Global bundle has no Whoami RPC at all.
        assert!(crate::protocol::method(&bundle.pool, WHOAMI).is_err());
    }

    #[test]
    fn sdk_envelopes_stop_on_captcha_refusal_and_identity_change() {
        use global_sdk::{interpret, SdkError};
        let tourist = interpret(
            &json!({"code":0,"data":{"uid":42,"access_key":"k","id_token":"t","mid":7}}),
            None,
        )
        .unwrap();
        assert_eq!(
            (tourist.uid.as_str(), tourist.mid.as_deref()),
            ("42", Some("7"))
        );
        let cached = interpret(&json!({"code":0,"data":{"uid":"42"}}), Some(&tourist)).unwrap();
        assert_eq!(
            (cached.access_key.as_str(), cached.id_token.as_str()),
            ("k", "t")
        );
        let refreshed = interpret(
            &json!({"code":0,"data":{"uid":"42","access_key":"other","id_token":"t2"}}),
            Some(&tourist),
        )
        .unwrap();
        // CacheLoginActivity restores the original access key.
        assert_eq!(
            (refreshed.access_key.as_str(), refreshed.id_token.as_str()),
            ("k", "t2")
        );
        for (body, error) in [
            (json!({"code":200007,"data":{}}), SdkError::Captcha),
            (json!({"code":500002}), SdkError::Refused(500002)),
            (json!({"code":"0","data":{"uid":"42"}}), SdkError::Protocol),
            (json!({"code":0.0,"data":{"uid":"42"}}), SdkError::Protocol),
            (json!({"code":0,"data":{"uid":"43"}}), SdkError::Identity),
            (json!({"code":0,"data":{}}), SdkError::Identity),
        ] {
            assert_eq!(interpret(&body, Some(&tourist)).err(), Some(error));
        }
        assert_eq!(
            interpret(&json!({"code":0,"data":{"uid":"1"}}), None).err(),
            Some(SdkError::Identity)
        );
        for origin in [
            "https://l11-sdk-login-intl.biligame.net",
            "https://l12-sdk-login-intl.biligame.net",
            "https://l13-sdk-login-intl.biligame.net",
        ] {
            assert!(global_sdk::origin_allowed(origin));
        }
        for origin in [
            "http://l11-sdk-login-intl.biligame.net",
            "https://l14-sdk-login-intl.biligame.net",
            "https://l11-sdk-login-intl.biligame.net/",
            "https://example.com",
        ] {
            assert!(!global_sdk::origin_allowed(origin));
        }
    }

    #[tokio::test]
    async fn sdk_client_never_follows_redirects_or_reads_unbounded_bodies() {
        let app = axum::Router::new()
            .route(
                global_sdk::TOURIST_LOGIN,
                axum::routing::post(|| async {
                    axum::response::Redirect::temporary("https://example.com/")
                }),
            )
            .route(
                global_sdk::CACHE_LOGIN,
                axum::routing::post(|| async { "x".repeat(1024 * 1024 + 1) }),
            );
        let (url, task) = super::peer_http_server(app).await;
        let client =
            global_sdk::SdkClient::new(&url, APP_KEY.into(), "1.0.3", Duration::from_secs(5), None)
                .unwrap();
        let device: global_sdk::Device = serde_json::from_value(device()).unwrap();
        assert_eq!(
            client.tourist_login(&device).await.err(),
            Some(global_sdk::SdkError::Protocol)
        );
        let account = global_sdk::SdkAccount {
            uid: UID.into(),
            access_key: ACCESS_KEY.into(),
            id_token: String::new(),
            mid: None,
        };
        assert_eq!(
            client.cache_login(&device, &account).await.err(),
            Some(global_sdk::SdkError::Protocol)
        );
        assert!(global_sdk::SdkClient::new(
            "https://example.com",
            "k".into(),
            "1.0.3",
            Duration::from_secs(5),
            None
        )
        .is_err());
        // The SDK app_ver is the client version and must be a version.
        assert!(global_sdk::SdkClient::new(
            global_sdk::DEFAULT_SDK_ORIGIN,
            "k".into(),
            "latest",
            Duration::from_secs(5),
            None
        )
        .is_err());
        task.abort();
    }

    #[tokio::test]
    async fn bootstrap_plans_offline_and_creates_exactly_one_guest_with_the_flag() {
        use crate::global_account::{bootstrap, BootstrapOptions};
        let sdk = sdk_mock().await;
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let device_file = dir.path().join("device.json");
        write_private(&device_file, &device());
        let identity = dir.path().join("guest.json");
        let mut options = BootstrapOptions {
            device_file: device_file.clone(),
            identity_file: identity.clone(),
            sdk_origin: sdk.url.clone(),
            app_key_env: app_key_env(),
            client_version: "1.0.3".into(),
            create_sdk_guest: false,
        };
        let plan = bootstrap(&options).await.unwrap();
        assert_eq!(plan["network_requests"], 0);
        assert!(sdk.requests.lock().unwrap().is_empty());
        assert!(!identity.exists());
        options.create_sdk_guest = true;
        // An invalid client version fails before anything is sent or marked.
        options.client_version = "latest".into();
        assert!(bootstrap(&options).await.is_err());
        assert!(sdk.requests.lock().unwrap().is_empty());
        assert!(!crate::global_account::attempt_marker(&identity).exists());
        options.client_version = "1.0.3".into();
        let created = bootstrap(&options).await.unwrap();
        assert_eq!(created["sdk_guest_created"], true);
        assert!(!created.to_string().contains(ACCESS_KEY));
        assert_eq!(sdk.count(global_sdk::TOURIST_LOGIN), 1);
        {
            let requests = sdk.requests.lock().unwrap();
            let (_, headers, form) = &requests[0];
            assert_eq!(headers["user-agent"], "Mozilla/5.0 BSGameSDK");
            assert!(!headers.contains_key("accept-encoding"));
            assert_eq!(headers["api-version"], "1");
            assert_eq!(headers["one-sdk-ver"], "1.25.0");
            assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
            assert_eq!(form["channel_id"], "100");
            assert_eq!(form["platform"], "google");
            assert_eq!(form["app_ver"], "1.0.3");
            assert_eq!(form["udid"], UDID);
            assert!(!form.contains_key("access_key"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&identity).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let loaded = crate::global_account::Identity::load(&identity).unwrap();
        assert_eq!(
            (loaded.sdk.uid.as_str(), loaded.sdk.access_key.as_str()),
            (UID, ACCESS_KEY)
        );
        assert_eq!(loaded.sdk.id_token, ID_TOKEN);
        // Never repeated: the identity and attempt marker block a second run before any request.
        assert!(bootstrap(&options).await.is_err());
        std::fs::remove_file(&identity).unwrap();
        assert!(bootstrap(&options).await.is_err());
        assert_eq!(sdk.requests.lock().unwrap().len(), 1);
        // A CAPTCHA stops without an identity file; the marker keeps the attempt visible.
        let other = dir.path().join("second.json");
        options.identity_file = other.clone();
        sdk.codes
            .lock()
            .unwrap()
            .push_back(global_sdk::CAPTCHA_CODE);
        let error = bootstrap(&options).await.unwrap_err();
        assert!(error.contains("CAPTCHA"));
        assert!(!other.exists());
        assert!(dir.path().join("second.json.attempt.json").exists());
        assert_eq!(sdk.requests.lock().unwrap().len(), 2);
        // Official origins only.
        options.identity_file = dir.path().join("third.json");
        options.sdk_origin = "https://example.com".into();
        assert!(bootstrap(&options).await.is_err());
        assert_eq!(sdk.requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn verify_performs_one_cache_login_and_one_player_login() {
        let e = env(Region::En).await;
        let c = GameClient::for_test(e.cfg.clone());
        let summary = c.verify_global_account("en-guest", false).await.unwrap();
        assert_eq!(summary["player_login"], "ok");
        assert_eq!(summary["sdk_cache_login"], "ok");
        assert_eq!(summary["new_player"], true);
        assert_eq!(summary["cp_server_name"], "global server");
        assert_eq!(summary["player_pin"], "unset");
        assert!(summary.get("player_id").is_none());
        let text = summary.to_string();
        for secret in [
            UID,
            ACCESS_KEY,
            ID_TOKEN,
            "SECRETCRED",
            "PLAYERID",
            UDID,
            UNITY_ID,
        ] {
            assert!(!text.contains(secret), "{secret}");
        }
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert_eq!(e.sdk.count(global_sdk::TOURIST_LOGIN), 0);
        assert_eq!(paths(&e.f), [PLAYER_LOGIN]);
        let shown = GameClient::for_test(e.cfg.clone())
            .verify_global_account("en-guest", true)
            .await
            .unwrap();
        assert_eq!(shown["player_id"], "PLAYERID-en");
        assert!(matches!(
            c.verify_global_account("missing", false).await,
            Err(AppError::NotFound)
        ));
        let jp = GameClient::for_test(config());
        assert!(matches!(
            jp.verify_global_account("x", false).await,
            Err(AppError::UnsupportedRegionOperation)
        ));
    }

    #[tokio::test]
    async fn lazy_login_happens_once_for_concurrent_calls_with_verified_headers() {
        let e = env(Region::Hk).await;
        let c = GameClient::for_test(e.cfg.clone());
        assert_eq!(status(&c)["session_state"], "none");
        // No login before the first authenticated request.
        assert!(e.f.received.lock().unwrap().is_empty());
        let calls = (0..10)
            .map(|_| {
                let c = c.clone();
                tokio::spawn(async move { c.call(PLAYER_DATA, json!({})).await })
            })
            .collect::<Vec<_>>();
        for call in calls {
            assert_eq!(call.await.unwrap().unwrap()["chatReportUsedToday"], 3);
        }
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
        assert_eq!(count(&e.f, V), 1);
        assert_eq!(count(&e.f, PLAYER_DATA), 10);
        assert_eq!(count(&e.f, WHOAMI), 0);
        let received = e.f.received.lock().unwrap();
        let login = received.iter().find(|r| r.0 == PLAYER_LOGIN).unwrap();
        // PlayerLogin: exactly the client's login headers, no player or version headers.
        assert_eq!(
            x_headers(&login.1),
            [
                "x-client-version",
                "x-platform",
                "x-player-bid",
                "x-request-id"
            ]
            .map(String::from)
            .into()
        );
        assert_eq!(login.1["x-player-bid"], UID);
        assert_eq!(login.1["x-platform"], "android");
        assert_eq!(login.1["x-client-version"], "1.0.1");
        // The SDK app_ver follows the configured client version.
        {
            let requests = e.sdk.requests.lock().unwrap();
            let cache = requests
                .iter()
                .find(|r| r.0 == global_sdk::CACHE_LOGIN)
                .unwrap();
            assert_eq!(cache.2["app_ver"], "1.0.1");
        }
        let request = DynamicMessage::decode(
            global_pool()
                .get_message_by_name("app.playerlogin.PlayerLoginRequest")
                .unwrap(),
            &login.2[5..],
        )
        .unwrap();
        let request = serde_json::to_value(request).unwrap();
        assert_eq!(
            request,
            json!({"sdkUid": UID, "sdkAccessToken": ACCESS_KEY, "deviceModel": "Fixture SM-FIXTURE",
                   "operatingSystem": "Android OS 12 / API-32 (FIXTURE)", "clientVersion": "1.0.1",
                   "uuid": {"identifier": UNITY_ID}, "clientPackage": "com.bilibili.sirius",
                   "globalChannelId": 2001, "brandId": 5, "areaId": 6, "idToken": REFRESHED_ID_TOKEN})
        );
        // Authenticated reads: the header set verified live for GetPlayerData.
        for data in received.iter().filter(|r| r.0 == PLAYER_DATA) {
            assert_eq!(
                x_headers(&data.1),
                [
                    "x-client-version",
                    "x-master-version",
                    "x-platform",
                    "x-player-bid",
                    "x-player-credential",
                    "x-player-id",
                    "x-request-id",
                    "x-resource-version",
                ]
                .map(String::from)
                .into()
            );
            assert_eq!(data.1["x-player-bid"], UID);
            assert_eq!(data.1["x-player-id"], "PLAYERID-hk");
            assert_eq!(data.1["x-player-credential"], "SECRETCRED-hk-1");
            assert_eq!(data.1["x-master-version"], "master-hk");
            assert_eq!(data.1["x-resource-version"], "1.0.0.104");
            assert_eq!(data.1["x-platform"], "android");
        }
        // Anonymous Global calls still carry no account headers.
        let version = received.iter().find(|r| r.0 == V).unwrap();
        assert!(!version.1.contains_key("x-player-bid"));
        assert!(!version.1.contains_key("x-player-credential"));
        drop(received);
        let s = status(&c);
        assert_eq!(s["session_state"], "active");
        assert_eq!(s["logins_24h"], 1);
        assert!(s["last_login_at"].is_string());
    }

    #[tokio::test]
    async fn token_signals_relogin_without_replay_and_repeated_failure_disables() {
        let e = env(Region::En).await;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::Grpc(16))
        ));
        // The failed logical request is not replayed.
        assert_eq!(count(&e.f, PLAYER_DATA), 2);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
        let s = status(&c);
        assert_eq!(s["session_state"], "relogin_pending");
        assert_eq!(s["last_error_code"], "TOKEN_ILLEGAL");
        assert_eq!(s["disabled"], false);
        // TOKEN_*: the next request revalidates the SDK identity, then logs in again.
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
        let last = e.f.received.lock().unwrap().last().unwrap().1.clone();
        assert_eq!(last["x-player-credential"], "SECRETCRED-en-2");
        assert_eq!(status(&c)["session_state"], "active");
        assert!(status(&c).get("last_error_code").is_none());
        // PLAYER_NOT_*: a new PlayerLogin without another SDK request.
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((5, "PLAYER_NOT_FOUND"));
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 3);
        // gRPC 16 without an application code is a token failure too; failing again right
        // after the fresh login disables the account for an operator.
        e.script
            .call_errors
            .lock()
            .unwrap()
            .extend([(16, ""), (16, "TOKEN_MISSING")]);
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(count(&e.f, PLAYER_LOGIN), 4);
        assert_eq!(status(&c)["disabled"], true);
        let before = e.f.received.lock().unwrap().len();
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        assert_eq!(e.f.received.lock().unwrap().len(), before);
        assert_eq!(count(&e.f, WHOAMI), 0);
    }

    #[tokio::test]
    async fn looked_up_player_not_found_keeps_the_session_and_answers_not_found() {
        let e = env(Region::Hk).await;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        // Live 2026-09-27: another region's (or an unknown) profile ID answers gRPC 2 with
        // PLAYER_NOT_FOUND about the target. Repeating it must not disable the account.
        for _ in 0..3 {
            e.script
                .call_errors
                .lock()
                .unwrap()
                .push_back((2, "PLAYER_NOT_FOUND"));
            assert!(matches!(
                c.public_call(crate::peer::Operation::Profile {
                    profile_id: 99999999999
                })
                .await,
                Err(AppError::NotFound)
            ));
        }
        let s = status(&c);
        assert_eq!(s["session_state"], "active");
        assert_eq!(s["disabled"], false);
        assert!(s.get("last_error_code").is_none());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
        let last = e.f.received.lock().unwrap().last().unwrap().1.clone();
        assert_eq!(last["x-player-credential"], "SECRETCRED-hk-1");
        // Other codes on a lookup still describe the account's own session.
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(matches!(
            c.public_call(crate::peer::Operation::Profile {
                profile_id: 99999999999
            })
            .await,
            Err(AppError::Grpc(16))
        ));
        assert_eq!(status(&c)["session_state"], "relogin_pending");
    }

    #[tokio::test]
    async fn maintenance_during_player_login_is_maintenance_not_an_account_failure() {
        let e = env(Region::En).await;
        e.script
            .login_errors
            .lock()
            .unwrap()
            .push_back((2, "UNDER_MAINTENANCE"));
        let c = GameClient::for_test(e.cfg.clone());
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::Maintenance(2))
        ));
        let s = status(&c);
        assert_eq!(s["disabled"], false);
        assert_ne!(s["session_state"], "cooling");
        // Across peers it stays a game outcome, not a node fault.
        let failure: crate::peer::Failure = AppError::Maintenance(2).into();
        assert!(matches!(
            failure,
            crate::peer::Failure::Game { grpc_status: 2 }
        ));
        c.call(PLAYER_DATA, json!({})).await.unwrap();
    }

    #[tokio::test]
    async fn ban_disables_and_login_queue_cools_down_without_polling() {
        for (errors, calls, expected) in [
            (vec![(7, "BAN_ACCOUNT")], vec![], "disabled"),
            (vec![], vec![(7, "BAN_BILLING")], "disabled"),
            (vec![(8, "AEGIS_QUEUE")], vec![], "cooling"),
            (vec![(14, "AEGIS_SERVER_FULL")], vec![], "cooling"),
        ] {
            let e = env(Region::Kr).await;
            e.script.login_errors.lock().unwrap().extend(errors.clone());
            e.script.call_errors.lock().unwrap().extend(calls.clone());
            let c = GameClient::for_test(e.cfg.clone());
            assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
            let s = status(&c);
            assert_eq!(s["session_state"], expected, "{errors:?} {calls:?}");
            assert_eq!(
                s["last_error_code"],
                errors.iter().chain(&calls).next().unwrap().1
            );
            if expected == "cooling" {
                let remaining = s["cooldown_remaining_seconds"].as_u64().unwrap();
                assert!((890..=900).contains(&remaining), "{remaining}");
            } else {
                assert_eq!(s["disabled"], true);
            }
            let before = e.f.received.lock().unwrap().len();
            let sdk_before = e.sdk.requests.lock().unwrap().len();
            assert!(matches!(
                c.call(PLAYER_DATA, json!({})).await,
                Err(AppError::AccountUnavailable)
            ));
            assert_eq!(e.f.received.lock().unwrap().len(), before);
            assert_eq!(e.sdk.requests.lock().unwrap().len(), sdk_before);
        }
    }

    #[tokio::test]
    async fn sdk_failures_stop_logins_and_captcha_needs_an_operator() {
        let e = env(Region::En).await;
        e.sdk
            .codes
            .lock()
            .unwrap()
            .push_back(global_sdk::CAPTCHA_CODE);
        let c = GameClient::for_test(e.cfg.clone());
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        let s = status(&c);
        assert_eq!(s["disabled"], true);
        assert_eq!(s["last_error_code"], "SDK_CAPTCHA");
        // No PlayerLogin (or Version) after an SDK refusal, and no SDK retry.
        assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
        assert_eq!(e.sdk.requests.lock().unwrap().len(), 1);
        // A CAPTCHA is a refusal of the identity: a reload does not retry it before
        // sdk_refusal_retry_seconds; a restart without a state directory does.
        assert_eq!(s["sdk_session"], "refused");
        c.reload_accounts().await.unwrap();
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(status(&c)["last_error_code"], "SDK_CAPTCHA");
        assert!(status(&c).get("last_sdk_code").is_none());
        assert_eq!(e.sdk.requests.lock().unwrap().len(), 1);
        let restarted = GameClient::for_test(e.cfg.clone());
        restarted.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert!(status(&restarted).get("last_sdk_code").is_none());
    }

    #[tokio::test]
    async fn sdk_refusal_reports_the_numeric_sdk_code_for_the_operator() {
        let e = env(Region::En).await;
        e.sdk.codes.lock().unwrap().push_back(500_001);
        let c = GameClient::for_test(e.cfg.clone());
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        let s = status(&c);
        assert_eq!(s["disabled"], true);
        assert_eq!(s["last_error_code"], "SDK_REFUSED");
        assert_eq!(s["last_sdk_code"], 500_001);
        assert_eq!(s["sdk_session"], "refused");
        // A reload does not retry a refused identity before sdk_refusal_retry_seconds.
        c.reload_accounts().await.unwrap();
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert_eq!(status(&c)["last_sdk_code"], 500_001);
        // A replaced identity file (new access key) starts a new SDK session.
        let path = e.cfg.accounts[0].global_identity_file.clone().unwrap();
        let mut identity: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        identity["sdk"]["access_key"] = json!("SECRETACCESSKEY-new");
        write_private(&path, &identity);
        c.reload_accounts().await.unwrap();
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert!(status(&c).get("last_sdk_code").is_none());
    }

    #[tokio::test]
    async fn sdk_transient_failures_open_the_sdk_path_and_never_cool_the_account() {
        let e = env(Region::En).await;
        e.sdk
            .codes
            .lock()
            .unwrap()
            .extend([SDK_HTTP_ERROR, SDK_HTTP_ERROR]);
        let c = GameClient::for_test(e.cfg.clone());
        let sdk_path = |c: &GameClient| c.account_status().unwrap()["sdk_path"].clone();
        assert_eq!(sdk_path(&c)["state"], "closed");
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        let s = status(&c);
        assert_eq!(s["consecutive_failures"], 0);
        assert_eq!(s["cooldown_remaining_seconds"], 0);
        assert_eq!(s["disabled"], false);
        assert_eq!(s["last_error_code"], "SDK_PROTOCOL");
        assert_eq!(sdk_path(&c)["failures"], 1);
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(sdk_path(&c)["state"], "open");
        assert_eq!(status(&c)["consecutive_failures"], 0);
        // An open SDK path refuses before the SDK request and spends no login.
        let sdk_requests = e.sdk.requests.lock().unwrap().len();
        assert_eq!(status(&c)["logins_24h"], 2);
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::UpstreamUnavailable)
        ));
        assert_eq!(e.sdk.requests.lock().unwrap().len(), sdk_requests);
        assert_eq!(status(&c)["logins_24h"], 2);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
        // The game path is untouched; a successful probe closes the SDK path.
        assert_eq!(c.account_status().unwrap()["path"]["state"], "closed");
        c.test_path(true).expire_for_test();
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(sdk_path(&c)["state"], "closed");
        assert_eq!(status(&c)["session_state"], "active");
    }

    #[tokio::test]
    async fn open_game_path_refuses_global_calls_before_any_login() {
        let e = env(Region::Hk).await;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(V, json!({})).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .extend([(14, ""), (14, "")]);
        for _ in 0..2 {
            assert!(matches!(
                c.call(SERVER_LIST, json!({})).await,
                Err(AppError::Grpc(14))
            ));
        }
        assert_eq!(c.account_status().unwrap()["path"]["state"], "open");
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::UpstreamUnavailable)
        ));
        assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
        assert!(e.sdk.requests.lock().unwrap().is_empty());
        let s = status(&c);
        assert_eq!(s["logins_24h"], 0);
        assert_eq!(s["consecutive_failures"], 0);
        assert_eq!(s["session_state"], "none");
    }

    #[tokio::test]
    async fn concurrent_device_and_login_rate_limits_defer_logins() {
        // CONCURRENT_DEVICE invalidates and cools down; reaching the limit disables.
        let mut e = env(Region::Hk).await;
        e.cfg.global_login.as_mut().unwrap().concurrent_device_limit = 2;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "CONCURRENT_DEVICE"));
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        let s = status(&c);
        assert_eq!(s["session_state"], "cooling");
        assert_eq!(s["disabled"], false);
        assert!(s["cooldown_remaining_seconds"].as_u64().unwrap() > 0);
        let mut limited = e.cfg.clone();
        limited
            .global_login
            .as_mut()
            .unwrap()
            .concurrent_device_limit = 1;
        let c = GameClient::for_test(limited);
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "CONCURRENT_DEVICE"));
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(status(&c)["disabled"], true);

        // Minimum login interval: a re-login inside the interval is deferred, not sent.
        e.cfg
            .global_login
            .as_mut()
            .unwrap()
            .login_min_interval_seconds = 3600;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        let logins = count(&e.f, PLAYER_LOGIN);
        let sdk_requests = e.sdk.requests.lock().unwrap().len();
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        assert_eq!(count(&e.f, PLAYER_LOGIN), logins);
        assert_eq!(e.sdk.requests.lock().unwrap().len(), sdk_requests);
        let s = status(&c);
        assert_eq!(s["session_state"], "cooling");
        assert!(s["cooldown_remaining_seconds"].as_u64().unwrap() > 3500);
        // Reload re-enables accounts but keeps the login history, so it cannot bypass limits.
        c.reload_accounts().await.unwrap();
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        assert_eq!(count(&e.f, PLAYER_LOGIN), logins);

        // Daily cap.
        e.cfg
            .global_login
            .as_mut()
            .unwrap()
            .login_min_interval_seconds = 0;
        e.cfg.global_login.as_mut().unwrap().max_logins_per_day = 1;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        let logins = count(&e.f, PLAYER_LOGIN);
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        assert_eq!(count(&e.f, PLAYER_LOGIN), logins);
        let s = status(&c);
        assert_eq!(s["logins_24h"], 1);
        assert!(s["cooldown_remaining_seconds"].as_u64().unwrap() > 86_000);
    }

    #[tokio::test]
    async fn account_identity_comes_from_player_login_and_whoami_is_never_sent() {
        let mut e = env(Region::Kr).await;
        let dir = tempfile::tempdir().unwrap();
        let pinned = identity_file(
            dir.path(),
            json!({"kr": {"expected_player_id": "PLAYERID-kr"}}),
        );
        e.cfg.accounts[0].global_identity_file = Some(pinned);
        let c = GameClient::for_test(e.cfg.clone());
        let app = api::router(c.clone(), "api".into(), "internal".into());
        for path in [
            "/internal/v1/accounts/kr-guest/identity",
            "/internal/v1/account",
            "/internal/v1/accounts/kr-guest/player-data",
            "/internal/v1/account/player-data",
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::get(path)
                        .header("authorization", "Bearer internal")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let value = body(response).await;
            if path.ends_with("identity") || path.ends_with("account") {
                assert_eq!(value, json!({"playerId": "PLAYERID-kr"}));
            }
        }
        assert_eq!(count(&e.f, WHOAMI), 0);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
        assert_eq!(count(&e.f, PLAYER_DATA), 2);
        // A pinned identity that logs into another player disables the account.
        let dir = tempfile::tempdir().unwrap();
        e.cfg.accounts[0].global_identity_file = Some(identity_file(
            dir.path(),
            json!({"kr": {"expected_player_id": "someone-else"}}),
        ));
        let c = GameClient::for_test(e.cfg.clone());
        assert!(matches!(
            c.call(WHOAMI, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        assert_eq!(status(&c)["last_error_code"], "PLAYER_MISMATCH");
        assert_eq!(status(&c)["disabled"], true);
        assert_eq!(count(&e.f, WHOAMI), 0);
    }

    #[tokio::test]
    async fn public_global_operations_use_the_verified_routes() {
        let e = env(Region::En).await;
        let c = GameClient::for_test(e.cfg.clone());
        let app = api::router(c.clone(), "api".into(), "internal".into());
        let get = |path: &'static str| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::get(path)
                            .header("authorization", "Bearer api")
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                (response.status(), body(response).await)
            }
        };
        let (code, value) = get("/api/v1/players/by-profile-id/9007199254740993").await;
        assert_eq!(code, 200);
        assert_eq!(value["playerProfile"]["profileId"], "9007199254740993");
        let (code, value) = get("/api/v1/events/12/rankings?ranks=1").await;
        assert_eq!(code, 200);
        assert_eq!(value["ranking"][0]["point"], 10);
        let (code, value) = get("/api/v1/servers").await;
        assert_eq!(code, 200);
        // The descriptor's `areaID` keeps its public `areaId` key.
        assert_eq!(
            value,
            json!({"servers": [{"name": "EN Region", "areaId": "3"}]})
        );
        let (_, value) = get("/api/v1/system").await;
        let routes = value["supported_rpcs"].as_array().unwrap();
        assert!(routes.contains(&json!(PROFILE)) && routes.contains(&json!(PLAYER_DATA)));
        assert!(!routes.contains(&json!(WHOAMI)) && !routes.contains(&json!(PLAYER_LOGIN)));
        let (_, value) = get("/api/v1/regions").await;
        let en = value["regions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["region"] == "en")
            .unwrap()
            .clone();
        assert_eq!(en["capability"], "global_proxy");
        for (operation, expected) in [
            ("version", "live_verified"),
            ("servers", "live_verified"),
            ("account_login", "live_verified"),
            ("player_data", "live_verified"),
            ("account_identity", "implemented_unverified"),
            ("profile", "live_verified"),
            ("event_ranking", "implemented_unverified"),
            ("event_deck", "implemented_unverified"),
            ("music_ranking", "live_verified"),
            ("challenge_ranking", "implemented_unverified"),
            ("announcements", "live_verified"),
        ] {
            assert_eq!(en["operations"][operation], expected, "{operation}");
        }
        let cn = value["regions"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(cn["capability"], "reserved");
        assert_eq!(cn["operations"]["profile"], "reserved");
        assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
        assert_eq!(count(&e.f, WHOAMI), 0);
        // Profile and ranking requests carry the Global account headers.
        let received = e.f.received.lock().unwrap();
        let profile = received.iter().find(|r| r.0 == PROFILE).unwrap();
        assert_eq!(profile.1["x-player-bid"], UID);
        assert_eq!(profile.1["x-resource-version"], "1.0.0.104");
    }

    #[tokio::test]
    async fn response_cache_scope_survives_credential_rotation() {
        let mut e = env(Region::En).await;
        e.cfg.response_cache = serde_json::from_value(json!({"backend": "memory", "ttl_ms": 60000,
            "max_entries": 100, "max_bytes": 1000000, "max_entry_bytes": 100000}))
        .unwrap();
        let c = GameClient::for_test(e.cfg.clone());
        let ranking = json!({"eventId": "12", "ranks": [1]});
        c.call(EVENT_RANKING, ranking.clone()).await.unwrap();
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
        // The rotated credential does not change the account's cache scope.
        c.call(EVENT_RANKING, ranking).await.unwrap();
        assert_eq!(count(&e.f, EVENT_RANKING), 1);
    }

    #[tokio::test]
    async fn secrets_never_reach_logs_status_or_errors() {
        use tracing_subscriber::fmt::MakeWriter;
        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buffer {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for Buffer {
            type Writer = Buffer;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter("sirius_api_proxy=trace")
            .with_writer(buffer.clone())
            .finish();
        // With a single registered dispatcher, tracing-core computes callsite interest from the
        // registering thread's default only, so a parallel test could cache "never" for these
        // callsites. A second live dispatcher makes interest consider every dispatcher.
        let _second = tracing::Dispatch::new(tracing_subscriber::registry());
        let _default = tracing::subscriber::set_default(subscriber);
        let e = env(Region::Hk).await;
        let c = GameClient::for_test(e.cfg.clone());
        let app = api::router(c.clone(), "api".into(), "internal".into());
        let mut outputs = Vec::new();
        let get = |path: &'static str, token: &'static str| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        Request::get(path)
                            .header("authorization", format!("Bearer {token}"))
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                body(response).await.to_string()
            }
        };
        outputs.push(get("/internal/v1/account/player-data", "internal").await);
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        outputs.push(get("/internal/v1/account/player-data", "internal").await);
        outputs.push(get("/internal/v1/accounts", "internal").await);
        e.script
            .login_errors
            .lock()
            .unwrap()
            .push_back((7, "BAN_ACCOUNT"));
        outputs.push(get("/api/v1/players/by-profile-id/5", "api").await);
        outputs.push(get("/internal/v1/accounts", "internal").await);
        outputs.push(get("/api/v1/system", "api").await);
        outputs.push(
            c.verify_global_account("hk-guest", false)
                .await
                .map_or_else(|e| e.to_string(), |v| v.to_string()),
        );
        let logs = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert!(logs.contains("Global PlayerLogin succeeded"), "{logs}");
        assert!(logs.contains("BAN_ACCOUNT"), "{logs}");
        let joined = outputs.join("\n");
        assert!(joined.contains("BAN_ACCOUNT"), "{joined}");
        for secret in [
            UID,
            ACCESS_KEY,
            ID_TOKEN,
            REFRESHED_ID_TOKEN,
            UDID,
            UNITY_ID,
            APP_KEY,
            "SECRETCRED",
            "PLAYERID",
            "SECRET-upstream-message",
        ] {
            assert!(!logs.contains(secret), "log leaks {secret}");
            assert!(!joined.contains(secret), "output leaks {secret}: {joined}");
        }
        // Player data itself is a private internal response; it carries no login secrets.
        assert_eq!(count(&e.f, WHOAMI), 0);
    }

    #[test]
    fn configuration_rejects_unsafe_global_account_setups() {
        let dir = tempfile::tempdir().unwrap();
        let identity = identity_file(dir.path(), json!({}));
        let base = || {
            let mut cfg = super::regional_config(Region::En);
            cfg.cdn_credential_env = BTreeMap::new();
            cfg.accounts.push(AccountConfig {
                name: "en-guest".into(),
                player_id_env: None,
                credential_env: None,
                credentials_file: None,
                global_identity_file: Some(identity.clone()),
            });
            cfg.global_login = Some(LoginConfig::default());
            cfg
        };
        assert!(base().validate().is_ok());
        let mut cfg = base();
        cfg.session_lock = false;
        assert!(cfg.validate().is_err());
        let mut cfg = base();
        cfg.global_login = None;
        assert!(cfg.validate().is_err());
        for origin in [
            "https://example.com",
            "http://l11-sdk-login-intl.biligame.net",
            "https://l11-sdk-login-intl.biligame.net/",
        ] {
            let mut cfg = base();
            cfg.global_login.as_mut().unwrap().sdk_origin = origin.into();
            assert!(cfg.validate().is_err(), "{origin}");
        }
        for mutate in [
            |l: &mut LoginConfig| l.max_logins_per_day = 0,
            |l: &mut LoginConfig| l.aegis_cooldown_seconds = 1,
            |l: &mut LoginConfig| l.sdk_timeout_ms = 10,
            |l: &mut LoginConfig| l.login_min_interval_seconds = 86_401,
            |l: &mut LoginConfig| l.concurrent_device_limit = 0,
        ] {
            let mut cfg = base();
            mutate(cfg.global_login.as_mut().unwrap());
            assert!(cfg.validate().is_err());
        }
        // Static game credentials are JP only; identity files are Global only.
        let mut cfg = base();
        cfg.accounts[0].global_identity_file = None;
        cfg.accounts[0].credentials_file = Some(identity.clone());
        assert!(cfg.validate().is_err());
        let mut cfg = base();
        cfg.accounts[0].player_id_env = Some("X".into());
        assert!(cfg.validate().is_err());
        let mut cfg = base();
        cfg.accounts.clear();
        cfg.player_id_env = Some("A".into());
        cfg.player_credential_env = Some("B".into());
        assert!(cfg.validate().is_err());
        let mut jp = config();
        jp.accounts.push(base().accounts[0].clone());
        assert!(jp.validate().is_err());
        let mut jp = config();
        jp.global_login = Some(LoginConfig::default());
        assert!(jp.validate().is_err());
        // YAML shape, including deny_unknown_fields.
        assert!(yaml_serde::from_str::<LoginConfig>(
            "sdk_origin: https://l12-sdk-login-intl.biligame.net\nmax_logins_per_day: 6\n"
        )
        .is_ok());
        assert!(yaml_serde::from_str::<LoginConfig>("area_id: 3\n").is_err());
        // Identity files: private, bounded, schema 1, no duplicate SDK identity in one region.
        let pool_config = |files: Vec<PathBuf>| {
            let mut cfg = base();
            cfg.accounts = files
                .into_iter()
                .enumerate()
                .map(|(i, path)| AccountConfig {
                    name: format!("guest-{i}"),
                    player_id_env: None,
                    credential_env: None,
                    credentials_file: None,
                    global_identity_file: Some(path),
                })
                .collect();
            cfg
        };
        assert!(crate::accounts::Pool::load(&pool_config(vec![identity.clone()]), 1).is_ok());
        assert!(crate::accounts::Pool::load(
            &pool_config(vec![identity.clone(), identity_file(dir.path(), json!({}))]),
            1
        )
        .is_err());
        let write = |value: Value| {
            let path = dir
                .path()
                .join(format!("bad-{}.json", uuid::Uuid::new_v4().simple()));
            write_private(&path, &value);
            path
        };
        let good =
            json!({"schema": 1, "sdk": {"uid": UID, "access_key": ACCESS_KEY}, "device": device()});
        assert!(crate::accounts::Pool::load(&pool_config(vec![write(good.clone())]), 1).is_ok());
        let mut bad = Vec::new();
        for (pointer, value) in [
            ("/schema", json!(2)),
            ("/sdk/access_key", json!("")),
            ("/sdk/uid", json!(null)),
            ("/device/udid", json!("")),
            ("/device/unity_device_id", json!(" ")),
            ("/device/model", json!("line\nbreak")),
            ("/players", json!({"jp": {"expected_player_id": "x"}})),
            ("/extra", json!(1)),
        ] {
            let mut value_json = good.clone();
            if let Some(key) = pointer.strip_prefix('/').filter(|k| !k.contains('/')) {
                value_json[key] = value;
            } else {
                *value_json.pointer_mut(pointer).unwrap_or_else(|| {
                    panic!("{pointer}");
                }) = value;
            }
            bad.push(write(value_json));
        }
        for path in bad {
            assert!(
                matches!(
                    crate::accounts::Pool::load(&pool_config(vec![path.clone()]), 1),
                    Err(AppError::Config(_))
                ),
                "{}",
                path.display()
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = write(good);
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(
                crate::accounts::Pool::load(&pool_config(vec![open]), 1),
                Err(AppError::Config(message)) if message.contains("private")
            ));
        }
        // The SDK app key is required once an identity account exists.
        let mut cfg = base();
        cfg.global_login.as_mut().unwrap().sdk_app_key_env =
            format!("SIRIUS_UNSET_{}", uuid::Uuid::new_v4().simple());
        assert!(GameClient::new(cfg).is_err());
    }

    #[tokio::test]
    async fn multi_region_jp_hk_en_kr_keep_accounts_and_sessions_isolated() {
        use crate::deployment::DeploymentConfig;
        let dir = tempfile::tempdir().unwrap();
        // One SDK identity, one independent player per Global server.
        let identity = identity_file(dir.path(), json!({}));
        let sdk = sdk_mock().await;
        let mut clients = Vec::new();
        let mut fixtures = Vec::new();
        for region in [Region::Hk, Region::En, Region::Kr] {
            let script = Upstream::new(region.name());
            let f = upstream(script).await;
            let c = GameClient::for_test(global_config(region, &f, &sdk, &identity));
            clients.push(c);
            fixtures.push(f);
        }
        // JP keeps static credentials, Whoami before GetPlayerData and no Global headers.
        let id = format!("SIRIUS_TEST_ID_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&id, "jp-player");
        std::env::set_var(format!("{id}_KEY"), "jp-secret");
        let mut jp_cfg = super::regional_config(Region::Jp);
        jp_cfg.player_id_env = Some(id.clone());
        jp_cfg.player_credential_env = Some(format!("{id}_KEY"));
        let mut data = Reply::version();
        data.bytes = framed(message("app.player.GetPlayerDataResponse", json!({})));
        let jp_f = fixture(vec![Reply::version(), whoami_reply("jp-player"), data]).await;
        let jp = super::client(&jp_f, jp_cfg.clone());
        jp.call(PLAYER_DATA, json!({})).await.unwrap();
        let jp_seen = paths(&jp_f);
        assert_eq!(jp_seen, [V, WHOAMI, PLAYER_DATA]);
        for (_, headers, _) in jp_f.received.lock().unwrap().iter().skip(1) {
            assert_eq!(headers["x-player-id"], "jp-player");
            assert_eq!(headers["x-platform"], "ios");
            assert!(!headers.contains_key("x-player-bid"));
            assert!(!headers.contains_key("x-resource-version"));
        }
        for (c, f) in clients.iter().zip(&fixtures) {
            c.call(PLAYER_DATA, json!({})).await.unwrap();
            assert_eq!(paths(f), [V, PLAYER_LOGIN, PLAYER_DATA]);
        }
        assert_eq!(sdk.count(global_sdk::CACHE_LOGIN), 3);
        for (region, f) in ["hk", "en", "kr"].iter().zip(&fixtures) {
            let received = f.received.lock().unwrap();
            assert_eq!(received[2].1["x-player-id"], format!("PLAYERID-{region}"));
            assert_eq!(
                received[2].1["x-player-credential"],
                format!("SECRETCRED-{region}-1")
            );
            assert_eq!(received[1].1["x-player-bid"], UID);
        }
        // A failure in one region does not touch the others.
        clients[1].reload_accounts().await.unwrap();
        assert_eq!(status(&clients[0])["session_state"], "active");
        assert_eq!(status(&clients[1])["session_state"], "relogin_pending");
        // The same shapes validate as one four-region deployment.
        let key = app_key_env();
        let path = identity.display().to_string().replace('\\', "/");
        let yaml = format!(
            r#"listen: 127.0.0.1:0
regions:
  jp:
    region: jp
    environment: release
    endpoint: https://api.example
    client_version: 1.0.3
    api_token_env: {jp_api}
    internal_token_env: {jp_internal}
    player_id_env: {id}
    player_credential_env: {id}_KEY
    default_cdn_root: https://cdn.example
    cdn_credential_env: {{"https://cdn.example": SIRIUS_UNUSED}}
{globals}"#,
            jp_api = jp_cfg.api_token_env,
            jp_internal = jp_cfg.internal_token_env,
            globals = [("hk", "https://l12-prod-hk-all-gs-sirius.gamerfusiontech.com"),
                       ("en", "https://l14-prod-va-all-gs-sirius.bilibiligame.net"),
                       ("kr", "https://l14-prod-kr-all-gs-sirius.bilibiligame.net")]
                .iter()
                .map(|(r, endpoint)| format!(
                    "  {r}:\n    region: {r}\n    environment: release\n    endpoint: {endpoint}\n    client_version: 1.0.1\n    api_token_env: SIRIUS_{r}_API\n    internal_token_env: SIRIUS_{r}_INTERNAL\n    default_cdn_root: https://cdn.example/prod/{r}_fixture\n    cdn_credential_env: {{}}\n    accounts:\n      - name: {r}-guest\n        global_identity_file: \"{path}\"\n    global_login:\n      sdk_app_key_env: {key}\n      login_min_interval_seconds: 600\n"
                ))
                .collect::<String>()
        );
        let deployment = DeploymentConfig::parse(&yaml).unwrap();
        let DeploymentConfig::Multi(multi) = &deployment else {
            panic!("multi-region expected");
        };
        assert_eq!(multi.regions.len(), 4);
        assert!(multi.regions["kr"].accounts[0]
            .global_identity_file
            .is_some());
        // Global accounts require the session lock.
        assert!(DeploymentConfig::parse(&yaml.replacen(
            "    global_login:",
            "    session_lock: false\n    global_login:",
            1
        ))
        .is_err());
        // An identity file on the JP profile is rejected.
        let jp_static = format!("    player_id_env: {id}\n    player_credential_env: {id}_KEY\n");
        assert!(yaml.contains(&jp_static));
        assert!(DeploymentConfig::parse(&yaml.replacen(
            &jp_static,
            &format!(
                "    accounts:\n      - name: jp-guest\n        global_identity_file: \"{path}\"\n"
            ),
            1
        ))
        .is_err());
    }

    #[tokio::test]
    async fn global_mismatch_keeps_session_and_account_and_logins_never_carry_versions() {
        let e = env(Region::Hk).await;
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        let push = |status: u16, code: &'static str| {
            e.script
                .call_errors
                .lock()
                .unwrap()
                .push_back((status, code))
        };
        push(16, "MASTER_VERSION_MISMATCH");
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::Grpc(16))
        ));
        // The next call refreshes Version first, without the rejected header; the game still
        // announces the same version, so refreshes back off instead of repeating per call.
        push(16, "MASTER_VERSION_MISMATCH");
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        let s = status(&c);
        assert_eq!(s["disabled"], false);
        assert_eq!(s["session_state"], "active");
        assert_eq!(s["last_error_code"], "MASTER_VERSION_MISMATCH");
        assert_eq!(s["consecutive_failures"], 0);
        assert_eq!(count(&e.f, V), 2);
        assert!(c.version_state_for_test().await.2);
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(count(&e.f, V), 2);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 1);
        // A relogin after the retry window, once the version is due for a refresh again.
        c.age_version_for_test(Duration::from_secs(601)).await;
        push(16, "TOKEN_ILLEGAL");
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
        let received = e.f.received.lock().unwrap();
        let versions = received
            .iter()
            .filter(|r| r.0 == V)
            .map(|r| r.1.contains_key("x-master-version"))
            .collect::<Vec<_>>();
        // The second mismatch left the version suspect until a Version call succeeds.
        assert_eq!(versions, [false, false, false]);
        for login in received.iter().filter(|r| r.0 == PLAYER_LOGIN) {
            assert!(!login.1.contains_key("x-master-version"));
            assert!(!login.1.contains_key("x-resource-version"));
        }
        assert_eq!(count_in(&received, WHOAMI), 0);
    }
    fn count_in(received: &[(String, HeaderMap, Vec<u8>)], path: &str) -> usize {
        received.iter().filter(|r| r.0 == path).count()
    }

    #[tokio::test]
    async fn global_login_client_update_required_does_not_disable() {
        let e = env(Region::En).await;
        e.script.login_errors.lock().unwrap().extend([
            (16, "CLIENT_UPDATE_REQUIRED"),
            (16, "CLIENT_UPDATE_REQUIRED"),
        ]);
        let c = GameClient::for_test(e.cfg.clone());
        for _ in 0..2 {
            assert!(matches!(
                c.call(PLAYER_DATA, json!({})).await,
                Err(AppError::AccountUnavailable)
            ));
        }
        let s = status(&c);
        assert_eq!(s["disabled"], false);
        assert_eq!(s["last_error_code"], "CLIENT_UPDATE_REQUIRED");
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        // The SDK identity was never marked stale: one cache.login for three PlayerLogins.
        assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert_eq!(count(&e.f, PLAYER_LOGIN), 3);
        assert_eq!(count(&e.f, V), 1);
        assert_eq!(status(&c)["session_state"], "active");
    }

    /// A JWT-shaped `id_token` expiring `seconds` from now (payload `{"exp": ..}`).
    fn jwt(seconds: i64) -> String {
        use base64::Engine;
        let payload = json!({"exp": chrono::Utc::now().timestamp() + seconds, "sub": "fixture"});
        format!(
            "eyJhbGciOiJSUzI1NiJ9.{}.SECRETSIGNATURE",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string())
        )
    }
    /// `idToken` of each PlayerLogin a fixture received, in order.
    fn login_id_tokens(f: &Fixture) -> Vec<String> {
        f.received
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.0 == PLAYER_LOGIN)
            .map(|r| {
                let request = DynamicMessage::decode(
                    global_pool()
                        .get_message_by_name("app.playerlogin.PlayerLoginRequest")
                        .unwrap(),
                    &r.2[5..],
                )
                .unwrap();
                serde_json::to_value(request).unwrap()["idToken"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }
    /// Regions of one deployment: one SDK mock and identity, a game mock per region.
    struct Shared {
        dir: tempfile::TempDir,
        sdk: SdkMock,
        identity: PathBuf,
        regions: Vec<(Arc<Upstream>, Fixture, Config)>,
    }
    async fn shared(state: bool) -> Shared {
        let dir = tempfile::tempdir().unwrap();
        let sdk = sdk_mock().await;
        let identity = identity_file(dir.path(), json!({}));
        let mut regions = Vec::new();
        for region in [Region::Hk, Region::En] {
            let script = Upstream::new(region.name());
            let f = upstream(script.clone()).await;
            let mut cfg = global_config(region, &f, &sdk, &identity);
            if state {
                cfg.global_login.as_mut().unwrap().state_directory =
                    Some(dir.path().join("sdk-state"));
            }
            regions.push((script, f, cfg));
        }
        Shared {
            dir,
            sdk,
            identity,
            regions,
        }
    }
    impl Shared {
        /// A (re)started deployment: fresh clients sharing fresh sessions.
        fn start(&self) -> Vec<Arc<GameClient>> {
            let directory = self.regions[0]
                .2
                .global_login
                .as_ref()
                .unwrap()
                .state_directory
                .clone();
            let sessions = crate::sdk_session::SdkSessions::open(directory.as_deref()).unwrap();
            self.regions
                .iter()
                .map(|(_, _, cfg)| {
                    GameClient::for_test_with_sdk_sessions(cfg.clone(), sessions.clone())
                })
                .collect()
        }
        fn state_files(&self) -> Vec<PathBuf> {
            std::fs::read_dir(self.dir.path().join("sdk-state"))
                .map(|d| {
                    d.map(|e| e.unwrap().path())
                        .filter(|p| p.extension().is_some_and(|x| x == "json"))
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    #[tokio::test]
    async fn regions_share_one_cache_login_per_identity() {
        let d = shared(false).await;
        let clients = d.start();
        let (hk, en) = (&clients[0], &clients[1]);
        assert_eq!(status(hk)["sdk_session"], "none");
        // Concurrent first logins of both regions: one cache.login, one PlayerLogin each.
        let (a, b) = tokio::join!(
            hk.call(PLAYER_DATA, json!({})),
            en.call(PLAYER_DATA, json!({}))
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        for (_, f, _) in &d.regions {
            assert_eq!(count(f, PLAYER_LOGIN), 1);
            assert_eq!(login_id_tokens(f), [REFRESHED_ID_TOKEN]);
        }
        assert_eq!(status(hk)["sdk_session"], "valid");
        assert_eq!(status(en)["sdk_session"], "valid");
        // TOKEN_* in one region makes the shared identity stale: the next login of any region
        // revalidates once, and the other region's session is untouched.
        d.regions[0]
            .0
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(hk.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(status(en)["sdk_session"], "stale");
        hk.call(PLAYER_DATA, json!({})).await.unwrap();
        en.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(count(&d.regions[0].1, PLAYER_LOGIN), 2);
        assert_eq!(count(&d.regions[1].1, PLAYER_LOGIN), 1);
        assert_eq!(status(en)["sdk_session"], "valid");
        // Clients built on their own (no shared registry) keep separate sessions.
        let alone = GameClient::for_test(d.regions[1].2.clone());
        alone.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 3);
        assert!(d.state_files().is_empty());
    }

    #[tokio::test]
    async fn expiring_id_token_is_revalidated_instead_of_shared() {
        let d = shared(false).await;
        d.sdk.tokens.lock().unwrap().extend([jwt(120), jwt(7200)]);
        let clients = d.start();
        clients[0].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(status(&clients[1])["sdk_session"], "expired");
        // Within the expiry margin: the second region revalidates instead of sending it.
        clients[1].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(status(&clients[0])["sdk_session"], "valid");
    }

    #[tokio::test]
    async fn persisted_sdk_session_skips_cache_login_after_restart() {
        let d = shared(true).await;
        let token = jwt(7200);
        d.sdk.tokens.lock().unwrap().push_back(token.clone());
        let first = d.start();
        first[0].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        let files = d.state_files();
        assert_eq!(files.len(), 1);
        let text = std::fs::read_to_string(&files[0]).unwrap();
        assert!(!text.contains(ACCESS_KEY));
        assert!(!text.contains(UDID));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        drop(first);
        // Restart: both regions log in with the persisted id_token and no SDK request.
        let second = d.start();
        assert_eq!(status(&second[1])["sdk_session"], "valid");
        second[0].call(PLAYER_DATA, json!({})).await.unwrap();
        second[1].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert_eq!(
            login_id_tokens(&d.regions[0].1),
            [token.clone(), token.clone()]
        );
        assert_eq!(
            login_id_tokens(&d.regions[1].1),
            std::slice::from_ref(&token)
        );
        let verified = d.start()[1]
            .verify_global_account("en-guest", false)
            .await
            .unwrap();
        assert_eq!(verified["sdk_cache_login"], "reused");
        // TOKEN_* drops the persisted id_token: the next start revalidates.
        d.regions[1]
            .0
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_EXPIRED"));
        assert!(second[1].call(PLAYER_DATA, json!({})).await.is_err());
        drop(second);
        let third = d.start();
        assert_eq!(status(&third[0])["sdk_session"], "none");
        third[0].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        // A state file of a replaced identity (another access key) is ignored.
        drop(third);
        let mut identity: Value =
            serde_json::from_slice(&std::fs::read(&d.identity).unwrap()).unwrap();
        identity["sdk"]["access_key"] = json!("SECRETACCESSKEY-replaced");
        write_private(&d.identity, &identity);
        assert_eq!(status(&d.start()[0])["sdk_session"], "none");
    }

    #[tokio::test]
    async fn sdk_refusal_stops_every_region_and_survives_restart() {
        let d = shared(true).await;
        d.sdk.codes.lock().unwrap().push_back(900200);
        let first = d.start();
        assert!(matches!(
            first[0].call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        // The other region is disabled by the shared refusal without an SDK request.
        assert!(first[1].call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        for client in &first {
            let s = status(client);
            assert_eq!(s["disabled"], true);
            assert_eq!(s["last_error_code"], "SDK_REFUSED");
            assert_eq!(s["last_sdk_code"], 900200);
            assert_eq!(s["sdk_session"], "refused");
        }
        for (_, f, _) in &d.regions {
            assert_eq!(count(f, PLAYER_LOGIN), 0);
        }
        drop(first);
        // A restart honours the persisted refusal: still nothing is sent.
        let second = d.start();
        assert!(second[1].call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert_eq!(status(&second[1])["last_sdk_code"], 900200);
        drop(second);
        // After sdk_refusal_retry_seconds one cache.login may try again.
        let file = d.state_files().pop().unwrap();
        let mut state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        state["refusal"]["at"] = json!(chrono::Utc::now() - chrono::Duration::days(2));
        write_private(&file, &state);
        let third = d.start();
        third[1].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(status(&third[0])["sdk_session"], "valid");
    }

    #[tokio::test]
    async fn regions_waiting_on_a_failed_cache_login_do_not_repeat_it() {
        let d = shared(false).await;
        d.sdk.codes.lock().unwrap().push_back(SDK_HTTP_ERROR);
        let clients = d.start();
        let (a, b) = tokio::join!(
            clients[0].call(PLAYER_DATA, json!({})),
            clients[1].call(PLAYER_DATA, json!({}))
        );
        assert!(a.is_err() && b.is_err());
        // One SDK request for both regions; neither account is disabled.
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        for client in &clients {
            assert_eq!(status(client)["disabled"], false);
        }
        // The next request tries once more.
        clients[1].call(PLAYER_DATA, json!({})).await.unwrap();
        clients[0].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
    }

    #[tokio::test]
    async fn token_signal_of_an_older_generation_keeps_the_newer_sdk_session() {
        let d = shared(false).await;
        let clients = d.start();
        let (hk, en) = (&clients[0], &clients[1]);
        hk.call(PLAYER_DATA, json!({})).await.unwrap();
        en.call(PLAYER_DATA, json!({})).await.unwrap();
        // hk's TOKEN_* revalidates (generation 2); en's session still uses generation 1.
        d.regions[0]
            .0
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(hk.call(PLAYER_DATA, json!({})).await.is_err());
        hk.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        // A late TOKEN_* on en's older session does not invalidate hk's newer id_token.
        d.regions[1]
            .0
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_EXPIRED"));
        assert!(en.call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(status(en)["sdk_session"], "valid");
        en.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(count(&d.regions[1].1, PLAYER_LOGIN), 2);
    }

    #[tokio::test]
    async fn processes_sharing_a_state_directory_keep_each_others_refusal() {
        let d = shared(true).await;
        d.sdk.tokens.lock().unwrap().push_back(jwt(7200));
        // The service has a valid session; a separate process (verify) then gets refused.
        let service = d.start();
        service[0].call(PLAYER_DATA, json!({})).await.unwrap();
        let other = d.start();
        d.regions[1]
            .0
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(other[1].call(PLAYER_DATA, json!({})).await.is_err());
        d.sdk.codes.lock().unwrap().push_back(900200);
        assert!(other[1].call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        // The service's next write keeps the newer refusal instead of overwriting it, and its
        // next login adopts it without an SDK request.
        d.regions[0]
            .0
            .call_errors
            .lock()
            .unwrap()
            .push_back((16, "TOKEN_ILLEGAL"));
        assert!(service[0].call(PLAYER_DATA, json!({})).await.is_err());
        assert!(service[0].call(PLAYER_DATA, json!({})).await.is_err());
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        assert_eq!(status(&service[0])["last_sdk_code"], 900200);
        let file = d.state_files().pop().unwrap();
        let state: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(state["refusal"]["code"], 900200);
        assert_eq!(state["id_token"], "");
    }

    #[test]
    fn sdk_state_settings_are_bounded() {
        let mut login = LoginConfig::default();
        assert!(login.state_directory.is_none());
        assert_eq!(login.sdk_refusal_retry_seconds, 86_400);
        login.validate().unwrap();
        for retry in [3_599, 30 * 86_400 + 1] {
            login.sdk_refusal_retry_seconds = retry;
            assert!(login.validate().is_err());
        }
        login.sdk_refusal_retry_seconds = 3_600;
        login.state_directory = Some(PathBuf::new());
        assert!(login.validate().is_err());
        login.state_directory = Some("/var/lib/sirius/sdk".into());
        login.validate().unwrap();
        let parsed: LoginConfig = yaml_serde::from_str(
            "state_directory: /data/sdk-sessions\nsdk_refusal_retry_seconds: 172800\n",
        )
        .unwrap();
        assert_eq!(
            parsed.state_directory.as_deref(),
            Some(Path::new("/data/sdk-sessions"))
        );
        assert_eq!(parsed.sdk_refusal_retry_seconds, 172_800);
        // Keepalive: 20 days by default, 1..28 days (the access_key lapses after 30).
        assert_eq!(login.sdk_keepalive_seconds, 20 * 86_400);
        for keepalive in [86_399, 28 * 86_400 + 1] {
            login.sdk_keepalive_seconds = keepalive;
            assert!(login.validate().is_err());
        }
        login.sdk_keepalive_seconds = 86_400;
        login.validate().unwrap();
        let parsed: LoginConfig = yaml_serde::from_str("sdk_keepalive_seconds: 604800\n").unwrap();
        assert_eq!(parsed.sdk_keepalive_seconds, 604_800);
    }

    /// Rewrites the deployment's persisted SDK session as last revalidated `days` ago, and
    /// optionally refused just now.
    fn age_state(d: &Shared, days: i64, refused: bool) {
        let files = d.state_files();
        assert_eq!(files.len(), 1);
        let mut state: Value = serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
        state["validated_at"] = json!(chrono::Utc::now() - chrono::Duration::days(days));
        if refused {
            state["refusal"] = json!({"code": 900200, "at": chrono::Utc::now()});
        }
        write_private(&files[0], &state);
    }

    #[tokio::test]
    async fn sdk_keepalive_revalidates_an_old_identity_once_across_regions() {
        let d = shared(true).await;
        // Never revalidated by this deployment: nothing is sent.
        let fresh = d.start();
        assert_eq!(fresh[0].sdk_keepalive().await, 0);
        assert!(crate::sdk_keepalive::Worker::for_client(fresh[0].clone()).is_some());
        fresh[0].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        assert!(status(&fresh[0])["sdk_validated_at"].is_string());
        // Recently revalidated: not due.
        assert_eq!(fresh[1].sdk_keepalive().await, 0);
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
        drop(fresh);
        // 21 days later (restart in between): both regions check concurrently, one
        // cache.login, no PlayerLogin, and the identity is fresh again.
        age_state(&d, 21, false);
        let clients = d.start();
        // The persisted id_token cannot be reused (it carries no exp), yet the time of the last
        // cache.login survives the restart and drives the keepalive.
        assert_eq!(status(&clients[0])["sdk_session"], "none");
        assert!(status(&clients[0])["sdk_validated_at"].is_string());
        let logins: Vec<usize> = d
            .regions
            .iter()
            .map(|(_, f, _)| count(f, PLAYER_LOGIN))
            .collect();
        let (a, b) = tokio::join!(clients[0].sdk_keepalive(), clients[1].sdk_keepalive());
        assert_eq!(a + b, 1);
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
        let after: Vec<usize> = d
            .regions
            .iter()
            .map(|(_, f, _)| count(f, PLAYER_LOGIN))
            .collect();
        assert_eq!(after, logins);
        let validated: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(status(&clients[1])["sdk_validated_at"].clone()).unwrap();
        assert!(chrono::Utc::now() - validated < chrono::Duration::minutes(1));
        assert_eq!(clients[0].sdk_keepalive().await, 0);
        // The revalidated session serves the next login without another cache.login.
        clients[1].call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 2);
    }

    #[tokio::test]
    async fn sdk_keepalive_never_revalidates_a_refused_identity() {
        let d = shared(true).await;
        d.start()[0].call(PLAYER_DATA, json!({})).await.unwrap();
        age_state(&d, 25, true);
        let clients = d.start();
        assert_eq!(status(&clients[0])["sdk_session"], "refused");
        assert_eq!(clients[0].sdk_keepalive().await, 0);
        assert_eq!(d.sdk.count(global_sdk::CACHE_LOGIN), 1);
    }
}

#[tokio::test]
async fn catalog_hash_fetch_honors_the_overall_update_deadline() {
    let app = axum::Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        "0123456789abcdef0123456789abcdef"
    });
    let (origin, server) = peer_http_server(app).await;
    let network = crate::master_update::Network {
        request_timeout_ms: 60_000,
        update_timeout_seconds: 1,
        attempts: 1,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let result = crate::resources::fetch_catalog_hash(
        &reqwest::Client::new(),
        &network,
        &format!("{origin}/asset/Android/catalog_1.0.0.104.hash"),
        None,
    )
    .await;
    assert!(matches!(result, Err(AppError::SnapshotUnavailable)));
    assert!(started.elapsed() < Duration::from_secs(5));
    server.abort();
}

fn master_version_reply(version: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.masterdata.VersionResponse",
        json!({ "version": version }),
    ));
    reply
}
/// A failed answer carrying an application code and a `grpc-message` that must never escape.
fn signal_reply(grpc_status: &str, code: &str) -> Reply {
    let mut reply = grpc_reply(grpc_status);
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-message", "SECRET-version-message".parse().unwrap());
    reply
        .trailers
        .insert("x-sirius-error-code", code.parse().unwrap());
    reply
}
fn single_account_config() -> Config {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg
}
/// (route, x-master-version) of every request the fixture received.
fn sent_versions(f: &Fixture) -> Vec<(String, Option<String>)> {
    f.received
        .lock()
        .unwrap()
        .iter()
        .map(|(route, headers, _)| {
            (
                route.clone(),
                headers
                    .get("x-master-version")
                    .map(|v| v.to_str().unwrap().to_owned()),
            )
        })
        .collect()
}
fn sent(route: &str, version: Option<&str>) -> (String, Option<String>) {
    (route.to_owned(), version.map(str::to_owned))
}
async fn profile_call(c: &Arc<GameClient>) -> Result<Value, AppError> {
    c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
        .await
}

#[test]
fn upstream_version_max_age_is_bounded() {
    let parse = |input: &str| yaml_serde::from_str::<crate::config::UpstreamConfig>(input);
    assert_eq!(config().upstream.version_max_age_seconds, 600);
    for (input, valid) in [
        ("version_max_age_seconds: 59", false),
        ("version_max_age_seconds: 86401", false),
        ("version_max_age_seconds: 60", true),
        ("version_max_age_seconds: 86400", true),
    ] {
        assert_eq!(parse(input).unwrap().validate().is_ok(), valid, "{input}");
    }
    assert!(parse("version_max_age: 600").is_err());
    // A 1.2.x block without the key keeps the default.
    let old = parse("timeout_ms: 20000\nanonymous_attempts: 1").unwrap();
    assert!(old.validate().is_ok());
    assert_eq!(old.version_max_age_seconds, 600);
}

#[tokio::test]
async fn stale_version_refreshes_before_the_call_and_fresh_version_does_not() {
    use crate::client::PROFILE;
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        empty_profile_reply(),
        master_version_reply("v2"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    profile_call(&c).await.unwrap();
    profile_call(&c).await.unwrap();
    let (remaining, suspect, backoff) = c.version_state_for_test().await;
    assert!(remaining.unwrap() > Duration::from_secs(590));
    assert!(!suspect && !backoff);
    c.age_version_for_test(Duration::from_secs(601)).await;
    profile_call(&c).await.unwrap();
    // The age refresh keeps the steady-state Version shape, current header included.
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v2")),
        ]
    );
    assert!(c.version_state_for_test().await.0.unwrap() > Duration::from_secs(590));
}

#[tokio::test]
async fn mismatch_with_grpc_16_and_7_keeps_jp_account_enabled_and_refreshes_first() {
    use crate::client::PROFILE;
    for status in ["16", "7"] {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("application.log");
        let (default, guard, second) = capture_application_log(&log);
        let f = fixture(vec![
            master_version_reply("v1"),
            signal_reply(status, "MASTER_VERSION_MISMATCH"),
            master_version_reply("v2"),
            empty_profile_reply(),
        ])
        .await;
        let c = client(&f, single_account_config());
        c.call(VERSION, json!({})).await.unwrap();
        let app = api::router(c.clone(), "api".into(), "internal".into());
        let get = |path: &'static str, token: &'static str| {
            app.clone().oneshot(
                Request::get(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
        };
        // The call that received the signal fails as before and is not replayed.
        let response = get("/api/v1/players/by-profile-id/1", "api").await.unwrap();
        assert_eq!(response.status(), 502);
        let value = body(response).await;
        assert_eq!(value["code"], "upstream_grpc");
        assert_eq!(value["grpc_status"], status.parse::<u16>().unwrap());
        assert!(!value.to_string().contains("SECRET"));
        assert_eq!(f.received.lock().unwrap().len(), 2);
        let accounts = body(get("/internal/v1/accounts", "internal").await.unwrap()).await;
        assert_eq!(accounts["accounts"][0]["disabled"], false, "{status}");
        assert_eq!(accounts["accounts"][0]["consecutive_failures"], 0);
        assert!(c.version_state_for_test().await.1);
        // The next call refreshes first, without the rejected header.
        profile_call(&c).await.unwrap();
        assert_eq!(
            sent_versions(&f)[2..],
            [sent(VERSION, None), sent(PROFILE, Some("v2"))]
        );
        assert!(!c.version_state_for_test().await.1);
        drop((default, second));
        drop(guard);
        let text = std::fs::read_to_string(&log).unwrap();
        let row = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|row| row["fields"]["error_code"] == "MASTER_VERSION_MISMATCH")
            .expect("mismatch logged");
        assert_eq!(row["level"], "WARN");
        assert_eq!(row["fields"]["region"], "jp");
        assert_eq!(row["fields"]["status"], status.parse::<u16>().unwrap());
        assert!(!text.contains("SECRET") && !text.contains("secret-one"));
    }
}

#[tokio::test]
async fn client_update_required_keeps_account_and_does_not_refresh() {
    use crate::client::PROFILE;
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "CLIENT_UPDATE_REQUIRED"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    assert!(matches!(profile_call(&c).await, Err(AppError::Grpc(16))));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["disabled"], false);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    assert!(!c.version_state_for_test().await.1);
    profile_call(&c).await.unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v1")),
        ]
    );
}

#[tokio::test]
async fn jp_player_data_whoami_mismatch_does_not_disable_the_account() {
    use crate::client::{PLAYER_DATA, WHOAMI};
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        master_version_reply("v2"),
        whoami_reply("player-one"),
    ])
    .await;
    let c = client(&f, single_account_config());
    assert!(matches!(
        c.call_account("one", PLAYER_DATA).await,
        Err(AppError::Grpc(16))
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["disabled"], false);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    c.call_account("one", WHOAMI).await.unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(WHOAMI, Some("v1")),
            sent(VERSION, None),
            sent(WHOAMI, Some("v2")),
        ]
    );
    // A plain 16 on the identity check still disables, as before.
    let f = fixture(vec![Reply::version(), grpc_reply("16")]).await;
    let c = client(&f, single_account_config());
    assert!(c.call_account("one", PLAYER_DATA).await.is_err());
    assert_eq!(c.account_status().unwrap()["accounts"][0]["disabled"], true);
}

#[tokio::test]
async fn concurrent_suspect_calls_refresh_once() {
    use crate::client::PROFILE;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut refreshed = master_version_reply("v2");
    refreshed.gate = Some(gate.clone());
    let mut replies = vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        refreshed,
    ];
    replies.extend(std::iter::repeat_n(empty_profile_reply(), 20));
    let f = fixture(replies).await;
    let c = client(&f, pool_config());
    assert!(profile_call(&c).await.is_err());
    let calls = (0..20)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { profile_call(&c).await })
        })
        .collect::<Vec<_>>();
    wait_for_requests(&f, 3).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Everyone waits for the refresh instead of repeating the rejected header.
    assert_eq!(f.received.lock().unwrap().len(), 3);
    gate.add_permits(1);
    for call in calls {
        call.await.unwrap().unwrap();
    }
    let seen = sent_versions(&f);
    assert_eq!(seen.iter().filter(|(route, _)| route == VERSION).count(), 2);
    assert_eq!(seen[2], sent(VERSION, None));
    assert!(seen[3..].iter().all(|s| *s == sent(PROFILE, Some("v2"))));
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["disabled"], false);
    }
}

#[tokio::test]
async fn concurrent_age_refresh_does_not_block_callers() {
    use crate::client::PROFILE;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut refreshed = master_version_reply("v2");
    refreshed.gate = Some(gate.clone());
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        refreshed,
        empty_profile_reply(),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, pool_config());
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(601)).await;
    let refreshing = {
        let c = c.clone();
        tokio::spawn(async move { profile_call(&c).await })
    };
    wait_for_requests(&f, 3).await;
    // Another caller does not wait for an age-only refresh: it keeps the current header.
    tokio::time::timeout(Duration::from_secs(2), profile_call(&c))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshing.is_finished());
    gate.add_permits(1);
    refreshing.await.unwrap().unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v2")),
        ]
    );
}

#[tokio::test]
async fn failed_refresh_keeps_old_header_and_backs_off() {
    use crate::client::PROFILE;
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        unavailable_reply(),
        empty_profile_reply(),
        empty_profile_reply(),
        master_version_reply("v2"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(601)).await;
    profile_call(&c).await.unwrap();
    let (_, suspect, backoff) = c.version_state_for_test().await;
    assert!(!suspect && backoff);
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    assert_eq!(status["accounts"][0]["cooldown_remaining_seconds"], 0);
    // Inside the retry window the old header is used without another Version.
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(31)).await;
    profile_call(&c).await.unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v2")),
        ]
    );
    assert!(!c.version_state_for_test().await.2);
}

#[tokio::test]
async fn refresh_uses_at_most_half_the_remaining_deadline() {
    let mut slow = master_version_reply("v2");
    slow.delay = Duration::from_secs(2);
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        slow,
        empty_profile_reply(),
    ])
    .await;
    let mut c = client(&f, single_account_config());
    GameClient::set_test_timeout(&mut c, Duration::from_secs(1));
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(601)).await;
    let started = tokio::time::Instant::now();
    profile_call(&c).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    let seen = f.received.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[3].1["x-master-version"], "v1");
    let budget: u64 = seen[3].1["grpc-timeout"]
        .to_str()
        .unwrap()
        .strip_suffix('m')
        .unwrap()
        .parse()
        .unwrap();
    assert!(budget <= 500, "{budget}");
}

#[tokio::test]
async fn bootstrap_without_version_still_fails_closed() {
    let f = fixture(vec![unavailable_reply()]).await;
    let c = client(&f, single_account_config());
    assert!(matches!(profile_call(&c).await, Err(AppError::Grpc(14))));
    assert_eq!(f.received.lock().unwrap().len(), 1);
    assert_eq!(c.version_state_for_test().await, (None, false, false));
}

#[tokio::test]
async fn late_mismatch_for_replaced_version_is_ignored() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut late = signal_reply("16", "MASTER_VERSION_MISMATCH");
    late.gate = Some(gate.clone());
    let f = fixture(vec![
        master_version_reply("v1"),
        late,
        master_version_reply("v2"),
    ])
    .await;
    let c = client(&f, single_account_config());
    c.call(VERSION, json!({})).await.unwrap();
    let pending = {
        let c = c.clone();
        tokio::spawn(async move { profile_call(&c).await })
    };
    wait_for_requests(&f, 2).await;
    c.call(VERSION, json!({})).await.unwrap();
    gate.add_permits(1);
    assert!(matches!(pending.await.unwrap(), Err(AppError::Grpc(16))));
    assert!(!c.version_state_for_test().await.1);
    assert_eq!(c.observation().await.master_version.as_deref(), Some("v2"));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["disabled"],
        false
    );
}

#[tokio::test]
async fn mismatch_with_status_14_is_not_retried_anonymously() {
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("14", "MASTER_VERSION_MISMATCH"),
    ])
    .await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 3;
    cfg.upstream.retry_delay_ms = 1;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    assert!(matches!(
        c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
    assert!(c.version_state_for_test().await.1);
    // An application code on 14 is an answer, not a path fault.
    assert_eq!(c.account_status().unwrap()["path"]["failures"], 0);
}

#[tokio::test]
async fn protocol_reload_resets_version_freshness() {
    use crate::client::PROFILE;
    let directory = copy_protocol_bundle();
    let mut cfg = single_account_config();
    cfg.protocol_directory = directory.path().into();
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        master_version_reply("v2"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, cfg);
    assert!(profile_call(&c).await.is_err());
    assert!(c.version_state_for_test().await.1);
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    std::fs::write(
        directory.path().join("bundle.json"),
        r#"{"version":"1.0.4"}"#,
    )
    .unwrap();
    c.reload_protocol().await.unwrap();
    assert_eq!(c.version_state_for_test().await, (None, false, false));
    profile_call(&c).await.unwrap();
    assert_eq!(
        sent_versions(&f)[2..],
        [sent(VERSION, None), sent(PROFILE, Some("v2"))]
    );
}

#[tokio::test]
async fn peer_executor_mismatch_keeps_the_game_failure_wire_format() {
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
    ])
    .await;
    let c = client(&f, single_account_config());
    let app = crate::peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(
        c.peer_identity().unwrap(),
        json!({"type":"profile","profile_id":1}),
    );
    let reply = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        reply["outcome"],
        json!({"status":"failure","kind":{"type":"game","grpc_status":16}})
    );
    assert!(!reply.to_string().contains("SECRET"));
    assert!(matches!(
        crate::node_routing::failure_error(crate::peer::Failure::Game { grpc_status: 16 }, false),
        AppError::Grpc(16)
    ));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["disabled"],
        false
    );
}

/// Import `count` more committed installations, each with a distinct Master version.
fn retention_imports(
    input: &std::path::Path,
    output: &std::path::Path,
    count: usize,
) -> Vec<crate::master::ImportReceipt> {
    let (mut manifest, decoder, _) = master_fixture();
    (0..count)
        .map(|_| {
            manifest.version = format!("retention-{}", uuid::Uuid::new_v4().simple());
            std::fs::write(
                input.join("MasterManifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            crate::master::import_directory(input, output, &decoder).unwrap()
        })
        .collect()
}
/// A chain of `total` committed installations, oldest first.
fn retention_chain(
    total: usize,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    Vec<String>,
) {
    let (root, input, output, first) = registry_fixture();
    let mut chain = vec![first.snapshot];
    chain.extend(
        retention_imports(&input, &output, total - 1)
            .into_iter()
            .map(|r| r.snapshot),
    );
    (root, input, output, chain)
}
fn master_snapshot_directories(root: &std::path::Path) -> Vec<String> {
    let mut names = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("master-"))
        .collect::<Vec<_>>();
    names.sort();
    names
}
fn retention_prune(root: &std::path::Path, keep: usize) -> usize {
    let writer = crate::master::WriterLock::acquire(root).unwrap();
    crate::master_registry::prune(&writer, root, keep).unwrap()
}
fn history_snapshots(history: &crate::master_registry::History) -> Vec<&str> {
    history
        .entries
        .iter()
        .map(|entry| entry.snapshot.as_str())
        .collect()
}

#[test]
fn retention_keeps_newest_snapshots_along_committed_chain() {
    use crate::master_registry as registry;
    let (_root, _input, output, chain) = retention_chain(5);
    let pointer = std::fs::read(output.join("CURRENT")).unwrap();
    assert_eq!(retention_prune(&output, 2), 3);
    let mut kept = vec![chain[3].clone(), chain[4].clone()];
    kept.sort();
    assert_eq!(master_snapshot_directories(&output), kept);
    assert_eq!(
        registry::retention_boundary(&output).unwrap().as_deref(),
        Some(chain[3].as_str())
    );
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), pointer);
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[4], &chain[3]]);
    assert!(history.retention_boundary && !history.legacy_boundary);
    assert!(!history.has_more && history.next_before.is_none());
    assert_eq!(
        serde_json::to_value(&history).unwrap()["retention_boundary"],
        true
    );
    // CURRENT still reads normally.
    assert!(crate::master::read_current(&output, Some("MasterFixture")).is_ok());
}

#[test]
fn retention_is_idempotent_and_off_by_default() {
    use crate::{master_database as db, master_registry as registry};
    let (_root, _input, output, _) = retention_chain(4);
    // Never pruned: no record, no field, and the migration plan digest of 1.2.x.
    assert!(registry::retention_boundary(&output).unwrap().is_none());
    let history = registry::committed_history(&output, registry_scope()).unwrap();
    assert!(!history.retention_boundary);
    assert!(serde_json::to_value(&history)
        .unwrap()
        .get("retention_boundary")
        .is_none());
    assert_eq!(
        db::migration_plan_digest(&history).unwrap(),
        legacy_migration_plan_digest(&history)
    );
    let receipt = db::MigrationReceipt {
        head: history.head.clone(),
        source_sha256: "0".repeat(64),
        publications: 4,
        legacy_boundary: false,
        retention_boundary: false,
        changed: true,
    };
    let encoded = serde_json::to_value(&receipt).unwrap();
    assert!(encoded.get("retention_boundary").is_none());
    let decoded: db::MigrationReceipt = serde_json::from_value(encoded).unwrap();
    assert!(!decoded.retention_boundary);
    assert_eq!(retention_prune(&output, 2), 2);
    let record = output.join("retention.json");
    let (bytes, modified) = (
        std::fs::read(&record).unwrap(),
        std::fs::metadata(&record).unwrap().modified().unwrap(),
    );
    assert_eq!(retention_prune(&output, 2), 0);
    assert_eq!(std::fs::read(&record).unwrap(), bytes);
    assert_eq!(
        std::fs::metadata(&record).unwrap().modified().unwrap(),
        modified
    );
    // A pruned plan differs from any 1.2 plan and records the boundary.
    let pruned = registry::committed_history(&output, registry_scope()).unwrap();
    assert!(pruned.retention_boundary);
    assert_ne!(
        db::migration_plan_digest(&pruned).unwrap(),
        legacy_migration_plan_digest(&pruned)
    );
    let receipt = db::MigrationReceipt {
        retention_boundary: true,
        ..receipt
    };
    assert_eq!(
        serde_json::to_value(&receipt).unwrap()["retention_boundary"],
        true
    );
}

#[test]
fn retention_leaves_staging_orphans_and_legacy_untouched() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, legacy) = registry_fixture();
    // The oldest snapshot predates publication records.
    std::fs::remove_file(output.join(&legacy.snapshot).join("publication.json")).unwrap();
    let chain = retention_imports(&input, &output, 4);
    let orphan = retention_imports(&input, &output, 1).remove(0);
    std::fs::write(output.join("CURRENT"), &chain[3].snapshot).unwrap();
    for name in [".master-stage-x", ".master-sync-x", ".master-download-x"] {
        std::fs::create_dir(output.join(name)).unwrap();
    }
    assert_eq!(retention_prune(&output, 2), 2);
    for name in [
        ".master-stage-x",
        ".master-sync-x",
        ".master-download-x",
        legacy.snapshot.as_str(),
        orphan.snapshot.as_str(),
        chain[2].snapshot.as_str(),
        chain[3].snapshot.as_str(),
    ] {
        assert!(output.join(name).is_dir(), "{name}");
    }
    for pruned in &chain[..2] {
        assert!(!output.join(&pruned.snapshot).exists());
    }
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history.entries.len(), 2);
    assert!(history.retention_boundary && !history.legacy_boundary);
    // A chain that reaches a legacy snapshot inside the window prunes nothing.
    let (_root, input, output, legacy) = registry_fixture();
    std::fs::remove_file(output.join(&legacy.snapshot).join("publication.json")).unwrap();
    retention_imports(&input, &output, 2);
    for keep in [3, 5] {
        assert_eq!(retention_prune(&output, keep), 0);
    }
    assert_eq!(master_snapshot_directories(&output).len(), 3);
    assert!(!output.join("retention.json").exists());
    // Without a committed CURRENT there is nothing to prune.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(retention_prune(empty.path(), 2), 0);
    let writer = master::WriterLock::acquire(empty.path()).unwrap();
    for keep in [0, 1, 10_001] {
        assert!(registry::prune(&writer, empty.path(), keep).is_err());
    }
}

#[tokio::test]
async fn retention_history_pages_stop_at_boundary() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(6);
    assert_eq!(retention_prune(&output, 3), 3);
    let mut before = None::<String>;
    let mut seen = Vec::new();
    loop {
        let page = registry::history_page(&output, registry_scope(), 1, before.as_deref()).unwrap();
        seen.extend(page.entries.iter().map(|e| e.snapshot.clone()));
        match page.next_before {
            Some(next) => {
                assert!(page.has_more && !page.retention_boundary);
                before = Some(next);
            }
            None => {
                assert!(!page.has_more && page.retention_boundary);
                break;
            }
        }
    }
    assert_eq!(seen, [&chain[5], &chain[4], &chain[3]].map(String::clone));
    let last = registry::history_page(&output, registry_scope(), 1, Some(&chain[3])).unwrap();
    assert!(last.entries.is_empty() && !last.has_more && last.next_before.is_none());
    assert!(last.retention_boundary);
    assert!(matches!(
        registry::history_page(&output, registry_scope(), 1, Some(&chain[1])),
        Err(MasterError::NotFound)
    ));
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    let get = |query: String| {
        Request::get(format!("/api/v1/master-data/history{query}"))
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(get(format!("?before={}", chain[1])))
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    let response = app.clone().oneshot(get(String::new())).await.unwrap();
    assert_eq!(response.status(), 200);
    let page = body(response).await;
    assert_eq!(page["retention_boundary"], true);
    assert_eq!(page["entries"].as_array().unwrap().len(), 3);
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retention_by_hash_and_pinned_reads_return_404_for_pruned_content() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(4);
    let before = registry::history(&output, registry_scope(), 100).unwrap();
    let hash_of = |snapshot: &str| {
        before
            .entries
            .iter()
            .find(|e| e.snapshot == snapshot)
            .unwrap()
            .content_sha256
            .clone()
    };
    let (kept, pruned) = (chain[2].clone(), chain[1].clone());
    let (kept_hash, pruned_hash) = (hash_of(&kept), hash_of(&pruned));
    let table_sha = registry::digest(include_bytes!("../tests/fixtures/master-synthetic.json"));
    assert_eq!(retention_prune(&output, 2), 2);
    assert!(matches!(
        registry::manifest_by_hash(&output, registry_scope(), &pruned_hash),
        Err(MasterError::NotFound)
    ));
    assert!(registry::manifest_by_hash(&output, registry_scope(), &kept_hash).is_ok());
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(client(&f, cfg), "api".into(), "internal".into());
    for (path, expected) in [
        (format!("by-hash/{pruned_hash}/manifest"), 404),
        (format!("by-hash/{kept_hash}/manifest"), 200),
        (format!("by-hash/{pruned_hash}/bundle"), 404),
        (format!("by-hash/{kept_hash}/bundle"), 200),
        (format!("snapshots/{pruned}/manifest"), 404),
        (format!("snapshots/{kept}/manifest"), 200),
        (
            format!("snapshots/{pruned}/tables/MasterFixture/{table_sha}"),
            404,
        ),
        (
            format!("snapshots/{kept}/tables/MasterFixture/{table_sha}"),
            200,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/master-data/{path}"))
                    .header("authorization", "Bearer api")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected, "{path}");
    }
    assert!(f.received.lock().unwrap().is_empty());
}

#[test]
fn retention_config_bounds() {
    use crate::master_registry::Retention;
    for (keep, valid) in [
        (0, false),
        (1, false),
        (2, true),
        (10_000, true),
        (10_001, false),
    ] {
        assert_eq!(
            Retention {
                keep_snapshots: keep
            }
            .valid(),
            valid
        );
    }
    assert!(yaml_serde::from_str::<Retention>("keep_snapshots: 2\nextra: 1\n").is_err());
    assert!(yaml_serde::from_str::<Retention>("keep_snapshots: -1\n").is_err());
    let keep = |n| Some(Retention { keep_snapshots: n });
    let directory = tempfile::tempdir().unwrap();
    // Root profile: a directory and a writer in this process are both required.
    let mut cfg = config();
    cfg.master_retention = keep(20);
    assert!(cfg.validate().is_err());
    cfg.master_directory = Some(directory.path().join("master"));
    assert!(cfg.validate().is_err());
    let mut cfg = master_sync_config("http://127.0.0.1:9".into(), directory.path().join("master"));
    cfg.validate().unwrap();
    for (n, ok) in [(1, false), (2, true), (10_000, true), (10_001, false)] {
        cfg.master_retention = keep(n);
        assert_eq!(cfg.validate().is_ok(), ok, "{n}");
    }
    let mut cfg = remote_master_config_at("https://cdn.example.invalid", directory.path());
    cfg.master_retention = keep(2);
    let parsed = cfg.validate();
    cfg.master_retention = None;
    assert_eq!(parsed.is_ok(), cfg.validate().is_ok());
    // Registry owner: retention applies only where synchronization writes snapshots.
    let mut owner =
        registry_owner_config("http://127.0.0.1:9".into(), directory.path().join("owner"))
            .owner
            .unwrap();
    owner.retention = keep(2);
    assert!(crate::registry_owner::Worker::new(
        &owner,
        registry_scope(),
        directory.path().join("owner"),
        None
    )
    .is_ok());
    owner.retention = keep(1);
    assert!(crate::registry_owner::Worker::new(
        &owner,
        registry_scope(),
        directory.path().join("owner"),
        None
    )
    .is_err());
    owner.retention = keep(2);
    owner.source = None;
    owner.local_interval_seconds = Some(300);
    assert!(crate::registry_owner::Worker::new(
        &owner,
        registry_scope(),
        directory.path().join("owner"),
        None
    )
    .is_err());
    let parsed: crate::registry_owner::Config =
        yaml_serde::from_str("internal_token_env: X\nretention:\n  keep_snapshots: 5\n").unwrap();
    assert_eq!(parsed.retention.unwrap().keep_snapshots, 5);
    assert!(yaml_serde::from_str::<crate::registry_owner::Config>(
        "internal_token_env: X\nretention:\n  keep: 5\n"
    )
    .is_err());
}

#[test]
fn retention_crash_after_boundary_before_delete_is_readable() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(5);
    let hashes = registry::history(&output, registry_scope(), 100)
        .unwrap()
        .entries
        .iter()
        .map(|e| (e.snapshot.clone(), e.content_sha256.clone()))
        .collect::<BTreeMap<_, _>>();
    // An interrupted keep=2 pass: boundary durable, only the oldest candidate removed, and a
    // renamed directory whose removal never finished.
    std::fs::write(
        output.join("retention.json"),
        serde_json::to_vec(&json!({"schema_version":1,"boundary":chain[3]})).unwrap(),
    )
    .unwrap();
    std::fs::rename(output.join(&chain[0]), output.join(".master-pruned-x")).unwrap();
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[4], &chain[3]]);
    assert!(history.retention_boundary);
    let committed = registry::committed_history(&output, registry_scope()).unwrap();
    assert_eq!(committed.entries.len(), 2);
    assert!(registry::manifest_by_hash(&output, registry_scope(), &hashes[&chain[3]]).is_ok());
    // Candidates still on disk are beyond the boundary and no longer addressable.
    assert!(matches!(
        registry::manifest_by_hash(&output, registry_scope(), &hashes[&chain[2]]),
        Err(MasterError::NotFound)
    ));
    assert_eq!(retention_prune(&output, 2), 2);
    assert!(output.join(".master-pruned-x").is_dir());
    let mut kept = vec![chain[3].clone(), chain[4].clone()];
    kept.sort();
    assert_eq!(master_snapshot_directories(&output), kept);
    // Malformed records fail explicitly instead of widening or narrowing history.
    for record in [
        json!({"schema_version":1,"boundary":"../escape"}),
        json!({"schema_version":2,"boundary":chain[3]}),
        json!({"schema_version":1,"boundary":chain[3],"extra":1}),
    ] {
        std::fs::write(
            output.join("retention.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            registry::history(&output, registry_scope(), 100),
            Err(MasterError::Format)
        ));
    }
}

#[test]
fn retention_budget_spreads_large_backlog() {
    use crate::{master, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(8);
    let writer = master::WriterLock::acquire(&output).unwrap();
    for pass in 0..3 {
        assert_eq!(registry::prune_within(&writer, &output, 2, 2).unwrap(), 2);
        // Oldest first: the remaining candidates stay contiguous behind the boundary.
        for (index, snapshot) in chain.iter().enumerate() {
            assert_eq!(
                output.join(snapshot).exists(),
                index >= 2 * (pass + 1),
                "{pass} {index}"
            );
        }
        let history = registry::history(&output, registry_scope(), 100).unwrap();
        assert_eq!(history_snapshots(&history), [&chain[7], &chain[6]]);
        assert!(history.retention_boundary);
    }
    assert_eq!(registry::prune_within(&writer, &output, 2, 2).unwrap(), 0);
}

#[test]
fn retention_keep_increase_does_not_move_boundary_back() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, chain) = retention_chain(5);
    let writer = master::WriterLock::acquire(&output).unwrap();
    assert_eq!(registry::prune_within(&writer, &output, 2, 1).unwrap(), 1);
    let record = std::fs::read(output.join("retention.json")).unwrap();
    assert_eq!(registry::prune(&writer, &output, 5).unwrap(), 2);
    assert_eq!(
        std::fs::read(output.join("retention.json")).unwrap(),
        record
    );
    assert_eq!(
        registry::retention_boundary(&output).unwrap().as_deref(),
        Some(chain[3].as_str())
    );
    assert_eq!(master_snapshot_directories(&output).len(), 2);
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[4], &chain[3]]);
    // New publications move the boundary forward again.
    drop(writer);
    let newer = retention_imports(&input, &output, 1).remove(0);
    assert_eq!(retention_prune(&output, 2), 1);
    assert_eq!(
        registry::retention_boundary(&output).unwrap().as_deref(),
        Some(chain[4].as_str())
    );
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(
        history_snapshots(&history),
        [newer.snapshot.as_str(), chain[4].as_str()]
    );
}

#[test]
fn retention_reader_recovers_from_concurrent_prune() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(5);
    let hashes = registry::history(&output, registry_scope(), 100)
        .unwrap()
        .entries
        .iter()
        .map(|e| (e.snapshot.clone(), e.content_sha256.clone()))
        .collect::<BTreeMap<_, _>>();
    // A pass named C and renamed older directories away after the reader read no boundary.
    std::fs::write(
        output.join("retention.json"),
        serde_json::to_vec(&json!({"schema_version":1,"boundary":chain[2]})).unwrap(),
    )
    .unwrap();
    for snapshot in &chain[..2] {
        std::fs::rename(
            output.join(snapshot),
            output.join(format!(".master-pruned-{snapshot}")),
        )
        .unwrap();
    }
    let history =
        registry::history_page_with_boundary(&output, registry_scope(), 100, None, None).unwrap();
    assert_eq!(
        history_snapshots(&history),
        [&chain[4], &chain[3], &chain[2]]
    );
    assert!(history.retention_boundary && !history.has_more);
    let page =
        registry::history_page_with_boundary(&output, registry_scope(), 100, Some(&chain[3]), None)
            .unwrap();
    assert_eq!(history_snapshots(&page), [&chain[2]]);
    let at =
        registry::history_page_with_boundary(&output, registry_scope(), 100, Some(&chain[2]), None)
            .unwrap();
    assert!(at.entries.is_empty() && at.retention_boundary);
    assert!(matches!(
        registry::history_page_with_boundary(&output, registry_scope(), 100, Some(&chain[1]), None),
        Err(MasterError::NotFound)
    ));
    assert!(matches!(
        registry::manifest_by_hash_with_boundary(
            &output,
            registry_scope(),
            &hashes[&chain[0]],
            None
        ),
        Err(MasterError::NotFound)
    ));
    assert!(registry::manifest_by_hash_with_boundary(
        &output,
        registry_scope(),
        &hashes[&chain[2]],
        None
    )
    .is_ok());
    // A missing directory without boundary evidence is never presented as retention.
    std::fs::remove_file(output.join("retention.json")).unwrap();
    assert!(registry::history(&output, registry_scope(), 100).is_err());
    assert!(registry::committed_history(&output, registry_scope()).is_err());
}

#[cfg(unix)]
#[test]
fn retention_refuses_symlinked_predecessor() {
    use crate::{master, master_registry as registry};
    let (root, _input, output, chain) = retention_chain(5);
    let elsewhere = root.path().join("elsewhere");
    std::fs::rename(output.join(&chain[1]), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, output.join(&chain[1])).unwrap();
    let writer = master::WriterLock::acquire(&output).unwrap();
    assert!(registry::prune(&writer, &output, 2).is_err());
    assert!(elsewhere.join("publication.json").is_file());
    for snapshot in [&chain[0], &chain[2], &chain[3], &chain[4]] {
        assert!(output.join(snapshot).is_dir());
    }
    assert!(!output.join("retention.json").exists());
    assert!(crate::master::read_current(&output, Some("MasterFixture")).is_ok());
}

#[tokio::test]
async fn retention_migration_uses_retained_window() {
    use crate::{master_database as db, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(4);
    assert_eq!(retention_prune(&output, 2), 2);
    let history = registry::committed_history(&output, registry_scope()).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[3], &chain[2]]);
    assert!(history.retention_boundary && !history.has_more && !history.legacy_boundary);
    // Source verification passes before any connection is attempted: the failure that
    // follows is the unreachable database, never the source snapshot.
    let mut cfg = master_database_config();
    cfg.port = 9;
    cfg.timeout_seconds = 2;
    let result = db::migrate_history(&cfg, &output, registry_scope()).await;
    assert!(result.is_err());
    assert!(!matches!(result, Err(db::Error::Snapshot)));
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_migration_imports_retained_window() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::{master_database as db, master_registry as registry};
    use sqlx::{Connection, Row};
    let mut cfg = master_database_config();
    cfg.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.keep_snapshots = 10;
    let mut scope = registry_scope();
    scope.environment = format!("retention-{}", uuid::Uuid::new_v4().simple());
    let key = serde_json::to_string(&scope).unwrap();
    let (_root, input, source, _) = retention_chain(5);
    assert_eq!(retention_prune(&source, 3), 2);
    let chain = registry::committed_history(&source, scope.clone()).unwrap();
    assert_eq!(chain.entries.len(), 3);
    let receipt = db::migrate_history(&cfg, &source, scope.clone())
        .await
        .unwrap();
    assert!(receipt.changed && receipt.retention_boundary && !receipt.legacy_boundary);
    assert_eq!(receipt.publications, 3);
    assert_eq!(
        receipt.source_sha256,
        db::migration_plan_digest(&chain).unwrap()
    );
    let replay = db::migrate_history(&cfg, &source, scope.clone())
        .await
        .unwrap();
    assert!(!replay.changed && replay.retention_boundary);
    let mut conn = sqlx::PgConnection::connect_with(&cfg.options().unwrap())
        .await
        .unwrap();
    let rows = sqlx::query("SELECT content_hash,published_at::text AS at FROM public.sirius_master_history WHERE scope=$1 ORDER BY id DESC")
        .bind(&key).fetch_all(&mut conn).await.unwrap();
    assert_eq!(rows.len(), 3);
    for (row, entry) in rows.iter().zip(&chain.entries) {
        assert_eq!(row.get::<String, _>("content_hash"), entry.content_sha256);
        let at: String = row.get("at");
        let parsed = chrono::DateTime::parse_from_str(&at, "%Y-%m-%d %H:%M:%S%.f%#z").unwrap();
        assert_eq!(
            parsed.timestamp_micros(),
            entry.published_at.unwrap().timestamp_micros()
        );
    }
    // Pruning locally after migration changes the plan: a rerun is refused.
    retention_imports(&input, &source, 1);
    assert_eq!(retention_prune(&source, 3), 1);
    assert!(matches!(
        db::migrate_history(&cfg, &source, scope.clone()).await,
        Err(db::Error::Integrity)
    ));
}

#[tokio::test]
async fn retention_skips_when_writer_busy() {
    use crate::{master, master_registry as registry};
    let (_root, _input, output, _) = retention_chain(4);
    let keep = Some(registry::Retention { keep_snapshots: 2 });
    let busy = master::WriterLock::acquire(&output).unwrap();
    assert_eq!(registry::retain(&output, keep).await, None);
    assert_eq!(master_snapshot_directories(&output).len(), 4);
    drop(busy);
    assert_eq!(registry::retain(&output, None).await, None);
    assert_eq!(master_snapshot_directories(&output).len(), 4);
    assert_eq!(registry::retain(&output, keep).await, Some(2));
    assert_eq!(master_snapshot_directories(&output).len(), 2);
}

#[tokio::test]
async fn master_updater_prunes_after_settled_result_including_unchanged_cycles() {
    use crate::{master_registry::Retention, master_update::MasterUpdater};
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (mut manifest, decoder, bytes) = master_fixture();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let mut install = |version: &str| {
        manifest.version = version.into();
        std::fs::write(
            input.path().join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
    };
    install("fixture-v1");
    install("fixture-v2");
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![
        Reply::version(),
        Reply::version(),
        Reply::version(),
        Reply::version(),
    ])
    .await;
    let mut cfg = remote_master_config(&cdn, root.path());
    cfg.master_retention = Some(Retention { keep_snapshots: 2 });
    let c = client(&game, cfg.clone());
    let updater = MasterUpdater::new(&cfg, c.clone()).unwrap();
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["pruned_snapshots"], 1);
    let status = c.master_update_status().await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["result"]["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(root.path()).len(), 2);
    // Identical content installed locally twice more: an unchanged cycle converges too.
    install("master-fixture");
    install("master-fixture");
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "unchanged");
    assert_eq!(result["pruned_snapshots"], 2);
    assert_eq!(master_snapshot_directories(root.path()).len(), 2);
    // Without retention the result shape is that of 1.2.x.
    let mut plain = cfg.clone();
    plain.master_retention = None;
    let result = MasterUpdater::new(&plain, c.clone())
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert_eq!(result["action"], "unchanged");
    assert!(result.get("pruned_snapshots").is_none());
    assert_eq!(c.master_update_status().await["status"], "ready");
}

#[tokio::test]
async fn master_sync_prunes_owner_and_consumer_independently() {
    use crate::{master_registry as registry, master_sync::Syncer};
    let (_owner_root, input, owner, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(owner.clone());
    let app = api::router(
        client(&game, cfg),
        "owner-read".into(),
        "owner-admin".into(),
    );
    let (origin, server) = peer_http_server(app).await;
    let consumers = tempfile::tempdir().unwrap();
    let policy = master_sync_config(origin, consumers.path().join("unused"))
        .master_sync
        .unwrap();
    let pruning_dir = consumers.path().join("pruning");
    let keeping_dir = consumers.path().join("keeping");
    let pruning = Syncer::standalone(
        policy.clone(),
        registry_scope(),
        pruning_dir.clone(),
        Some(registry::Retention { keep_snapshots: 2 }),
    )
    .unwrap();
    let keeping = Syncer::standalone(policy, registry_scope(), keeping_dir.clone(), None).unwrap();
    let first = pruning.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert_eq!(first["pruned_snapshots"], 0);
    assert!(keeping
        .update_once()
        .await
        .unwrap()
        .get("pruned_snapshots")
        .is_none());
    let mut last = Value::Null;
    for _ in 0..3 {
        retention_imports(&input, &owner, 1);
        last = pruning.update_once().await.unwrap();
        assert_eq!(last["action"], "updated");
        let kept = keeping.update_once().await.unwrap();
        assert_eq!(kept["action"], "updated");
        assert!(kept.get("pruned_snapshots").is_none());
    }
    assert_eq!(last["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(&pruning_dir).len(), 2);
    assert_eq!(master_snapshot_directories(&keeping_dir).len(), 4);
    assert_eq!(master_snapshot_directories(&owner).len(), 4);
    // The owner's own retention never reaches a consumer that keeps everything.
    assert_eq!(retention_prune(&owner, 2), 2);
    assert_eq!(keeping.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(master_snapshot_directories(&keeping_dir).len(), 4);
    // The snapshot a new owner publication replaced stays readable for pinned consumers.
    let replaced = registry::current_snapshot(&owner).unwrap();
    retention_imports(&input, &owner, 1);
    assert_eq!(retention_prune(&owner, 2), 1);
    let table_sha = registry::digest(include_bytes!("../tests/fixtures/master-synthetic.json"));
    assert!(registry::table(
        &owner,
        crate::region::Region::Jp,
        &replaced,
        "MasterFixture",
        &table_sha
    )
    .is_ok());
    let synced = pruning.update_once().await.unwrap();
    assert_eq!(synced["action"], "updated");
    assert_eq!(synced["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(&pruning_dir).len(), 2);
    server.abort();
}
fn dockerfile_stage<'a>(dockerfile: &'a str, header: &str) -> &'a str {
    let start = dockerfile
        .find(&format!("{header}\n"))
        .unwrap_or_else(|| panic!("missing stage {header}"));
    let body = &dockerfile[start + header.len()..];
    body.find("\nFROM ").map_or(body, |end| &body[..end])
}
#[test]
fn dockerfile_caches_dependencies_before_sources() {
    let dockerfile = &lf(include_str!("../Dockerfile"));
    assert!(!dockerfile.contains("COPY . ."));
    let chef = dockerfile_stage(dockerfile, "FROM rust:1.96-alpine AS chef");
    assert!(chef.contains("cargo install cargo-chef --version 0.1.78 --locked"));
    let planner = dockerfile_stage(dockerfile, "FROM chef AS planner");
    // Without build.rs the recipe has no build script and cook skips the build-dependencies.
    assert!(planner.contains("COPY Cargo.toml Cargo.lock build.rs ./"));
    assert!(planner.contains("cargo chef prepare --recipe-path recipe.json"));
    let builder = dockerfile_stage(dockerfile, "FROM chef AS builder");
    let at = |needle: &str| {
        builder
            .find(needle)
            .unwrap_or_else(|| panic!("builder lacks {needle}"))
    };
    let cook = at("RUN cargo chef cook --release --locked --recipe-path recipe.json");
    let build = at("RUN cargo build --release --locked");
    for input in [
        "COPY Cargo.toml Cargo.lock build.rs ./",
        "COPY src ./src",
        "COPY protocol ./protocol",
        "COPY LICENSE* ./",
    ] {
        assert!(cook < at(input) && at(input) < build, "{input}");
    }
    // VERSION stays out of the cooked layer and is still checked before the real build.
    let version = at("ARG VERSION=dev");
    let check = at("grep -Fx \"version = \\\"${VERSION#v}\\\"\" Cargo.toml");
    assert!(cook < version && version < check && check < build);
    let runtime = dockerfile_stage(dockerfile, "FROM alpine:3.24");
    for line in [
        "RUN apk add --no-cache ca-certificates tzdata git openssh-keygen",
        "COPY --from=builder /app/LICENSE* /usr/share/licenses/sirius-api-proxy/",
        "COPY --from=builder /app/target/release/sirius-api-proxy /usr/local/bin/sirius-api-proxy",
        "COPY --from=builder /app/protocol /app/protocol",
        "USER sirius",
    ] {
        assert!(runtime.contains(line), "{line}");
    }
    // The context is a whitelist, so local configuration and secrets never reach the builder.
    let ignore = lf(include_str!("../.dockerignore"));
    let entries: Vec<&str> = ignore.lines().collect();
    assert_eq!(entries.first(), Some(&"**"));
    for input in [
        "!Cargo.toml",
        "!Cargo.lock",
        "!build.rs",
        "!src/**",
        "!protocol/**",
        "!LICENSE*",
    ] {
        assert!(entries.contains(&input), "{input}");
    }
}

#[test]
fn health_uptime_counts_from_first_mark_and_never_decreases() {
    api::mark_started();
    let started = api::started_at();
    api::mark_started();
    assert_eq!(api::started_at(), started);
    let t = std::time::Instant::now();
    assert_eq!(api::uptime_secs_between(t, t + Duration::from_secs(90)), 90);
    assert_eq!(
        api::uptime_secs_between(t, t + Duration::from_millis(1999)),
        1
    );
    assert_eq!(api::uptime_secs_between(t + Duration::from_secs(5), t), 0);
    let first = api::health_body("x").0["uptime_secs"].as_u64().unwrap();
    let second = api::health_body("x").0["uptime_secs"].as_u64().unwrap();
    assert!(second >= first);
}

fn compression_on() -> Option<crate::http_compression::Config> {
    Some(crate::http_compression::Config { enabled: true })
}
/// A JSON string document of exactly `len` bytes.
fn compression_json(len: usize) -> Vec<u8> {
    let mut bytes = vec![b'"'];
    bytes.extend((0..len - 2).map(|i| b"sirius-master-row-"[i % 18]));
    bytes.push(b'"');
    bytes
}
fn canned(
    status: u16,
    headers: &[(&'static str, &'static str)],
    body: Vec<u8>,
) -> axum::routing::MethodRouter {
    let headers = headers.to_vec();
    let body = Bytes::from(body);
    axum::routing::get(move || {
        let (headers, body) = (headers.clone(), body.clone());
        async move {
            let mut response = axum::http::Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            response.body(axum::body::Body::from(body)).unwrap()
        }
    })
}
const COMPRESSION_PATHS: [&str; 8] = [
    "/json",
    "/small",
    "/threshold",
    "/missing",
    "/unavailable",
    "/tar",
    "/encoded",
    "/not-modified",
];
fn compression_test_router() -> axum::Router {
    const JSON: (&str, &str) = ("content-type", "application/json");
    axum::Router::new()
        .route(
            "/json",
            canned(
                200,
                &[
                    JSON,
                    ("etag", "\"fixture-etag\""),
                    ("content-length", "65536"),
                    ("x-master-version", "fixture-v1"),
                ],
                compression_json(65536),
            ),
        )
        .route("/small", canned(200, &[JSON], compression_json(1023)))
        .route("/threshold", canned(200, &[JSON], compression_json(1024)))
        .route("/missing", canned(404, &[JSON], compression_json(2048)))
        .route("/unavailable", canned(503, &[JSON], compression_json(2048)))
        .route(
            "/tar",
            canned(
                200,
                &[
                    ("content-type", "application/x-tar"),
                    ("content-length", "2048"),
                ],
                vec![0; 2048],
            ),
        )
        .route(
            "/encoded",
            canned(
                200,
                &[JSON, ("content-encoding", "gzip")],
                compression_json(2048),
            ),
        )
        .route(
            "/not-modified",
            canned(304, &[JSON, ("etag", "\"fixture-etag\"")], Vec::new()),
        )
}
/// Sends `method path` with `headers`; answers (status, headers, raw body bytes).
async fn negotiated(
    app: &axum::Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}
/// The representation bytes: decodes gzip/zstd, identity otherwise.
fn decoded(headers: &axum::http::HeaderMap, bytes: &[u8]) -> Vec<u8> {
    use std::io::Read;
    match headers.get("content-encoding").map(|v| v.to_str().unwrap()) {
        None => bytes.to_vec(),
        Some("gzip") => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(bytes)
                .read_to_end(&mut out)
                .unwrap();
            out
        }
        Some("zstd") => zstd::decode_all(bytes).unwrap(),
        Some(other) => panic!("unexpected content-encoding {other}"),
    }
}
fn varies_on_encoding(headers: &axum::http::HeaderMap) -> bool {
    let vary = headers.get_all("vary").iter().collect::<Vec<_>>();
    assert!(vary.len() <= 1, "duplicate Vary: {vary:?}");
    vary.first()
        .is_some_and(|v| v.to_str().unwrap().eq_ignore_ascii_case("accept-encoding"))
}
/// A registry fixture whose single table is replaced by a >= 64 KiB JSON array with a matching
/// tables.json index, so the served bytes cross the compression threshold.
fn large_registry_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    crate::master::ImportReceipt,
    Vec<u8>,
) {
    let (root, _input, output, receipt) = registry_fixture();
    let rows = (0..2000)
        .map(|i| json!({"id": i, "name": format!("fixture-row-{i}"), "value": i * 7}))
        .collect::<Vec<_>>();
    let table = serde_json::to_vec(&rows).unwrap();
    assert!(table.len() >= 64 * 1024);
    let snapshot = output.join(&receipt.snapshot);
    std::fs::write(snapshot.join("MasterFixture.json"), &table).unwrap();
    let mut index: crate::master_registry::Inventory =
        serde_json::from_slice(&std::fs::read(snapshot.join("tables.json")).unwrap()).unwrap();
    index.files = vec![crate::master_registry::file(
        "MasterFixture.json".into(),
        &table,
    )];
    std::fs::write(
        snapshot.join("tables.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    (root, output, receipt, table)
}

#[tokio::test]
async fn http_compression_layer_negotiates_gzip_zstd_and_identity() {
    let app = crate::http_compression::wrap(compression_test_router(), compression_on().as_ref());
    let original = compression_json(65536);
    for (accept, expected) in [
        (None, None),
        (Some("gzip"), Some("gzip")),
        (Some("zstd"), Some("zstd")),
        (Some("gzip, zstd"), Some("zstd")),
        (Some("gzip;q=1, zstd;q=0.5"), Some("gzip")),
        (Some("br"), None),
        (Some("*"), None),
        (Some("gzip;q=0"), None),
        (Some("identity"), None),
    ] {
        let headers = accept
            .map(|a| vec![("accept-encoding", a)])
            .unwrap_or_default();
        let (status, headers, bytes) = negotiated(&app, "GET", "/json", &headers).await;
        assert_eq!(status, 200);
        assert_eq!(
            headers.get("content-encoding").map(|v| v.to_str().unwrap()),
            expected,
            "{accept:?}"
        );
        assert_eq!(decoded(&headers, &bytes), original, "{accept:?}");
        assert!(varies_on_encoding(&headers), "{accept:?}");
        assert_eq!(headers["x-master-version"], "fixture-v1");
        assert_eq!(headers["content-type"], "application/json");
        if expected.is_some() {
            assert!(headers.get("content-length").is_none());
            assert_eq!(headers["etag"], "W/\"fixture-etag\"");
            assert!(bytes.len() < original.len() / 4);
        } else {
            assert_eq!(bytes, original);
            assert_eq!(headers["content-length"], "65536");
            assert_eq!(headers["etag"], "\"fixture-etag\"");
        }
    }
    // The threshold is inclusive.
    let (_, headers, bytes) =
        negotiated(&app, "GET", "/threshold", &[("accept-encoding", "gzip")]).await;
    assert_eq!(headers["content-encoding"], "gzip");
    assert_eq!(decoded(&headers, &bytes), compression_json(1024));
}

#[tokio::test]
async fn http_compression_skips_small_errors_non_json_and_conditional() {
    let app = crate::http_compression::wrap(compression_test_router(), compression_on().as_ref());
    let gzip = [("accept-encoding", "gzip, zstd")];
    let (status, headers, bytes) = negotiated(&app, "GET", "/small", &gzip).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(bytes, compression_json(1023));
    assert!(varies_on_encoding(&headers));
    for (path, code) in [("/missing", 404), ("/unavailable", 503)] {
        let (status, headers, bytes) = negotiated(&app, "GET", path, &gzip).await;
        assert_eq!(status, code);
        assert!(headers.get("content-encoding").is_none(), "{path}");
        assert!(headers.get("vary").is_none(), "{path}");
        assert_eq!(bytes, compression_json(2048));
    }
    // Bundles keep their exact length and are never negotiated.
    let (status, headers, bytes) = negotiated(&app, "GET", "/tar", &gzip).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none());
    assert!(headers.get("vary").is_none());
    assert_eq!(headers["content-length"], "2048");
    assert_eq!(bytes, vec![0; 2048]);
    // Already-encoded bodies are passed through untouched.
    let (status, headers, bytes) = negotiated(&app, "GET", "/encoded", &gzip).await;
    assert_eq!(status, 200);
    assert_eq!(
        headers
            .get_all("content-encoding")
            .iter()
            .collect::<Vec<_>>(),
        ["gzip"]
    );
    assert_eq!(bytes, compression_json(2048));
    // 304: empty, identity, strong validator, still varies.
    let (status, headers, bytes) = negotiated(&app, "GET", "/not-modified", &gzip).await;
    assert_eq!(status, 304);
    assert!(bytes.is_empty());
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers["etag"], "\"fixture-etag\"");
    assert!(varies_on_encoding(&headers));
    // HEAD is answered normally, without a body.
    let (status, _, bytes) = negotiated(&app, "HEAD", "/json", &gzip).await;
    assert_eq!(status, 200);
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn http_compression_disabled_is_byte_identical() {
    let plain = compression_test_router();
    let off = crate::http_compression::Config { enabled: false };
    for app in [
        crate::http_compression::wrap(compression_test_router(), None),
        crate::http_compression::wrap(compression_test_router(), Some(&off)),
    ] {
        for path in COMPRESSION_PATHS {
            for accept in [vec![], vec![("accept-encoding", "gzip, zstd")]] {
                let expected = negotiated(&plain, "GET", path, &accept).await;
                let actual = negotiated(&app, "GET", path, &accept).await;
                assert!(actual.1.get("vary").is_none(), "{path}");
                assert_eq!(actual, expected, "{path}");
            }
        }
    }
}

#[tokio::test]
async fn public_api_compression_routing_and_conditional_revalidation() {
    use crate::{deployment::DeploymentConfig, region::Region};
    let (_root, output, receipt, table) = large_registry_fixture();
    let sha = crate::master_registry::digest(&table);
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(output);
    cfg.http_compression = compression_on();
    // Every route below is served locally; the configured game endpoint is never contacted.
    let app = DeploymentConfig::Single(Box::new(cfg))
        .prepare()
        .unwrap()
        .router;
    let public = ("authorization", "Bearer public-jp");
    let pinned = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{sha}",
        receipt.snapshot
    );
    for (path, coding) in [
        (pinned.as_str(), "gzip"),
        ("/api/v1/master-data/tables/MasterFixture", "zstd"),
    ] {
        let (status, headers, bytes) =
            negotiated(&app, "GET", path, &[public, ("accept-encoding", coding)]).await;
        assert_eq!(status, 200, "{path}");
        assert_eq!(headers["content-encoding"], coding);
        assert_eq!(decoded(&headers, &bytes), table);
        assert!(headers.get("content-length").is_none());
        assert!(varies_on_encoding(&headers));
        assert_eq!(headers["x-master-version"], "fixture-v1");
        let weak = format!("W/\"{sha}\"");
        assert_eq!(headers["etag"], weak.as_str());
        // The weak validator revalidates; the empty 304 keeps the strong tag.
        let (status, headers, bytes) = negotiated(
            &app,
            "GET",
            path,
            &[
                public,
                ("accept-encoding", coding),
                ("if-none-match", &weak),
            ],
        )
        .await;
        assert_eq!(status, 304, "{path}");
        assert!(bytes.is_empty());
        assert!(headers.get("content-encoding").is_none());
        assert_eq!(headers["etag"], format!("\"{sha}\"").as_str());
        assert!(varies_on_encoding(&headers));
        // A client without Accept-Encoding sees 1.2.x bytes and the strong tag.
        let (status, headers, bytes) = negotiated(&app, "GET", path, &[public]).await;
        assert_eq!(status, 200);
        assert!(headers.get("content-encoding").is_none());
        assert_eq!(bytes, table);
        assert_eq!(headers["etag"], format!("\"{sha}\"").as_str());
        assert!(varies_on_encoding(&headers));
    }
    let manifest = "/api/v1/master-data/manifest";
    let (status, headers, bytes) = negotiated(
        &app,
        "GET",
        manifest,
        &[public, ("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(status, 200);
    assert!(varies_on_encoding(&headers));
    let published: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&decoded(&headers, &bytes)).unwrap();
    assert_eq!(published.files[0].sha256, sha);
    let etag = headers["etag"].to_str().unwrap();
    assert_eq!(
        negotiated(&app, "GET", manifest, &[public, ("if-none-match", etag)])
            .await
            .0,
        304
    );
    // Bundles stay identity with an exact length.
    let (status, headers, bytes) = negotiated(
        &app,
        "GET",
        "/api/v1/master-data/bundle",
        &[public, ("accept-encoding", "gzip, zstd")],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "application/x-tar");
    assert!(headers.get("content-encoding").is_none());
    assert!(headers.get("vary").is_none());
    assert_eq!(headers["content-length"], bytes.len().to_string().as_str());
    // Unauthenticated requests never cost encoder work.
    let (status, headers, _) = negotiated(
        &app,
        "GET",
        "/api/v1/master-data/tables/MasterFixture",
        &[("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(status, 401);
    assert!(headers.get("content-encoding").is_none());
    assert!(headers.get("vary").is_none());
    // Health and internal routes are never wrapped.
    for (path, token) in [
        ("/health", None),
        ("/internal/v1/nodes", Some("Bearer internal-jp")),
        ("/internal/v1/accounts", Some("Bearer internal-jp")),
        ("/internal/v1/protocol", Some("Bearer internal-jp")),
    ] {
        let mut headers = vec![("accept-encoding", "gzip, zstd")];
        headers.extend(token.map(|t| ("authorization", t)));
        let (status, headers, _) = negotiated(&app, "GET", path, &headers).await;
        assert_eq!(status, 200, "{path}");
        assert!(headers.get("content-encoding").is_none(), "{path}");
        assert!(headers.get("vary").is_none(), "{path}");
    }
}

#[tokio::test]
async fn multi_region_compression_is_root_only_and_peer_stays_identity() {
    use crate::{
        deployment::{DeploymentConfig, MultiConfig},
        error::AppError,
        region::Region,
    };
    let mut jp = regional_config(Region::Jp);
    let peer = format!("SIRIUS_TEST_PEER_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&peer, "compression-peer");
    jp.peer_token_env = Some(peer);
    let identity = GameClient::new(jp.clone())
        .unwrap()
        .peer_identity()
        .unwrap();
    let mut m = MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: compression_on(),
        listen: "127.0.0.1:0".parse().unwrap(),
        regions: BTreeMap::from([
            ("jp".into(), jp),
            ("hk".into(), regional_config(Region::Hk)),
        ]),
    };
    let app = DeploymentConfig::Multi(Box::new(m.clone()))
        .prepare()
        .unwrap()
        .router;
    for region in ["jp", "hk"] {
        let (status, headers, bytes) = negotiated(
            &app,
            "GET",
            &format!("/api/v1/{region}/regions"),
            &[
                ("authorization", &format!("Bearer public-{region}")),
                ("accept-encoding", "gzip"),
            ],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-encoding"], "gzip");
        assert!(varies_on_encoding(&headers));
        let body: Value = serde_json::from_slice(&decoded(&headers, &bytes)).unwrap();
        assert_eq!(body["selected"], region);
    }
    // The peer wire stays identity for 1.2.x callers: a mismatched identity is answered
    // locally without any game call.
    let mut identity = identity;
    identity.protocol_sha256 = "0".repeat(64);
    let payload = peer_request(identity, json!({"type":"version"}));
    let response = app
        .clone()
        .oneshot(
            Request::post("/internal/v1/jp/peer/query")
                .header("authorization", "Bearer compression-peer")
                .header("content-type", "application/json")
                .header("accept-encoding", "gzip, zstd")
                .body(axum::body::Body::from(
                    serde_json::to_vec(&payload).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("content-encoding").is_none());
    assert!(response.headers().get("vary").is_none());
    assert_eq!(
        body(response).await["outcome"]["kind"]["type"],
        "identity_mismatch"
    );
    // A region-level setting is rejected; the setting is deployment-wide.
    m.regions.get_mut("hk").unwrap().http_compression = compression_on();
    match DeploymentConfig::Multi(Box::new(m)).validate() {
        Err(AppError::Config(message)) => assert!(message.contains("http_compression")),
        _ => panic!("region-level http_compression must be rejected"),
    }
}

#[tokio::test]
async fn standalone_registry_compression_public_only() {
    let (_root, source, receipt, table) = large_registry_fixture();
    let sha = crate::master_registry::digest(&table);
    let mut cfg = standalone_registry_config(source.clone());
    cfg.http_compression = compression_on();
    let app = cfg.prepare().unwrap().router;
    let read = ("authorization", "Bearer owner-read");
    let zstd = ("accept-encoding", "zstd");
    let (status, headers, bytes) =
        negotiated(&app, "GET", "/api/v1/master-data/manifest", &[read, zstd]).await;
    assert_eq!(status, 200);
    assert!(varies_on_encoding(&headers));
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&decoded(&headers, &bytes)).unwrap();
    assert_eq!(manifest.snapshot, receipt.snapshot);
    let (status, headers, bytes) = negotiated(
        &app,
        "GET",
        &format!(
            "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{sha}",
            manifest.snapshot
        ),
        &[read, zstd],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-encoding"], "zstd");
    assert_eq!(headers["etag"], format!("W/\"{sha}\"").as_str());
    assert_eq!(decoded(&headers, &bytes), table);
    let (status, headers, bytes) =
        negotiated(&app, "GET", "/api/v1/master-data/bundle", &[read, zstd]).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers["content-length"], bytes.len().to_string().as_str());
    let (status, headers, _) = negotiated(&app, "GET", "/health", &[zstd]).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none() && headers.get("vary").is_none());
    // The real consumer sends no Accept-Encoding, receives identity and installs exactly.
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let consumer_config = master_sync_config(origin, consumer.path().join("master"));
    let sync = crate::master_sync::Syncer::new(
        &consumer_config,
        GameClient::new(consumer_config.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    assert_eq!(
        crate::master::read_current(&consumer.path().join("master"), Some("MasterFixture"))
            .unwrap()
            .bytes,
        table
    );
    server.abort();
    // Internal owner routes stay identity.
    let mut owner = registry_owner_config("http://127.0.0.1:1".into(), source);
    owner.http_compression = compression_on();
    let app = owner.prepare().unwrap().router;
    let (status, headers, _) = negotiated(
        &app,
        "GET",
        "/internal/v1/master-data/updater",
        &[("authorization", "Bearer registry-admin"), zstd],
    )
    .await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none() && headers.get("vary").is_none());
}

#[test]
fn http_compression_config_is_strict() {
    use crate::deployment::DeploymentConfig;
    let single = lf(include_str!("../sirius-api-config.example.yaml"));
    let multi = lf(include_str!("../sirius-multi-region-config.example.yaml"));
    let registry = lf(include_str!("../docs/examples/master-registry.yaml"));
    let with = |base: &str, block: &str| format!("{base}\n{block}");
    for enabled in [true, false] {
        let block = format!("http_compression:\n  enabled: {enabled}\n");
        let DeploymentConfig::Single(c) = DeploymentConfig::parse(&with(&single, &block)).unwrap()
        else {
            panic!("single-region example");
        };
        assert_eq!(c.http_compression.unwrap().enabled, enabled);
        let DeploymentConfig::Multi(m) = DeploymentConfig::parse(&with(&multi, &block)).unwrap()
        else {
            panic!("multi-region example");
        };
        assert_eq!(m.http_compression.unwrap().enabled, enabled);
        let r: crate::registry_service::Config =
            yaml_serde::from_str(&with(&registry, &block)).unwrap();
        assert_eq!(r.http_compression.unwrap().enabled, enabled);
    }
    for block in [
        "http_compression:\n  enabled: true\n  level: 9\n",
        "http_compression: {}\n",
        "http_compression:\n  enabled: \"true\"\n",
        "http_compression: true\n",
    ] {
        assert!(
            DeploymentConfig::parse(&with(&single, block)).is_err(),
            "{block}"
        );
        assert!(
            DeploymentConfig::parse(&with(&multi, block)).is_err(),
            "{block}"
        );
        assert!(
            yaml_serde::from_str::<crate::registry_service::Config>(&with(&registry, block))
                .is_err(),
            "{block}"
        );
    }
}

#[tokio::test]
async fn no_request_body_decompression() {
    use std::io::Write;
    let gzip = |bytes: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    let cfg = master_sync_config(
        "http://127.0.0.1:9".into(),
        tempfile::tempdir().unwrap().keep(),
    );
    let compression = compression_on();
    let app = crate::error::json_client_errors(api::router_at(
        GameClient::new(cfg).unwrap(),
        "api".into(),
        "internal".into(),
        "/api/v1",
        "/internal/v1",
        compression.as_ref(),
    ));
    let hint =
        serde_json::to_vec(&json!({"scope":registry_scope(),"content_sha256":"0".repeat(64)}))
            .unwrap();
    let bomb = gzip(&vec![b' '; 1024 * 1024]);
    assert!(bomb.len() < 4096);
    let send = |body: Vec<u8>, encoded: bool| {
        let mut request = Request::post("/internal/v1/master-data/sync")
            .header("authorization", "Bearer internal")
            .header("content-type", "application/json");
        if encoded {
            request = request.header("content-encoding", "gzip");
        }
        app.clone()
            .oneshot(request.body(axum::body::Body::from(body)).unwrap())
    };
    // The plain hint is accepted; its gzip form and a small bomb are never inflated.
    assert_eq!(send(hint.clone(), false).await.unwrap().status(), 202);
    for encoded in [gzip(&hint), bomb] {
        let response = send(encoded, true).await.unwrap();
        assert_eq!(response.status(), 400);
        assert!(response.headers().get("content-encoding").is_none());
        assert_eq!(body(response).await["code"], "invalid_request");
    }
}

#[tokio::test]
async fn json_client_errors_drops_content_encoding() {
    let app = crate::error::json_client_errors(axum::Router::new().route(
        "/encoded",
        canned(
            404,
            &[("content-type", "text/plain"), ("content-encoding", "gzip")],
            b"not json".to_vec(),
        ),
    ));
    let (status, headers, bytes) = negotiated(&app, "GET", "/encoded", &[]).await;
    assert_eq!(status, 404);
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"error":"not found","code":"not_found"})
    );
}

// Per-stage latency measurement (manual; never asserts timings).
//
// Run with `cargo test --release --locked perf_stages -- --ignored --nocapture
// --test-threads=1`. Numbers depend on the host and are not recorded in the repository.
// Deliberately excluded: loopback HTTP/2 end to end (scheduler and loopback noise; functional
// tests cover the behavior), response compression (a tower layer inside that round trip), live
// game or CDN traffic, PostgreSQL and Redis (they would measure a server and the network), and
// production stage tracing or metrics, which would need configuration and log-field review.

/// Samples until `min_samples` and 500 ms are both reached (at most 10 000 samples) and prints
/// min, median and p90. `input` runs outside the timed region, and so does dropping the output.
/// `bytes` is the payload the stage handles (the inflated JSON for gunzip); 0 prints no rate.
fn perf_measure<I, O>(
    label: &str,
    bytes: usize,
    min_samples: usize,
    mut input: impl FnMut() -> I,
    mut run: impl FnMut(I) -> O,
) {
    use std::{
        hint::black_box,
        time::{Duration, Instant},
    };
    // Slow stages (few samples) warm up once; fast stages three times.
    for _ in 0..if min_samples <= 3 { 1 } else { 3 } {
        black_box(run(black_box(input())));
    }
    let mut samples = Vec::new();
    let mut total = Duration::ZERO;
    while samples.len() < 10_000
        && (samples.len() < min_samples || total < Duration::from_millis(500))
    {
        let value = black_box(input());
        let started = Instant::now();
        let output = black_box(run(value));
        let elapsed = started.elapsed();
        drop(output);
        samples.push(elapsed);
        total += elapsed;
    }
    samples.sort();
    let micros = |d: Duration| d.as_secs_f64() * 1e6;
    let median = samples[samples.len() / 2];
    let p90 = samples[(samples.len() * 9 / 10).min(samples.len() - 1)];
    let rate = if bytes > 0 {
        format!(
            "{:>9.1}",
            bytes as f64 / (1 << 20) as f64 / median.as_secs_f64()
        )
    } else {
        format!("{:>9}", "-")
    };
    println!(
        "{label:<64} {:>6} {bytes:>10} {:>11.1} {:>11.1} {:>11.1} {rate}",
        samples.len(),
        micros(samples[0]),
        micros(median),
        micros(p90),
    );
}

/// A deterministic Master-like JSON array of about `bytes` bytes. A seeded xorshift token per
/// row keeps gzip from compressing it far better than real tables do.
fn perf_table(bytes: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = b"[".to_vec();
    let mut i = 0u64;
    while out.len() < bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        if i > 0 {
            out.push(b',');
        }
        let id = seed * 1_000_000 + i;
        out.extend(
            format!(
                r#"{{"id":{id},"name":"fixture 中文 {i}","assetBundleName":"{state:016x}","startAt":"17000000000{i}","rewards":[{{"type":1,"id":{id},"count":3}}],"flags":[true,false],"rate":1.5}}"#
            )
            .bytes(),
        );
        i += 1;
    }
    out.push(b']');
    out
}

/// Repeats every array that has no array above it to 100 elements, so ranking and
/// announcement lists grow while nested lists stay at one element (no exponential growth).
fn perf_widen(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .flat_map(|item| std::iter::repeat_n(item, 100))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name, perf_widen(value)))
                .collect(),
        ),
        other => other,
    }
}

#[test]
#[ignore = "manual per-stage latency measurement; run with --release -- --ignored --nocapture"]
fn perf_stages() {
    use crate::{
        master::{Entry, MasterDecoder},
        master_registry as registry,
        protocol::{ProtocolBundle, ProtocolStatus},
        region::Region,
        rijndael::Rijndael256,
        routes::{EVENT_RANKING, GLOBAL_ROUTES, ROUTES},
    };
    use std::{hint::black_box, io::Read};
    let none = || ();
    println!(
        "sirius-api-proxy {} perf_stages: debug_assertions={} parallelism={}",
        env!("CARGO_PKG_VERSION"),
        cfg!(debug_assertions),
        std::thread::available_parallelism().map_or(0, |n| n.get()),
    );
    if cfg!(debug_assertions) {
        println!("debug build: numbers are not representative, use --release");
    }
    println!(
        "{:<64} {:>6} {:>10} {:>11} {:>11} {:>11} {:>9}",
        "stage", "n", "bytes", "min_us", "median_us", "p90_us", "MiB/s"
    );

    // Master import, stage by stage, on a table the size of the largest real one. The encrypted
    // file is built backwards from decryption, so every stage runs on valid input.
    let large = perf_table(1536 * 1024, 1);
    let encrypted = encrypted_master_body(&large);
    let key: [u8; 32] = std::array::from_fn(|i| i as u8);
    let iv = [0u8; 32];
    let cipher = Rijndael256::new(&key);
    let plaintext = cipher.decrypt(&encrypted[32..], &iv).unwrap();
    let compressed = &plaintext[32..];
    let entry = Entry {
        name: "MasterPerfLarge.bin".into(),
        size: encrypted.len() as u64,
        hash: registry::digest(&encrypted),
    };
    let decoder = MasterDecoder::new(&key, iv);
    assert_eq!(decoder.decode(&entry, &encrypted).unwrap(), large);
    perf_measure("master.sha256", encrypted.len(), 20, none, |_| {
        <sha2::Sha256 as sha2::Digest>::digest(black_box(&encrypted))
    });
    // Paid once per MasterDecoder: the key schedule rebuilds the S-boxes each time.
    perf_measure("master.rijndael_key_schedule", 0, 20, none, |_| {
        Rijndael256::new(black_box(&key))
    });
    perf_measure(
        "master.rijndael_cbc",
        encrypted.len() - 32,
        20,
        none,
        |_| cipher.decrypt(black_box(&encrypted[32..]), &iv),
    );
    perf_measure("master.gunzip", large.len(), 20, none, |_| {
        // Bounded like MasterDecoder::decode (64 MiB limit plus one byte).
        let mut json = Vec::new();
        flate2::read::GzDecoder::new(black_box(compressed))
            .take(64 * 1024 * 1024 + 1)
            .read_to_end(&mut json)
            .unwrap();
        json
    });
    perf_measure("master.json_value", large.len(), 20, none, |_| {
        serde_json::from_slice::<Value>(black_box(&large)).unwrap()
    });
    perf_measure("master.json_validate", large.len(), 20, none, |_| {
        crate::master::validate_json(black_box(&large)).unwrap()
    });
    perf_measure("master.decode", encrypted.len(), 20, none, |_| {
        decoder.decode(&entry, black_box(&encrypted)).unwrap()
    });

    // Snapshot install and reads: one 1.5 MiB table plus 40 of 240 KiB (about 11 MiB, like the
    // real data). Each install sample gets a fresh directory; creating and removing it is untimed.
    let mut tables = vec![("MasterPerfLarge".to_owned(), large.clone())];
    tables.extend((0..40).map(|i| (format!("MasterPerf{i:02}"), perf_table(240 * 1024, i + 2))));
    let tables: Vec<(&str, &[u8])> = tables
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    let total: usize = tables.iter().map(|(_, bytes)| bytes.len()).sum();
    perf_measure(
        "master.install_snapshot",
        total,
        3,
        || tempfile::tempdir().unwrap(),
        |temp| {
            install_plain_master(&temp.path().join("master"), "perf-v1", None, &tables);
            temp
        },
    );
    let installed = tempfile::tempdir().unwrap();
    let dir = installed.path().join("master");
    install_plain_master(&dir, "perf-v1", None, &tables);
    let snapshot = registry::current_snapshot(&dir).unwrap();
    let digest = registry::digest(&large);
    assert_eq!(
        crate::master::read_current_in(&dir, Some("MasterPerfLarge"), Region::Jp)
            .unwrap()
            .bytes,
        large
    );
    assert_eq!(
        registry::table(&dir, Region::Jp, &snapshot, "MasterPerfLarge", &digest)
            .unwrap()
            .bytes,
        large
    );
    let status = crate::master::read_current_in(&dir, None, Region::Jp).unwrap();
    perf_measure(
        "master.read_current_status",
        status.bytes.len(),
        20,
        none,
        |_| crate::master::read_current_in(&dir, None, Region::Jp).unwrap(),
    );
    perf_measure(
        "master.read_current_table_large",
        large.len(),
        20,
        none,
        |_| crate::master::read_current_in(&dir, Some("MasterPerfLarge"), Region::Jp).unwrap(),
    );
    let manifest = registry::manifest(&dir, None, registry_scope()).unwrap();
    perf_measure("registry.manifest", manifest.bytes.len(), 20, none, |_| {
        registry::manifest(&dir, None, registry_scope()).unwrap()
    });
    perf_measure("registry.table_pinned_large", large.len(), 20, none, |_| {
        registry::table(&dir, Region::Jp, &snapshot, "MasterPerfLarge", &digest).unwrap()
    });

    // Native versus dynamic codec on the same pool: the twin differs only in its codec label,
    // so both rows run the full production decode, JSON conversion included.
    let mut ranking = None;
    for (family, directory, routes) in [
        ("jp", crate::config::default_protocol_directory(), ROUTES),
        (
            "global",
            crate::config::default_global_protocol_directory(),
            GLOBAL_ROUTES,
        ),
    ] {
        let native = ProtocolBundle::load(&directory).unwrap();
        assert_eq!(native.status.codec, "native");
        let dynamic = ProtocolBundle {
            pool: native.pool.clone(),
            status: ProtocolStatus {
                codec: "dynamic",
                ..native.status.clone()
            },
        };
        let mut inputs = Vec::new();
        for route in routes {
            let method = crate::protocol::method(&native.pool, route).unwrap();
            inputs.push(populated_proto(method.input(), 6, false));
            let output = perf_widen(populated_proto(method.output(), 6, false));
            let bytes = DynamicMessage::deserialize(method.output(), output)
                .unwrap()
                .encode_to_vec();
            let decoded = native.decode(route, &bytes).unwrap();
            assert_eq!(decoded, dynamic.decode(route, &bytes).unwrap(), "{route}");
            let name = route.rsplit_once('.').map_or(*route, |(_, name)| name);
            for (codec, bundle) in [("native", &native), ("dynamic", &dynamic)] {
                perf_measure(
                    &format!("codec.{family}.{name}.decode.{codec}"),
                    bytes.len(),
                    20,
                    none,
                    |_| bundle.decode(route, black_box(&bytes)).unwrap(),
                );
            }
            if family == "jp" && *route == EVENT_RANKING {
                ranking = Some(decoded);
            }
        }
        for (codec, bundle) in [("native", &native), ("dynamic", &dynamic)] {
            perf_measure(
                &format!("codec.{family}.encode_all_routes.{codec}"),
                0,
                20,
                || inputs.clone(),
                |inputs| {
                    routes
                        .iter()
                        .zip(inputs)
                        .map(|(route, input)| bundle.encode(route, input).unwrap())
                        .collect::<Vec<_>>()
                },
            );
        }
    }

    // Memory response cache: put clones and serializes the Value, a hit parses it back.
    let value = ranking.unwrap();
    let cache = crate::response_cache::Cache::new(crate::response_cache::Config::Memory {
        ttl_ms: 60_000,
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        max_entries: 1024,
        max_bytes: 64 << 20,
        max_entry_bytes: 8 << 20,
    })
    .unwrap();
    let key = "perf:event_ranking".to_owned();
    let serialized = serde_json::to_vec(&value).unwrap();
    futures::executor::block_on(cache.put_route(EVENT_RANKING, key.clone(), &value));
    assert_eq!(
        futures::executor::block_on(cache.get(&key)).as_ref(),
        Some(&value)
    );
    perf_measure(
        "cache.put",
        serialized.len(),
        20,
        || key.clone(),
        |key| futures::executor::block_on(cache.put_route(EVENT_RANKING, key, black_box(&value))),
    );
    perf_measure("cache.get_hit", serialized.len(), 20, none, |_| {
        futures::executor::block_on(cache.get(black_box(&key))).unwrap()
    });
    perf_measure("cache.value_to_vec", serialized.len(), 20, none, |_| {
        serde_json::to_vec(black_box(&value)).unwrap()
    });
    perf_measure("cache.from_slice", serialized.len(), 20, none, |_| {
        serde_json::from_slice::<Value>(black_box(&serialized)).unwrap()
    });
}
