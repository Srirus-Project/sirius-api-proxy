//! Global (HK/EN/KR) OneSDK guest requests: `tourist.login` creates a guest identity and
//! `cache.login` revalidates one. Requests go only to the three official HTTPS origins, never
//! follow redirects, are never retried and read at most 1 MiB.
use crate::{
    device::Device,
    error::{SdkError, CAPTCHA_CODE},
    identity::{header_safe, text, SdkAccount},
    origin::OriginPolicy,
    signing::{form_encode, prepare},
};
use serde_json::Value;
use std::time::Duration;

pub const TOURIST_LOGIN: &str = "/gapi/client/tourist.login";
pub const CACHE_LOGIN: &str = "/gapi/client/cache.login";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 BSGameSDK";
const ONE_SDK_VERSION: &str = "1.25.0";

/// Interpret an SDK envelope. `previous` is the identity a `cache.login` revalidated.
pub(crate) fn interpret(
    body: &Value,
    previous: Option<&SdkAccount>,
) -> Result<SdkAccount, SdkError> {
    let code = body
        .get("code")
        .and_then(Value::as_i64)
        .filter(|_| body.get("code").is_some_and(Value::is_number))
        .ok_or(SdkError::Protocol)?;
    if code == CAPTCHA_CODE {
        return Err(SdkError::Captcha);
    }
    if code != 0 {
        return Err(SdkError::Refused(code));
    }
    let data = body
        .get("data")
        .and_then(Value::as_object)
        .ok_or(SdkError::Identity)?;
    let uid = data.get("uid").and_then(text).ok_or(SdkError::Identity)?;
    let id_token = data
        .get("id_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mid = data.get("mid").and_then(text);
    let account = match previous {
        Some(previous) => {
            if uid != previous.uid {
                return Err(SdkError::Identity);
            }
            // CacheLoginActivity restores the original access key on the returned User.
            SdkAccount {
                uid,
                access_key: previous.access_key.clone(),
                id_token: id_token.unwrap_or_else(|| previous.id_token.clone()),
                mid: mid.or_else(|| previous.mid.clone()),
            }
        }
        None => SdkAccount {
            uid,
            access_key: data
                .get("access_key")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(SdkError::Identity)?,
            id_token: id_token.unwrap_or_default(),
            mid,
        },
    };
    if !header_safe(&account.uid)
        || !header_safe(&account.access_key)
        || !(account.id_token.is_empty() || header_safe(&account.id_token))
    {
        return Err(SdkError::Identity);
    }
    Ok(account)
}

/// HTTPS client for one allowed SDK origin (plain HTTP only with the origin policy of tests).
pub struct SdkClient {
    http: reqwest::Client,
    origin: String,
    app_key: String,
    app_ver: String,
}
impl SdkClient {
    /// `app_ver` is the client version (semver) the deployment presents to the game.
    pub fn new(
        origin: &str,
        app_key: String,
        app_ver: &str,
        timeout: Duration,
        proxy: Option<reqwest::Proxy>,
        origins: OriginPolicy,
    ) -> Result<Self, SdkError> {
        if !origins.allows(origin)
            || app_key.trim().is_empty()
            || semver::Version::parse(app_ver).is_err()
        {
            return Err(SdkError::Config);
        }
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .https_only(origins == OriginPolicy::Official)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .timeout(timeout);
        if let Some(proxy) = proxy {
            builder = builder.proxy(proxy);
        }
        Ok(Self {
            http: builder.build().map_err(|_| SdkError::Config)?,
            origin: origin.to_owned(),
            app_key,
            app_ver: app_ver.to_owned(),
        })
    }
    fn now_ms() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    }
    /// Create a new guest identity. Sent exactly once; never retried.
    pub async fn tourist_login(&self, device: &Device) -> Result<SdkAccount, SdkError> {
        device.validate().map_err(|_| SdkError::Config)?;
        let parameters = prepare(device, &self.app_ver, &self.app_key, Self::now_ms(), None);
        let body = self.post(TOURIST_LOGIN, form_encode(&parameters)).await?;
        interpret(&body, None)
    }
    /// Revalidate an existing identity; the uid must not change and the access key is kept.
    pub async fn cache_login(
        &self,
        device: &Device,
        account: &SdkAccount,
    ) -> Result<SdkAccount, SdkError> {
        device.validate().map_err(|_| SdkError::Config)?;
        let parameters = prepare(
            device,
            &self.app_ver,
            &self.app_key,
            Self::now_ms(),
            Some(account),
        );
        let body = self.post(CACHE_LOGIN, form_encode(&parameters)).await?;
        interpret(&body, Some(account))
    }
    async fn post(&self, path: &str, body: String) -> Result<Value, SdkError> {
        let mut response = self
            .http
            .post(format!("{}{path}", self.origin))
            .header("content-type", "application/x-www-form-urlencoded")
            .header("api-version", "1")
            .header("one-sdk-ver", ONE_SDK_VERSION)
            .body(body)
            .send()
            .await
            .map_err(|_| SdkError::Transport)?;
        if response.status() != reqwest::StatusCode::OK
            || response
                .content_length()
                .is_some_and(|n| n > MAX_RESPONSE_BYTES as u64)
        {
            return Err(SdkError::Protocol);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| SdkError::Transport)? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(SdkError::Protocol);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(Value::is_object)
            .ok_or(SdkError::Protocol)
    }
}
