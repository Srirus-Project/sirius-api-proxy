//! What the clients of other services send, byte for byte, and what they accept as a destination
//! and as a token. The four callers have rules of their own, so each is asked separately.

use sirius_core::{
    error::AppError,
    region::{Platform, Region},
    scope::Scope,
};
use sirius_dispatch::fixtures as jobs;
use sirius_internal::peer::{self, client::Policy};
use sirius_master_pipeline::{
    notify,
    sync::{self, Syncer},
};
use sirius_net::download::Network;
use sirius_testkit::env::TempEnv;
use std::{path::Path, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// As the program tells it to the CDN; the tests of its configuration compare it.
const USER_AGENT: &str = concat!("sirius-api-proxy/", env!("CARGO_PKG_VERSION"));

/// Refuses one request and hands out its bytes, see [`answer`].
async fn record() -> (String, tokio::task::JoinHandle<String>) {
    let refusal = "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    answer(refusal.into()).await
}
/// Gives one request this answer, closes the connection and hands out the bytes of the request,
/// with `{host}` for the address of the server.
async fn answer(answer: String) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let origin = format!("http://{host}");
    let request = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let mut text = String::from_utf8(head).unwrap();
        let length = text.split("content-length: ").nth(1);
        let length = length.map_or(0, |rest| {
            rest.split("\r\n").next().unwrap().parse().unwrap()
        });
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        text.push_str(std::str::from_utf8(&body).unwrap());
        // A client that has read enough may be gone already.
        let _ = stream.write_all(answer.as_bytes()).await;
        let _ = stream.shutdown().await;
        text.replace(&host, "{host}")
    });
    (origin, request)
}
/// A request as it is on the wire: these lines, the length of a body, an empty line and the body.
fn wire(head: &[&str], body: &str) -> String {
    let mut text = head.join("\r\n");
    if !body.is_empty() {
        text.push_str(&format!("\r\ncontent-length: {}", body.len()));
    }
    format!("{text}\r\n\r\n{body}")
}
fn scope(region: Region) -> Scope {
    Scope {
        region,
        environment: "release".into(),
        platform: Platform::Android,
    }
}
fn query() -> peer::Request {
    peer::Request {
        request_id: "00000000-0000-4000-8000-000000000001".into(),
        identity: peer::Identity {
            contract_version: 1,
            region: Region::En,
            environment: "production".into(),
            platform: Platform::Android,
            client_version: "1.0.1".into(),
            protocol_sha256: "a".repeat(64),
        },
        operation: peer::Operation::Announcements { tab: 2 },
    }
}
fn job() -> jobs::Request {
    jobs::Request {
        region: Region::Jp,
        profile: "full".into(),
        operation: jobs::Operation::Update,
    }
}
fn sync_policy(origin: &str, token_env: &str, regional_paths: bool) -> sync::Config {
    sync::Config {
        origin: origin.into(),
        token_env: token_env.into(),
        regional_paths,
        allow_http: true,
        interval_seconds: 60,
        timeout_seconds: 5,
        request_timeout_ms: 2_000,
    }
}
fn syncer(policy: sync::Config, region: Region, directory: &Path) -> Result<Arc<Syncer>, AppError> {
    let settings = sync::Settings {
        token: policy.token()?,
        policy,
        scope: scope(region),
        directory: directory.into(),
        retention: None,
    };
    Syncer::new(settings, None)
}

#[tokio::test]
async fn peer_queries_keep_their_bytes() {
    for (regional, path) in [
        (false, "/internal/v1/peer/query"),
        (true, "/internal/v1/en/peer/query"),
    ] {
        let (origin, request) = record().await;
        let client = peer::client::Client::new(
            &origin,
            "peer-token",
            Region::En,
            regional,
            true,
            Policy::default(),
        )
        .unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        assert!(matches!(
            client.call(&query(), deadline).await,
            Err(peer::client::Error::Status(404))
        ));
        assert_eq!(
            request.await.unwrap(),
            wire(
                &[
                    &format!("POST {path} HTTP/1.1"),
                    "authorization: Bearer peer-token",
                    "content-type: application/json",
                    "accept: application/json",
                    "host: {host}",
                ],
                &format!(
                    concat!(
                        r#"{{"request_id":"00000000-0000-4000-8000-000000000001","identity":{{"#,
                        r#""contract_version":1,"region":"en","environment":"production","#,
                        r#""platform":"Android","client_version":"1.0.1","protocol_sha256":"{}"}},"#,
                        r#""operation":{{"type":"announcements","tab":2}}}}"#
                    ),
                    "a".repeat(64)
                )
            )
        );
    }
}

#[tokio::test]
async fn master_owner_reads_keep_their_bytes() {
    let token = TempEnv::new("SIRIUS_OUTBOUND_OWNER", "owner-token");
    for (regional, path) in [
        (false, "/api/v1/master-data/manifest"),
        (true, "/api/v1/hk/master-data/manifest"),
    ] {
        let (origin, request) = record().await;
        let output = tempfile::tempdir().unwrap();
        let policy = sync_policy(&origin, token.name(), regional);
        let syncer = syncer(policy, Region::Hk, output.path()).unwrap();
        assert!(matches!(
            syncer.update_once().await,
            Err(sync::Error::Download)
        ));
        assert_eq!(
            request.await.unwrap(),
            wire(
                &[
                    &format!("GET {path} HTTP/1.1"),
                    "authorization: Bearer owner-token",
                    "accept: application/json",
                    "host: {host}",
                ],
                ""
            )
        );
    }
}

#[tokio::test]
async fn master_notifications_keep_their_bytes() {
    for (regional, path) in [
        (false, "/internal/v1/master-data/sync"),
        (true, "/internal/v1/jp/master-data/sync"),
    ] {
        let (origin, request) = record().await;
        let mut target = notify::Target::new(
            &origin,
            "notify-token",
            scope(Region::Jp),
            regional,
            true,
            2_000,
        )
        .unwrap();
        assert!(target.deliver(&"b".repeat(64)).await.is_err());
        assert_eq!(
            request.await.unwrap(),
            wire(
                &[
                    &format!("POST {path} HTTP/1.1"),
                    "authorization: Bearer notify-token",
                    "content-type: application/json",
                    "accept: */*",
                    "host: {host}",
                ],
                &format!(
                    concat!(
                        r#"{{"scope":{{"region":"jp","environment":"release","platform":"Android"}},"#,
                        r#""content_sha256":"{}"}}"#
                    ),
                    "b".repeat(64)
                )
            )
        );
    }
}

#[tokio::test]
async fn asset_job_requests_keep_their_bytes() {
    let client = |origin: &str, agent| {
        jobs::Client::new(origin, "updater-token", true, 2_000)
            .unwrap()
            .with_user_agent(agent)
            .unwrap()
    };
    let (origin, request) = record().await;
    let client_with_agent = client(&origin, Some("SiriusClient/test"));
    assert!(client_with_agent.submit(&job(), "key-1").await.is_err());
    assert_eq!(
        request.await.unwrap(),
        wire(
            &[
                "POST /api/v1/jobs HTTP/1.1",
                "content-type: application/json",
                "idempotency-key: key-1",
                "user-agent: SiriusClient/test",
                "authorization: Bearer updater-token",
                "accept: */*",
                "host: {host}",
            ],
            r#"{"region":"jp","profile":"full","operation":"update"}"#
        )
    );
    let (origin, request) = record().await;
    let id = "00000000-0000-4000-8000-000000000002";
    assert!(client(&origin, None).get(id, &job()).await.is_err());
    assert_eq!(
        request.await.unwrap(),
        wire(
            &[
                &format!("GET /api/v1/jobs/{id} HTTP/1.1"),
                "authorization: Bearer updater-token",
                "accept: */*",
                "host: {host}",
            ],
            ""
        )
    );
}

#[tokio::test]
async fn cdn_downloads_keep_their_bytes() {
    let network = Network::default();
    let http = network.client(USER_AGENT).unwrap();
    let agent = format!("user-agent: {USER_AGENT}");
    for (basic, authorization) in [
        (None, None),
        (
            Some(("cdn-user", "cdn-password")),
            Some("authorization: Basic Y2RuLXVzZXI6Y2RuLXBhc3N3b3Jk"),
        ),
    ] {
        let (origin, request) = record().await;
        let url = format!("{origin}/asset/iOS/catalog_1.0.0.104.hash");
        let hash = sirius_game::fetch_catalog_hash(&http, &network, &url, basic).await;
        assert!(hash.is_err());
        let head: Vec<_> = ["GET /asset/iOS/catalog_1.0.0.104.hash HTTP/1.1"]
            .into_iter()
            .chain(authorization)
            .chain(["accept: */*", &agent, "host: {host}"])
            .collect();
        assert_eq!(request.await.unwrap(), wire(&head, ""));
    }
}

/// The errors of the four callers for a JSON answer. `lengths` gets the most bytes that a caller
/// reads and tells the length that the answer announces, if any, and the one it has.
async fn errors(lengths: fn(usize) -> (Option<usize>, usize)) -> [String; 4] {
    let reply = |status: u16, limit: usize| {
        let (announced, length) = lengths(limit);
        let announced = announced.map(|n| format!("content-length: {n}\r\n"));
        format!(
            "HTTP/1.1 {status} Test\r\ncontent-type: application/json; charset=utf-8\r\n\
             connection: close\r\n{}\r\n{}",
            announced.unwrap_or_default(),
            "x".repeat(length)
        )
    };
    let (origin, _) = answer(reply(200, 1024)).await;
    let policy = Policy {
        max_response_bytes: 1024,
        ..Policy::default()
    };
    let client = peer::client::Client::new(&origin, "token", Region::En, false, true, policy);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let peer = client.unwrap().call(&query(), deadline).await;

    let token = TempEnv::new("SIRIUS_OUTBOUND_OWNER", "token");
    let output = tempfile::tempdir().unwrap();
    let (origin, _) = answer(reply(200, 4 * 1024 * 1024)).await;
    let policy = sync_policy(&origin, token.name(), false);
    let syncer = syncer(policy, Region::Hk, output.path());
    let sync = syncer.unwrap().update_once().await;

    let (origin, _) = answer(reply(202, 1024)).await;
    let scope = scope(Region::Jp);
    let target = notify::Target::new(&origin, "token", scope, false, true, 2_000);
    let notify = target.unwrap().deliver(&"b".repeat(64)).await;

    let (origin, _) = answer(reply(202, 64 * 1024)).await;
    let client = jobs::Client::new(&origin, "token", true, 2_000);
    let updater = client.unwrap().submit(&job(), "key-1").await;
    [
        peer.err().unwrap().to_string(),
        sync.unwrap_err().to_string(),
        notify.unwrap_err().to_string(),
        updater.unwrap_err().to_string(),
    ]
}

/// The routing breaker, the status documents and the dispatch ledger depend on the kind of error.
#[tokio::test]
async fn every_caller_keeps_its_errors_for_unusable_answers() {
    const PEER: &str = "invalid peer response; execution is uncertain";
    const REFUSED: &str = "Master owner request failed";
    const DAMAGED: &str = "Master owner manifest or file integrity failed";
    const NOTIFY: &str = "Master notification delivery failed";
    const UPDATER: &str = "invalid asset updater response";
    let announced_too_much = errors(|limit| (Some(limit + 1), 0)).await;
    assert_eq!(announced_too_much, [PEER, REFUSED, NOTIFY, UPDATER]);
    let sent_too_much = errors(|limit| (None, limit + 1)).await;
    assert_eq!(sent_too_much, [PEER, DAMAGED, NOTIFY, UPDATER]);
    let not_json = errors(|_| (Some(4), 4)).await;
    assert_eq!(not_json, [PEER, DAMAGED, NOTIFY, UPDATER]);
    let interrupted = errors(|_| (Some(16), 4)).await;
    assert_eq!(
        interrupted,
        [
            "peer transport failed; execution is uncertain",
            REFUSED,
            NOTIFY,
            "asset updater transport failed",
        ]
    );
}

/// Whether the peer client, the Master consumer, the notifier and the asset job client accept an
/// origin, in this order.
fn accepted_origin(origin: &str, allow_http: bool) -> [bool; 4] {
    let sync = sync::Config {
        allow_http,
        ..sync_policy(origin, "OWNER_TOKEN", false)
    };
    [
        peer::client::Client::new(
            origin,
            "token",
            Region::Jp,
            false,
            allow_http,
            Policy::default(),
        )
        .is_ok(),
        sync.validate().is_ok(),
        notify::Target::new(origin, "token", scope(Region::Jp), false, allow_http, 2_000).is_ok(),
        jobs::Client::new(origin, "token", allow_http, 2_000).is_ok(),
    ]
}

/// The asset job client repairs spellings that the other three refuse.
#[test]
fn every_caller_keeps_its_own_origin_rules() {
    const ALL: [bool; 4] = [true; 4];
    const NONE: [bool; 4] = [false; 4];
    const UPDATER_ONLY: [bool; 4] = [false, false, false, true];
    let long = |length: usize| format!("https://node.example{}", "/".repeat(length - 20));
    for (origin, expected) in [
        ("https://node.example", ALL),
        ("https://node.example/", ALL),
        ("HTTPS://NODE.example:8443", ALL),
        ("https://[::1]:8443", ALL),
        ("https://node.example\u{b}", ALL),
        (" https://node.example", UPDATER_ONLY),
        ("https://node.example\n", UPDATER_ONLY),
        ("https://node\t.example", UPDATER_ONLY),
        ("https:\\\\node.example\\", UPDATER_ONLY),
        ("https://no de.example", NONE),
        ("https://node.example?", NONE),
        ("https://node.example#", NONE),
        ("https://node.example/path", NONE),
        ("https://node.example/%2e", ALL),
        ("https://user@node.example", NONE),
        ("https://user:password@node.example", NONE),
        ("https://:password@node.example", NONE),
        ("ftp://node.example", NONE),
        ("node.example", NONE),
        ("", NONE),
        (&long(2049), NONE),
    ] {
        assert_eq!(accepted_origin(origin, false), expected, "{origin:?}");
        assert_eq!(accepted_origin(origin, true), expected, "{origin:?}");
    }
    // Plain HTTP needs the permission of the configuration. More than 2,048 characters are only
    // possible with a repaired spelling, because a host name is shorter.
    assert_eq!(accepted_origin("http://node.example", false), NONE);
    assert_eq!(accepted_origin("http://node.example", true), ALL);
    let padded = format!("https://node.example{}", "\u{b}".repeat(2048 - 20));
    assert_eq!(accepted_origin(&padded, false), ALL);
    assert_eq!(
        accepted_origin(&format!("{padded}\u{b}"), false),
        UPDATER_ONLY
    );
}

#[test]
fn every_caller_accepts_the_same_tokens() {
    let environment = TempEnv::new("SIRIUS_OUTBOUND_TOKEN", "token");
    let output = tempfile::tempdir().unwrap();
    let longest = "t".repeat(4096);
    let too_long = "t".repeat(4097);
    for (token, expected) in [
        ("token", true),
        ("!~", true),
        (&longest, true),
        (&too_long, false),
        ("", false),
        ("two words", false),
        ("line\r\nbreak", false),
        ("t\u{f6}ken", false),
    ] {
        let origin = "https://node.example";
        environment.set(token);
        let policy = sync_policy(origin, environment.name(), false);
        let syncer = syncer(policy, Region::Jp, output.path());
        let accepted = [
            peer::client::Client::new(origin, token, Region::Jp, false, false, Policy::default())
                .is_ok(),
            syncer.is_ok(),
            notify::Target::new(origin, token, scope(Region::Jp), false, false, 2_000).is_ok(),
            jobs::Client::new(origin, token, false, 2_000).is_ok(),
        ];
        assert_eq!(accepted, [expected; 4], "{token:?}");
    }
}
