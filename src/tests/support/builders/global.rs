//! Global game servers and the accounts that log in to them.

use crate::{
    accounts::AccountConfig,
    client::GameClient,
    config::Config,
    global_account::LoginConfig,
    region::Region,
    routes::{
        EVENT_RANKING, PLAYER_DATA, PLAYER_LOGIN, PROFILE, SERVER_LIST, VERSION as V, WHOAMI,
    },
    tests::support::{
        framed, regional_config,
        sdk::{app_key_env, identity_file, sdk_mock, SdkMock},
        Fixture, ReceivedRequests, Reply,
    },
};
use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    Request, Response,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    convert::Infallible,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

pub(crate) fn global_pool() -> &'static DescriptorPool {
    static POOL: std::sync::OnceLock<DescriptorPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        crate::protocol::ProtocolBundle::load(&crate::config::default_global_protocol_directory())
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
pub(crate) struct Upstream {
    region: &'static str,
    pub(crate) logins: AtomicUsize,
    pub(crate) login_errors: Mutex<VecDeque<(u16, &'static str)>>,
    pub(crate) call_errors: Mutex<VecDeque<(u16, &'static str)>>,
}

impl Upstream {
    pub(crate) fn new(region: &'static str) -> Arc<Self> {
        Arc::new(Self {
            region,
            logins: AtomicUsize::new(0),
            login_errors: Mutex::new(VecDeque::new()),
            call_errors: Mutex::new(VecDeque::new()),
        })
    }
    pub(crate) fn player(&self) -> String {
        format!("PLAYERID-{}", self.region)
    }
    pub(crate) fn credential(&self, n: usize) -> String {
        format!("SECRETCRED-{}-{n}", self.region)
    }
    pub(crate) fn reply(&self, path: &str) -> Reply {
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

pub(crate) async fn upstream(script: Arc<Upstream>) -> Fixture {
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

fn login_config(sdk: &SdkMock) -> LoginConfig {
    LoginConfig {
        sdk_origin: sdk.url.clone(),
        sdk_app_key_env: app_key_env(),
        login_min_interval_seconds: 0,
        ..LoginConfig::default()
    }
}

pub(crate) fn global_config(region: Region, f: &Fixture, sdk: &SdkMock, identity: &Path) -> Config {
    let mut cfg = regional_config(region);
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

pub(crate) struct Env {
    _dir: tempfile::TempDir,
    pub(crate) sdk: SdkMock,
    pub(crate) script: Arc<Upstream>,
    pub(crate) f: Fixture,
    pub(crate) cfg: Config,
}

pub(crate) async fn env(region: Region) -> Env {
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

pub(crate) fn status(c: &GameClient) -> Value {
    c.account_status().unwrap()["accounts"][0].clone()
}
