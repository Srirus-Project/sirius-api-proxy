//! Requests sent to the game and to the SDK.
//!
//! One scenario per protocol family runs against local servers, once with the native and once with
//! the dynamic codec. Every run must reproduce the transcript in `tests/fixtures/game-wire/`: all
//! requests in order, with method, URI, HTTP version, every header and the SHA-256 of the body.
//! A changed transcript is a change to what the game servers see; the README beside the fixtures
//! says which values are replaced and how to record one again.

use crate::{
    client::GameClient,
    global_sdk::{self, OriginPolicy, SdkClient, CACHE_LOGIN, TOURIST_LOGIN},
    peer::Operation,
    region::Region,
    tests::support::{
        copy_tree, framed, global, global_version_reply, lf, master_version_reply, public_call,
        sdk::{device, ACCESS_KEY, APP_KEY, ID_TOKEN, REFRESHED_ID_TOKEN, UID},
        signal_reply, single_account_config, whoami_reply, Reply,
    },
};
use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    http::request::Parts,
    server::conn::{http1, http2},
    service::service_fn,
    Request, Response, Version,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost_reflect::{DynamicMessage, SerializeOptions};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sirius_core::family::Family;
use sirius_core::rpc::{contract_for_family, PLAYER_DATA, PLAYER_LOGIN, PROFILE, VERSION, WHOAMI};
use sirius_protocol::ProtocolBundle;
use std::{
    collections::{BTreeSet, HashSet},
    convert::Infallible,
    fmt::Write,
    future::Future,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const JP: &str = include_str!("../../../tests/fixtures/game-wire/jp.txt");
const GLOBAL: &str = include_str!("../../../tests/fixtures/game-wire/global.txt");
const CODECS: [&str; 2] = ["native", "dynamic"];
const CLIENT_VERSION: &str = "1.3.0";
/// Deadline of a call. Long, so that a slow machine stays inside the accepted `grpc-timeout`.
const TIMEOUT_MS: u64 = 120_000;

/// One request as a local server received it.
#[derive(Clone)]
struct Sent {
    server: String,
    parts: Parts,
    body: Vec<u8>,
}

/// A call of the scenario and the requests it caused.
struct Step {
    call: &'static str,
    sent: Vec<Sent>,
}

/// Local servers that share one log, so the order of game and SDK requests is kept.
#[derive(Default)]
struct Recorder {
    log: Arc<Mutex<Vec<Sent>>>,
    servers: tokio::task::JoinSet<()>,
    steps: Vec<Step>,
}

impl Recorder {
    /// Starts a server and answers its URL. Each path gets its `replies` in order and then empty
    /// messages, which every RPC but Version, Whoami and PlayerLogin accepts.
    async fn serve(&mut self, version: Version, replies: Vec<(&'static str, Reply)>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = listener.local_addr().unwrap().to_string();
        let url = format!("http://{server}");
        let log = self.log.clone();
        let replies = Arc::new(Mutex::new(replies));
        let service = service_fn(move |request: Request<Incoming>| {
            let (server, log, replies) = (server.clone(), log.clone(), replies.clone());
            async move {
                let (parts, body) = request.into_parts();
                let body = body.collect().await.unwrap().to_bytes().to_vec();
                let reply = {
                    let mut replies = replies.lock().unwrap();
                    let scripted = replies
                        .iter()
                        .position(|(path, _)| *path == parts.uri.path());
                    scripted.map_or_else(|| message(Vec::new()), |i| replies.remove(i).1)
                };
                log.lock().unwrap().push(Sent {
                    server,
                    parts,
                    body,
                });
                let mut frames = vec![Ok::<_, Infallible>(Frame::data(Bytes::from(reply.bytes)))];
                if !reply.trailers.is_empty() {
                    frames.push(Ok(Frame::trailers(reply.trailers)));
                }
                Response::builder()
                    .header("content-type", "application/grpc+proto")
                    .body(StreamBody::new(stream::iter(frames)))
            }
        });
        self.servers.spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let (socket, service) = (TokioIo::new(socket), service.clone());
                tokio::spawn(async move {
                    let _ = if version == Version::HTTP_2 {
                        http2::Builder::new(TokioExecutor::new())
                            .serve_connection(socket, service)
                            .await
                    } else {
                        http1::Builder::new()
                            .serve_connection(socket, service)
                            .await
                    };
                });
            }
        });
        url
    }
    /// Awaits `call` and files everything it sent under its name.
    async fn step<T>(&mut self, name: &'static str, call: impl Future<Output = T>) -> T {
        let result = call.await;
        let sent = std::mem::take(&mut *self.log.lock().unwrap());
        self.steps.push(Step { call: name, sent });
        result
    }
    /// The calls of both families. The second profile is refused for its Master version.
    async fn calls(mut self, client: &Arc<GameClient>, account: &str) -> Vec<Step> {
        for name in ["version, first call", "version, known already"] {
            self.step(name, public_call(client, Operation::Version {}))
                .await
                .unwrap();
        }
        let servers = self
            .step("server list", public_call(client, Operation::Servers {}))
            .await;
        assert_eq!(servers.is_ok(), client.region().family() == Family::Global);
        // Beyond the integers that a JSON number keeps exactly.
        let profile = || Operation::Profile {
            profile_id: 9_007_199_254_740_993,
        };
        for (name, operation) in [
            (
                "announcements, first tab",
                Operation::Announcements { tab: 0 },
            ),
            (
                "announcements, last tab",
                Operation::Announcements { tab: 2 },
            ),
            ("announcement", Operation::Announcement { id: 1001 }),
            ("profile", profile()),
            (
                "event ranking",
                Operation::EventRanking {
                    event_id: 31,
                    ranks: vec![1, 100, 5000],
                },
            ),
            (
                "event deck",
                Operation::EventDeck {
                    event_id: 31,
                    player_id: "ranked-player".into(),
                },
            ),
            ("music ranking", Operation::MusicRanking { music_id: 107 }),
            (
                "challenge ranking",
                Operation::ChallengeRanking {
                    challenge_music_id: 12,
                },
            ),
        ] {
            self.step(name, public_call(client, operation))
                .await
                .unwrap();
        }
        for (name, route) in [("account identity", WHOAMI), ("player data", PLAYER_DATA)] {
            self.step(name, client.call_account(account, route))
                .await
                .unwrap();
        }
        let refused = self
            .step(
                "profile, refused with MASTER_VERSION_MISMATCH",
                public_call(client, profile()),
            )
            .await;
        assert!(refused.is_err());
        self.step("profile after the refusal", public_call(client, profile()))
            .await
            .unwrap();
        self.steps
    }
}

fn message(bytes: Vec<u8>) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(bytes);
    reply
}

fn envelope(value: Value) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = serde_json::to_vec(&value).unwrap();
    reply.trailers.clear();
    reply
}

/// A copy of a shipped bundle that loads with `codec`. The dynamic one differs only in its bundle
/// version, and so in its fingerprint.
fn bundle(shipped: &Path, codec: &str) -> tempfile::TempDir {
    let copy = tempfile::tempdir().unwrap();
    copy_tree(shipped, copy.path());
    if codec == "dynamic" {
        let file = copy.path().join("bundle.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        manifest["version"] = json!(format!("{}+dynamic", manifest["version"].as_str().unwrap()));
        std::fs::write(&file, manifest.to_string()).unwrap();
    }
    copy
}

async fn jp(codec: &str) -> Vec<Step> {
    let bundle = bundle(&crate::config::default_protocol_directory(), codec);
    let mut recorder = Recorder::default();
    let mut cfg = single_account_config();
    cfg.client_version = CLIENT_VERSION.into();
    cfg.protocol_directory = bundle.path().into();
    cfg.upstream.timeout_ms = TIMEOUT_MS;
    cfg.endpoint = recorder
        .serve(
            Version::HTTP_2,
            vec![
                (VERSION, master_version_reply("master-1")),
                (VERSION, master_version_reply("master-1")),
                (VERSION, master_version_reply("master-2")),
                (PROFILE, message(Vec::new())),
                (PROFILE, signal_reply("16", "MASTER_VERSION_MISMATCH")),
                (WHOAMI, whoami_reply("player-one")),
                (WHOAMI, whoami_reply("player-one")),
            ],
        )
        .await;
    let client = GameClient::for_test(cfg.game_settings());
    assert_eq!(client.protocol_status().unwrap().codec, codec);
    recorder.calls(&client, "one").await
}

async fn en(codec: &str) -> Vec<Step> {
    let bundle = bundle(&crate::config::default_global_protocol_directory(), codec);
    let mut recorder = Recorder::default();
    // Only the configuration, the identity file and the login answer of this environment are used.
    let game = global::env(Region::En).await;
    let mut cfg = game.cfg.clone();
    cfg.client_version = CLIENT_VERSION.into();
    cfg.protocol_directory = bundle.path().into();
    cfg.upstream.timeout_ms = TIMEOUT_MS;
    cfg.endpoint = recorder
        .serve(
            Version::HTTP_2,
            vec![
                (VERSION, global_version_reply("master-1", "1.0.0.104")),
                (VERSION, global_version_reply("master-1", "1.0.0.104")),
                (VERSION, global_version_reply("master-2", "1.0.0.105")),
                (PLAYER_LOGIN, game.script.reply(PLAYER_LOGIN)),
                (PROFILE, message(Vec::new())),
                (PROFILE, signal_reply("16", "MASTER_VERSION_MISMATCH")),
            ],
        )
        .await;
    let origin = recorder
        .serve(
            Version::HTTP_11,
            vec![
                (
                    TOURIST_LOGIN,
                    envelope(
                        json!({"code": 0, "data": {"uid": UID, "access_key": ACCESS_KEY,
                                    "id_token": ID_TOKEN}}),
                    ),
                ),
                (
                    CACHE_LOGIN,
                    envelope(json!({"code": 0, "data": {"uid": UID,
                                    "id_token": REFRESHED_ID_TOKEN}})),
                ),
            ],
        )
        .await;
    // The request of `global-account bootstrap`; the calls below use an identity file.
    let guest = SdkClient::new(
        &origin,
        APP_KEY.into(),
        CLIENT_VERSION,
        Duration::from_secs(15),
        None,
        OriginPolicy::Loopback,
    )
    .unwrap();
    let device = serde_json::from_value(device()).unwrap();
    recorder
        .step("new SDK guest", guest.tourist_login(&device))
        .await
        .unwrap();
    cfg.global_login.as_mut().unwrap().sdk_origin = origin;
    let client = GameClient::for_test(cfg.game_settings());
    assert_eq!(client.protocol_status().unwrap().codec, codec);
    recorder.calls(&client, "en-guest").await
}

/// A decimal number written the usual way: no sign, no leading zero.
fn number(text: &str) -> Option<u64> {
    text.parse::<u64>()
        .ok()
        .filter(|number| number.to_string() == text)
}

/// The value of a header as the transcript shows it. A value that may differ between two runs is
/// replaced only while it has the expected form; anything else shows up as it is.
fn shown(sent: &Sent, name: &str, value: &str, request_ids: &mut HashSet<String>) -> String {
    match name {
        "host" if value == sent.server => "<server>".into(),
        "x-request-id"
            if uuid::Uuid::parse_str(value)
                .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == value)
                && request_ids.insert(value.into()) =>
        {
            "<new UUID>".into()
        }
        // A Version refresh may use half of the remaining time.
        "grpc-timeout"
            if value
                .strip_suffix('m')
                .and_then(number)
                .is_some_and(|ms| (TIMEOUT_MS / 4..=TIMEOUT_MS).contains(&ms)) =>
        {
            "<remaining>m".into()
        }
        "user-agent" => match value.strip_suffix(env!("CARGO_PKG_VERSION")) {
            Some(product) => format!("{product}<version>"),
            None => value.into(),
        },
        _ => value.into(),
    }
}

/// An SDK form without its time and the signature over it. Both stay when the time is not now or
/// the signature does not belong to the other fields. Any other body stays as it is.
fn without_time(body: &[u8]) -> Vec<u8> {
    let Ok(form) = std::str::from_utf8(body) else {
        return body.into();
    };
    let (signature, fields): (Vec<_>, Vec<_>) = url::form_urlencoded::parse(body)
        .into_owned()
        .partition(|(name, _)| name == "sign");
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let time = fields
        .iter()
        .filter(|(name, _)| name == "timestamp")
        .find_map(|(_, value)| number(value).filter(|ms| ms.abs_diff(now) < 600_000));
    match (time, signature.as_slice()) {
        (Some(ms), [(_, sign)]) if *sign == global_sdk::sign(&fields, APP_KEY) => form
            .replace(&format!("&timestamp={ms}&"), "&timestamp=<now>&")
            .replace(&format!("&sign={sign}"), "&sign=<signature>")
            .into_bytes(),
        _ => body.into(),
    }
}

fn describe(sent: &Sent, request_ids: &mut HashSet<String>) -> String {
    let Parts {
        method,
        uri,
        version,
        headers,
        ..
    } = &sent.parts;
    // HTTP/2 requests carry the server in the URI, HTTP/1.1 requests in `host`.
    let uri = uri
        .to_string()
        .replacen(&format!("http://{}/", sent.server), "http://<server>/", 1);
    let mut lines = headers
        .iter()
        .map(|(name, value)| {
            let value = value.as_bytes().escape_ascii().to_string();
            let value = shown(sent, name.as_str(), &value, request_ids);
            (name.as_str(), format!("  {name}: {value}\n"))
        })
        .collect::<Vec<_>>();
    // Stable: the values of a repeated header keep their order.
    lines.sort_by_key(|(name, _)| *name);
    let lines = lines.into_iter().map(|(_, line)| line);
    let digest = Sha256::digest(without_time(&sent.body));
    format!(
        "{method} {uri} {version:?}\n{}  body: {} bytes, SHA-256 {digest:x}\n",
        lines.collect::<String>(),
        sent.body.len()
    )
}

fn transcript(steps: &[Step]) -> String {
    let mut request_ids = HashSet::new();
    let mut text = String::new();
    for (i, step) in steps.iter().enumerate() {
        let gap = if i == 0 { "" } else { "\n" };
        writeln!(text, "{gap}== {}", step.call).unwrap();
        if step.sent.is_empty() {
            text.push_str("nothing sent\n");
        }
        for sent in &step.sent {
            text.push_str(&describe(sent, &mut request_ids));
        }
    }
    text
}

fn assert_recorded(file: &str, recorded: &str, codec: &str, steps: &[Step]) {
    let (recorded, now) = (lf(recorded), transcript(steps));
    if now == recorded {
        return;
    }
    let line = recorded
        .lines()
        .zip(now.lines())
        .take_while(|(a, b)| a == b)
        .count();
    let bodies = steps
        .iter()
        .flat_map(|step| &step.sent)
        .map(|sent| format!("{} {}\n", sent.parts.uri.path(), sent.body.escape_ascii()))
        .collect::<String>();
    panic!(
        "{file} differs from the requests with the {codec} codec at line {}\n\
         recorded: {:?}\n     now: {:?}\n\n--- bodies\n{bodies}--- transcript\n{now}--- end",
        line + 1,
        recorded.lines().nth(line),
        now.lines().nth(line),
    );
}

/// Every RPC of the family was sent and, in a native run, encoded by the native codec, which hands
/// values it cannot express to the dynamic one without saying so.
fn assert_complete(family: Family, codec: &str, steps: &[Step]) {
    let pool = ProtocolBundle::load(&match family {
        Family::Jp => crate::config::default_protocol_directory(),
        Family::Global => crate::config::default_global_protocol_directory(),
        Family::Cn => unreachable!("reserved"),
    })
    .unwrap()
    .pool;
    let mut routes = BTreeSet::new();
    for sent in steps.iter().flat_map(|step| &step.sent) {
        let route = sent.parts.uri.path();
        if sent.parts.version != Version::HTTP_2 {
            continue;
        }
        routes.insert(route);
        if codec == "native" {
            let input = sirius_protocol::method(&pool, route).unwrap().input();
            let value = DynamicMessage::decode(input, &sent.body[5..])
                .unwrap()
                .serialize_with_options(
                    serde_json::value::Serializer,
                    &SerializeOptions::new().use_enum_numbers(true),
                )
                .unwrap();
            let native = sirius_protocol::native_encode(family, route, &value).unwrap();
            assert_eq!(native.as_deref(), Some(&sent.body[5..]), "{route}");
        }
    }
    assert_eq!(
        routes,
        contract_for_family(family).iter().copied().collect(),
        "an RPC of the {} contract is missing in the scenario",
        family.name()
    );
}

#[tokio::test]
async fn jp_requests_match_the_transcript_with_both_codecs() {
    for codec in CODECS {
        let steps = jp(codec).await;
        assert_recorded("jp.txt", JP, codec, &steps);
        assert_complete(Family::Jp, codec, &steps);
    }
}

#[tokio::test]
async fn global_requests_match_the_transcript_with_both_codecs() {
    for codec in CODECS {
        let steps = en(codec).await;
        assert_recorded("global.txt", GLOBAL, codec, &steps);
        assert_complete(Family::Global, codec, &steps);
    }
}

#[tokio::test]
async fn any_change_of_a_request_changes_its_transcript() {
    let steps = jp("native").await.into_iter().chain(en("native").await);
    for sent in steps.flat_map(|step| step.sent) {
        let route = sent.parts.uri.path();
        let show = |sent: &Sent| describe(sent, &mut HashSet::new());
        let recorded = show(&sent);
        let assert_visible = |what: &str, change: &dyn Fn(&mut Sent)| {
            let mut changed = sent.clone();
            change(&mut changed);
            assert_ne!(show(&changed), recorded, "{route}: {what}");
        };
        for (name, value) in &sent.parts.headers {
            assert_visible(&format!("{name} missing"), &|sent| {
                sent.parts.headers.remove(name);
            });
            assert_visible(&format!("{name} twice"), &|sent| {
                sent.parts.headers.append(name, value.clone());
            });
            for other in [
                [value.as_bytes(), b"0"].concat(),
                [b"0", value.as_bytes()].concat(),
                value.as_bytes()[1..].to_vec(),
            ] {
                assert_visible(&format!("{name} changed"), &|sent| {
                    let other = hyper::header::HeaderValue::from_bytes(&other).unwrap();
                    sent.parts.headers.insert(name, other);
                });
            }
        }
        assert_visible("a new header", &|sent| {
            sent.parts.headers.insert("x-new", "1".parse().unwrap());
        });
        assert_visible("method", &|sent| {
            sent.parts.method = hyper::Method::PUT;
        });
        assert_visible("query", &|sent| {
            sent.parts.uri = format!("{}?q=1", sent.parts.uri).parse().unwrap();
        });
        assert_visible("HTTP version", &|sent| {
            sent.parts.version = Version::HTTP_10;
        });
        assert_visible("longer body", &|sent| sent.body.push(b'0'));
        for i in 0..sent.body.len() {
            assert_visible(&format!("byte {i} of the body"), &|sent| sent.body[i] ^= 1);
        }
    }
}
