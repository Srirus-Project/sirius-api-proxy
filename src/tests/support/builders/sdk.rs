//! A OneSDK mock with one guest identity.

use crate::{
    global_sdk,
    tests::support::{peer_http_server, write_private},
};
use bytes::Bytes;
use hyper::header::HeaderMap;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(crate) const UID: &str = "7318842196";
pub(crate) const ACCESS_KEY: &str = "SECRETACCESSKEY-a1";
pub(crate) const ID_TOKEN: &str = "SECRETIDTOKEN-b2";
pub(crate) const REFRESHED_ID_TOKEN: &str = "SECRETIDTOKEN-refreshed";
pub(crate) const UDID: &str = "SECRETUDID-c3";
pub(crate) const UNITY_ID: &str = "5ec2e7a11d0000000000000000000abc";
pub(crate) const APP_KEY: &str = "fixture-app-key";

/// Scripted SDK "code" answered with HTTP 502 instead of an envelope (SDK_PROTOCOL).
pub(crate) const SDK_HTTP_ERROR: i64 = i64::MIN;

/// Local OneSDK mock: verifies every signature and answers tourist/cache login.
type SdkRequests = Arc<Mutex<Vec<(String, HeaderMap, BTreeMap<String, String>)>>>;

pub(crate) struct SdkMock {
    pub(crate) url: String,
    pub(crate) requests: SdkRequests,
    pub(crate) codes: Arc<Mutex<VecDeque<i64>>>,
    /// Scripted `id_token`s of successful `cache.login` answers (default REFRESHED_ID_TOKEN).
    pub(crate) tokens: Arc<Mutex<VecDeque<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SdkMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SdkMock {
    pub(crate) fn count(&self, path: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.0 == path)
            .count()
    }
}

pub(crate) async fn sdk_mock() -> SdkMock {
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
    let (url, task) = peer_http_server(app).await;
    SdkMock {
        url,
        requests,
        codes,
        tokens,
        task,
    }
}

pub(crate) fn device() -> Value {
    json!({"udid": UDID, "model": "SM-FIXTURE", "pf_ver": "12", "dp": "1080*1920", "net": "4",
           "operators": "5", "adid": "", "lang": "en", "time_zone": "UTC", "isRoot": "0",
           "unity_device_model": "Fixture SM-FIXTURE",
           "unity_operating_system": "Android OS 12 / API-32 (FIXTURE)",
           "unity_device_id": UNITY_ID})
}

pub(crate) fn identity_file(dir: &Path, players: Value) -> PathBuf {
    let path = dir.join(format!("identity-{}.json", uuid::Uuid::new_v4().simple()));
    write_private(
        &path,
        &json!({"schema": 1, "sdk": {"uid": UID, "access_key": ACCESS_KEY, "id_token": ID_TOKEN},
                "device": device(), "players": players}),
    );
    path
}

pub(crate) fn app_key_env() -> String {
    let name = format!("SIRIUS_TEST_SDK_KEY_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, APP_KEY);
    name
}
