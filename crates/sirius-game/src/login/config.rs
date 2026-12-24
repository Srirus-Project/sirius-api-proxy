//! The `global_login` section.
use crate::settings::GameSettings;
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, Problems},
};
use sirius_global_sdk::{OriginPolicy, DEFAULT_SDK_ORIGIN};
use std::path::PathBuf;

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
    /// (see [`sirius_global_sdk::SdkSessions`]). Without it they live in memory only. Every region of a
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
        Ok(collect(|problems| self.check(problems, origins))?)
    }
    pub fn check(&self, problems: &mut Problems, origins: OriginPolicy) {
        problems.unless(
            origins.allows(&self.sdk_origin),
            "sdk_origin",
            "must be one of the official SDK HTTPS origins",
        );
        problems.present("sdk_app_key_env", &self.sdk_app_key_env);
        problems.range("sdk_timeout_ms", self.sdk_timeout_ms, 1_000..=60_000);
        problems.range(
            "login_min_interval_seconds",
            self.login_min_interval_seconds,
            0..=86_400,
        );
        problems.range("max_logins_per_day", self.max_logins_per_day, 1..=100);
        problems.range(
            "aegis_cooldown_seconds",
            self.aegis_cooldown_seconds,
            60..=86_400,
        );
        problems.range(
            "concurrent_device_limit",
            self.concurrent_device_limit,
            1..=100,
        );
        problems.range(
            "sdk_refusal_retry_seconds",
            self.sdk_refusal_retry_seconds,
            3_600..=30 * 86_400,
        );
        problems.range(
            "sdk_keepalive_seconds",
            self.sdk_keepalive_seconds,
            86_400..=28 * 86_400,
        );
        let directory = self.state_directory.as_ref();
        problems.unless(
            directory.is_none_or(|d| !d.as_os_str().is_empty()),
            "state_directory",
            "must not be empty",
        );
    }
}
impl GameSettings {
    /// The section, for a region with Global accounts.
    pub(crate) fn required_login(&self) -> Result<&LoginConfig, AppError> {
        self.global_login.as_ref().ok_or(AppError::Config(
            "HK/EN/KR accounts require a global_login section",
        ))
    }
}
