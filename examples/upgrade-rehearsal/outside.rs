//! Everything that a deployment talks to: the game of two regions, their CDN, the SDK, an asset updater
//! and Redis. It goes on while the services change their release, as the real ones do.
use axum::{
    body::Bytes,
    extract::State,
    http::{header::AUTHORIZATION, HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sirius_client_auth::client_token;
use sirius_core::{digest::digest, rpc};
use sirius_master::{
    fixtures::encrypted_master_body,
    manifest::{Entry, Manifest},
};
use sirius_testkit::{
    game_server::{self, Fixture, Reply},
    global_game::{upstream, Upstream},
    http::peer_http_server,
    redis::FakeRedis,
    replies::{grpc_reply, master_version_reply, ranking_reply, whoami_reply},
    sdk::{sdk_mock, SdkMock},
    tls::tls_front,
};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::{net::TcpListener, task::JoinHandle};

/// The account that the service plays in JP.
pub const PLAYER: &str = "rehearsal-player";
pub const CDN_USERNAME: &str = "rehearsal-cdn-user";
pub const CDN_PASSWORD: &str = "rehearsal-cdn-password";
/// The resource version that the fake game of HK always answers with.
const HK_RESOURCES: &str = "1.0.0.104";

pub fn master_version(number: usize) -> String {
    format!("rehearsal-{number}")
}
pub fn resource_version(number: usize) -> String {
    format!("1.0.{number}")
}

#[derive(Default)]
struct Script {
    /// The number of the Master data and of the resources that the game of JP announces.
    master: usize,
    resources: usize,
    /// The path of every file that the CDN was asked for.
    downloads: Vec<String>,
    /// Whether the updater refuses every new job.
    busy: bool,
    jobs: Vec<Value>,
}
type Shared = Arc<Mutex<Script>>;

pub struct Outside {
    script: Shared,
    hk: Fixture,
    pub sdk: SdkMock,
    redis: FakeRedis,
    jp_port: u16,
    hk_port: u16,
    cdn_port: u16,
    pub updater: String,
    _jp: Fixture,
    _servers: Vec<JoinHandle<()>>,
}
impl Outside {
    /// Starts all of it. The SDK gets `sdk_port`, because its address is part of the programs.
    pub async fn start(sdk_port: u16) -> Self {
        let script = Shared::default();
        script.lock().unwrap().master = 1;
        script.lock().unwrap().resources = 1;
        let announced = script.clone();
        let jp = game_server::serve(move |path| jp_game(&announced.lock().unwrap(), path)).await;
        let hk = upstream(Upstream::new("hk")).await;
        let sdk = sdk_mock().await;
        // The service stores a session with the SDK until its token expires.
        let expiry = chrono::Utc::now().timestamp() + 86_400;
        let session = client_token(b"sdk", json!({"alg": "HS256"}), json!({"exp": expiry}));
        sdk.tokens.lock().unwrap().push_back(session);
        let (cdn, cdn_task) =
            peer_http_server(Router::new().fallback(cdn).with_state(script.clone())).await;
        let (updater, updater_task) =
            peer_http_server(Router::new().fallback(updater).with_state(script.clone())).await;
        let (jp_port, jp_front) = front(0, &jp.url, "h2").await;
        let (hk_port, hk_front) = front(0, &hk.url, "h2").await;
        let (cdn_port, cdn_front) = front(0, &cdn, "http/1.1").await;
        let (_, sdk_front) = front(sdk_port, &sdk.url, "http/1.1").await;
        Self {
            script,
            hk,
            sdk,
            redis: FakeRedis::start().await,
            jp_port,
            hk_port,
            cdn_port,
            updater,
            _jp: jp,
            _servers: vec![
                cdn_task,
                updater_task,
                jp_front,
                hk_front,
                cdn_front,
                sdk_front,
            ],
        }
    }
    fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap()
    }

    pub fn jp_endpoint(&self) -> String {
        format!("https://127.0.0.1:{}", self.jp_port)
    }
    pub fn hk_endpoint(&self) -> String {
        format!("https://127.0.0.1:{}", self.hk_port)
    }
    pub fn cdn_root(&self, region: &str) -> String {
        format!("https://127.0.0.1:{}/{region}", self.cdn_port)
    }
    pub fn redis_url(&self) -> &str {
        &self.redis.url
    }

    /// From now on the game of JP announces this Master data.
    pub fn announce_master(&self, number: usize) {
        self.script().master = number;
    }
    /// The same for the resources, which the asset updater exports.
    pub fn announce_resources(&self, number: usize) {
        self.script().resources = number;
    }
    pub fn updater_is_busy(&self, busy: bool) {
        self.script().busy = busy;
    }
    /// The `Idempotency-Key` of every accepted job, in order.
    pub fn accepted_jobs(&self) -> Vec<String> {
        let script = self.script();
        let keys = script.jobs.iter().map(|job| job["key"].as_str().unwrap());
        keys.map(str::to_owned).collect()
    }
    /// Reports the accepted job at `index` as completed with these resources.
    pub fn complete_job(&self, index: usize, resources: usize) {
        let job = &mut self.script().jobs[index]["job"];
        job["status"] = "completed".into();
        job["outcome"] = json!({
            "verification": {
                "region": "jp",
                "platform": "iOS",
                "environment": crate::plan::ENVIRONMENT,
                "resource_version": resource_version(resources),
                "platform_hash": platform_hash(resources),
                "catalog_sha256": digest(b"catalog"),
                "full_catalog": true,
                "catalog_verified": true,
            },
            "export": {"full_export": true, "retained": true, "files": 3, "bytes": 4096},
            "publication_id": null,
        });
    }
    /// How often the CDN was asked for `path`.
    pub fn downloads(&self, path: &str) -> usize {
        let script = self.script();
        script.downloads.iter().filter(|it| *it == path).count()
    }
    /// How often the game of HK was asked for the ranking of an event.
    pub fn hk_rankings(&self) -> usize {
        game_server::count(&self.hk, rpc::EVENT_RANKING)
    }
}

/// Puts HTTPS before a plain server. Port 0 takes any free one.
async fn front(port: u16, target: &str, protocol: &str) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (port, tls_front(listener, target, protocol))
}

fn platform_hash(resources: usize) -> String {
    format!("hash-{resources}")
}
fn jp_game(script: &Script, path: &str) -> Reply {
    match path {
        rpc::VERSION => {
            let resources = json!({
                "version": resource_version(script.resources),
                "iOS": platform_hash(script.resources),
            });
            master_version_reply(&master_version(script.master))
                .header("x-asset-version", &resources.to_string())
                .header("x-sirius-cred", CDN_PASSWORD)
        }
        rpc::WHOAMI => whoami_reply(PLAYER),
        rpc::MUSIC_RANKING => ranking_reply(4321),
        // "Unimplemented".
        _ => grpc_reply("12"),
    }
}

/// The tables of a version. One changes with every version, so a consumer can keep the other one.
fn tables(version: &str) -> [(&'static str, Vec<u8>); 2] {
    let changing = json!([{"id": 1, "version": version, "name": "synthetic"}]);
    let constant = json!([{"id": 7, "power": 1000}, {"id": 8, "power": 1200}]);
    [("MasterCard", changing), ("MasterSkill", constant)]
        .map(|(name, rows)| (name, encrypted_master_body(rows.to_string().as_bytes())))
}
fn manifest(version: &str) -> Vec<u8> {
    let files = tables(version).map(|(name, bytes)| Entry {
        name: format!("{name}.bin"),
        size: bytes.len() as u64,
        hash: digest(&bytes),
    });
    serde_json::to_vec(&Manifest {
        version: version.into(),
        release_version: None,
        files: files.into(),
    })
    .unwrap()
}
/// `/{region}/master/{version}/{file}` for both regions, and the hash of the catalog of HK.
async fn cdn(State(script): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    script.lock().unwrap().downloads.push(path.to_owned());
    // Only JP asks for a credential, and HK must not be sent one.
    let expected = path.starts_with("/jp/").then(|| {
        let credential = STANDARD.encode(format!("{CDN_USERNAME}:{CDN_PASSWORD}"));
        format!("Basic {credential}")
    });
    if headers.get(AUTHORIZATION).map(|it| it.as_bytes())
        != expected.as_ref().map(|it| it.as_bytes())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if path == format!("/hk/asset/Android/catalog_{HK_RESOURCES}.hash") {
        return "0123456789abcdef0123456789abcdef".into_response();
    }
    let parts: Vec<_> = path.split('/').collect();
    let ["", _, "master", version, file] = parts[..] else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if file == "MasterManifest.json" {
        return manifest(version).into_response();
    }
    let mut tables = tables(version).into_iter();
    match tables.find(|(name, _)| file == format!("{name}.bin")) {
        Some((_, bytes)) => bytes.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `POST /api/v1/jobs` and `GET /api/v1/jobs/{id}`, as the asset updater has them.
async fn updater(
    State(script): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut script = script.lock().unwrap();
    if method != Method::POST {
        let id = uri.path().rsplit('/').next().unwrap();
        let job = script.jobs.iter().find(|job| job["job"]["id"] == id);
        return match job {
            Some(job) => Json(&job["job"]).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if script.busy {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let key = headers["idempotency-key"].to_str().unwrap();
    let job = json!({
        "id": format!("00000000-0000-4000-8000-{:012}", script.jobs.len() + 1),
        "request": serde_json::from_slice::<Value>(&body).unwrap(),
        "status": "queued",
        "idempotency_sha256": digest(key.as_bytes()),
    });
    script.jobs.push(json!({"key": key, "job": job}));
    (StatusCode::ACCEPTED, Json(job)).into_response()
}
