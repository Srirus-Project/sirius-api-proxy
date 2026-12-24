//! Global (HK/EN/KR) accounts: an SDK guest identity file per account and the in-memory game
//! session obtained from `PlayerLogin`. Identity values and sessions never implement Debug or
//! Serialize, are never logged and never appear in status, errors or cache keys.
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sirius_core::{error::AppError, region::Region};
// The old path of these, until their last user names `sirius-global-sdk` itself.
pub use sirius_global_sdk::{bootstrap, BootstrapOptions, Identity};
use sirius_global_sdk::{
    Device, OriginPolicy, SdkAccount, SdkSession, SdkSessions, DEFAULT_SDK_ORIGIN,
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// OneSDK channel constants of the Global Google-channel APK (`one_global_*` resources),
/// verified live: they are the same for every server. The server is chosen by the API root.
pub const GLOBAL_CHANNEL_ID: u32 = 2001;
pub const BRAND_ID: u32 = 5;
pub const AREA_ID: u32 = 6;
pub const CLIENT_PACKAGE: &str = "com.bilibili.sirius";
const DAY: Duration = Duration::from_secs(86_400);

/// `global_login` configuration section (HK/EN/KR only).
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoginConfig {
    /// One of the three official SDK origins.
    pub sdk_origin: String,
    /// Environment variable holding the APK `one_appkey` used to sign SDK requests.
    pub sdk_app_key_env: String,
    /// Deadline of one SDK request.
    pub sdk_timeout_ms: u64,
    /// Minimum time between two login attempts of one account.
    pub login_min_interval_seconds: u64,
    /// Login attempts allowed per account in any rolling 24 hours.
    pub max_logins_per_day: u32,
    /// Cooldown after an `AEGIS_*` (login queue / server full) signal.
    pub aegis_cooldown_seconds: u64,
    /// `CONCURRENT_DEVICE` signals per rolling 24 hours that disable the account.
    pub concurrent_device_limit: u32,
    /// Directory keeping each SDK identity's revalidated session and refusal across restarts
    /// (see [`SdkSessions`]). Without it they live in memory only. Every region of a
    /// deployment must name the same directory.
    pub state_directory: Option<PathBuf>,
    /// How long an SDK refusal stops logins of the identity in every region, restarts
    /// included, before one `cache.login` may try again.
    pub sdk_refusal_retry_seconds: u64,
    /// A revalidated identity whose last successful `cache.login` is this old is revalidated
    /// in the background. Each `cache.login` extends the SDK `access_key` to 30 days, so an
    /// identity whose game session stays up (or that serves no request) does not lapse.
    pub sdk_keepalive_seconds: u64,
}
impl Default for LoginConfig {
    fn default() -> Self {
        Self {
            sdk_origin: DEFAULT_SDK_ORIGIN.into(),
            sdk_app_key_env: "SIRIUS_GLOBAL_SDK_APP_KEY".into(),
            sdk_timeout_ms: 15_000,
            login_min_interval_seconds: 300,
            max_logins_per_day: 24,
            aegis_cooldown_seconds: 900,
            concurrent_device_limit: 3,
            state_directory: None,
            sdk_refusal_retry_seconds: 86_400,
            sdk_keepalive_seconds: 20 * 86_400,
        }
    }
}
impl LoginConfig {
    pub fn validate(&self, origins: OriginPolicy) -> Result<(), AppError> {
        if !origins.allows(&self.sdk_origin) {
            return Err(AppError::Config(
                "global_login.sdk_origin must be one of the official SDK HTTPS origins",
            ));
        }
        if self.sdk_app_key_env.is_empty()
            || !(1_000..=60_000).contains(&self.sdk_timeout_ms)
            || self.login_min_interval_seconds > 86_400
            || !(1..=100).contains(&self.max_logins_per_day)
            || !(60..=86_400).contains(&self.aegis_cooldown_seconds)
            || !(1..=100).contains(&self.concurrent_device_limit)
            || !(3_600..=30 * 86_400).contains(&self.sdk_refusal_retry_seconds)
            || !(86_400..=28 * 86_400).contains(&self.sdk_keepalive_seconds)
            || self
                .state_directory
                .as_ref()
                .is_some_and(|d| d.as_os_str().is_empty())
        {
            return Err(AppError::Config(
                "global_login values exceed supported bounds",
            ));
        }
        Ok(())
    }
}

/// The in-memory game session of one Global account in one region.
pub(crate) struct Session {
    pub player_id: String,
    pub credential: String,
    pub is_new_user: bool,
    pub cp_server_name: String,
}

/// Login lifecycle of one Global account. Guarded by a std mutex that is never held across
/// an await; logins themselves are serialized by the account's session lock.
#[derive(Default)]
pub(crate) struct LoginState {
    pub session: Option<Arc<Session>>,
    /// Generation of the shared SDK session the last PlayerLogin used (see
    /// [`SdkSession::mark_stale`]).
    pub sdk_generation: u64,
    /// Login attempts (SDK + PlayerLogin) within the last 24 hours.
    pub attempts: VecDeque<Instant>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub last_error_code: Option<String>,
    /// The SDK's numeric code when the last error was `SDK_REFUSED`.
    pub last_sdk_code: Option<i64>,
    /// Session invalidations since the last successful authenticated call.
    pub invalidations: u32,
    pub concurrent_device: VecDeque<Instant>,
}
impl LoginState {
    pub fn prune(&mut self, now: Instant) {
        while self
            .attempts
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= DAY)
        {
            self.attempts.pop_front();
        }
        while self
            .concurrent_device
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= DAY)
        {
            self.concurrent_device.pop_front();
        }
    }
    /// When the next login attempt is allowed, if not now.
    pub fn next_allowed(&mut self, now: Instant, config: &LoginConfig) -> Option<Instant> {
        self.prune(now);
        let interval = Duration::from_secs(config.login_min_interval_seconds);
        let by_interval = self
            .attempts
            .back()
            .map(|t| *t + interval)
            .filter(|t| *t > now);
        let by_cap = (self.attempts.len() >= config.max_logins_per_day as usize)
            .then(|| self.attempts.front().map(|t| *t + DAY))
            .flatten();
        by_interval.into_iter().chain(by_cap).max()
    }
}

/// One configured Global account: its identity, optional region pin, login state and the SDK
/// session it shares with the other regions' accounts of the same identity.
pub(crate) struct GlobalAccount {
    pub identity: Identity,
    pub expected_player_id: Option<String>,
    pub sdk: Arc<SdkSession>,
    pub state: std::sync::Mutex<LoginState>,
}
impl GlobalAccount {
    pub fn new(identity: Identity, region: Region, sessions: &SdkSessions) -> Self {
        Self {
            expected_player_id: identity.players.get(region.name()).cloned(),
            sdk: sessions.session(&identity.sdk),
            identity,
            state: std::sync::Mutex::new(LoginState::default()),
        }
    }
    pub fn state(&self) -> std::sync::MutexGuard<'_, LoginState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// PlayerLogin request JSON (Protobuf JSON names of the verified Global descriptor). `platform`
/// (the client sends 0) and `uuid.adId` (empty) are default values and are not serialized.
pub(crate) fn login_request(sdk: &SdkAccount, device: &Device, client_version: &str) -> Value {
    let mut request = json!({
        "sdkUid": sdk.uid,
        "sdkAccessToken": sdk.access_key,
        "deviceModel": device.unity_device_model,
        "operatingSystem": device.unity_operating_system,
        "clientVersion": client_version,
        "uuid": {"identifier": device.unity_device_id},
        "clientPackage": CLIENT_PACKAGE,
        "globalChannelId": GLOBAL_CHANNEL_ID,
        "brandId": BRAND_ID,
        "areaId": AREA_ID,
    });
    if !sdk.id_token.is_empty() {
        request["idToken"] = json!(sdk.id_token);
    }
    request
}

/// Whether the game can be sent `value` as a header. A blank value is an error too.
fn header_value(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 4096
        && value.parse::<hyper::header::HeaderValue>().is_ok()
}
/// Result of a login as parsed from the PlayerLogin response.
pub(crate) fn parse_login(value: &Value) -> Option<Session> {
    let credential = value.get("credential")?;
    let player_id = credential.get("id")?.as_str()?.to_owned();
    let secret = credential.get("credential")?.as_str()?.to_owned();
    if !header_value(&player_id) || !header_value(&secret) {
        return None;
    }
    Some(Session {
        player_id,
        credential: secret,
        is_new_user: value.get("isNewUser").and_then(Value::as_u64).unwrap_or(0) != 0,
        cp_server_name: value
            .get("cpServerName")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= 128 && !s.chars().any(char::is_control))
            .unwrap_or_default()
            .to_owned(),
    })
}
