//! The SDK side of a login: the client for it, `cache.login` and what a refusal does to an account.
use super::GlobalAccount;
use crate::{
    accounts::Account,
    client::GameClient,
    path::UpstreamAttempt,
    path_health::{Outcome, PathHealth},
    settings::GameSettings,
};
use sirius_core::{error::AppError, secret::secret};
use sirius_global_sdk::{OriginPolicy, SdkAccount, SdkClient, SdkError, CAPTCHA_CODE};
use sirius_net::proxy::http_proxy;
use std::time::Duration;

/// SDK client for Global identity accounts. It uses the upstream proxy of game calls, if any.
pub(crate) fn sdk_client(
    settings: &GameSettings,
    origins: OriginPolicy,
) -> Result<Option<SdkClient>, AppError> {
    if !settings
        .accounts
        .iter()
        .any(|a| a.global_identity_file.is_some())
    {
        return Ok(None);
    }
    let login = settings.global_login.as_ref().ok_or(AppError::Config(
        "HK/EN/KR accounts require a global_login section",
    ))?;
    let key = secret(&login.sdk_app_key_env)?;
    let proxy = match &settings.upstream.proxy_url_env {
        None => None,
        Some(name) => {
            let url = secret(name)?;
            let authorization = settings.upstream.proxy_authorization_env.as_ref();
            let authorization = authorization.map(|name| secret(name)).transpose()?;
            let proxy = http_proxy(&url, authorization.as_deref())
                .map_err(|_| AppError::Config("invalid upstream proxy configuration"))?;
            Some(proxy)
        }
    };
    SdkClient::new(
        &login.sdk_origin,
        key,
        &settings.client_version,
        Duration::from_millis(login.sdk_timeout_ms),
        proxy,
        origins,
    )
    .map(Some)
    .map_err(|_| AppError::Config("invalid Global SDK configuration"))
}
/// Disables an account whose SDK identity is under a refusal received earlier (possibly by
/// another region or before a restart), without sending anything.
pub(super) fn sdk_refused(account: &Account, g: &GlobalAccount, code: i64, region: &str) {
    let error = if code == CAPTCHA_CODE {
        SdkError::Captcha
    } else {
        SdkError::Refused(code)
    };
    {
        let mut s = g.state();
        s.last_error_code = Some(error.code().into());
        s.last_sdk_code = error.sdk_code();
    }
    account.disable();
    tracing::warn!(
        error_code = error.code(),
        sdk_code = error.sdk_code(),
        account = %account.name,
        region,
        "Global SDK identity is under an earlier refusal; not retried before sdk_refusal_retry_seconds"
    );
}
impl GameClient {
    /// SDK `cache.login` of `g`'s identity, under its revalidation lock. An open SDK path refuses
    /// before the attempt is counted: it spends no login.
    pub(crate) async fn revalidate(
        &self,
        account: &Account,
        g: &GlobalAccount,
        sdk: &SdkClient,
        now: std::time::Instant,
        deadline: tokio::time::Instant,
    ) -> Result<(SdkAccount, u64), AppError> {
        let region = self.settings.region.name();
        let _sdk_ticket = self
            .sdk_path
            .as_ref()
            .and_then(PathHealth::admit)
            .ok_or(AppError::UpstreamUnavailable)?;
        g.state().attempts.push_back(now);
        let base = g.sdk.base().unwrap_or_else(|| g.identity.sdk.clone());
        let mut attempt = UpstreamAttempt {
            client: self,
            sdk: true,
            source: None,
            deadline,
            sent: true,
            outcome: None,
            code: None,
            announcement: None,
        };
        let outcome = tokio::time::timeout_at(deadline, sdk.cache_login(&g.identity.device, &base))
            .await
            .unwrap_or(Err(SdkError::Transport));
        g.sdk.completed();
        attempt.outcome = Some(match &outcome {
            Err(error) if error.transient() => Some(Outcome::Fault(error.code())),
            Err(SdkError::Config) => None,
            _ => Some(Outcome::Healthy),
        });
        drop(attempt);
        match outcome {
            Ok(refreshed) => {
                let generation = g.sdk.validated(refreshed.clone());
                Ok((refreshed, generation))
            }
            Err(error) => {
                {
                    let mut s = g.state();
                    s.last_error_code = Some(error.code().into());
                    s.last_sdk_code = error.sdk_code();
                }
                // Shared with every region and kept across restarts (with a state directory).
                match error {
                    SdkError::Refused(code) => g.sdk.refused(code),
                    SdkError::Captcha => g.sdk.refused(CAPTCHA_CODE),
                    _ => {}
                }
                // Transient failures belong to the SDK path; the login interval and daily
                // cap already bound this account's retries.
                if !error.transient() {
                    account.disable();
                }
                tracing::warn!(
                    error_code = error.code(),
                    sdk_code = error.sdk_code(),
                    account = %account.name,
                    region,
                    "Global SDK cache.login failed; no retry"
                );
                Err(if tokio::time::Instant::now() >= deadline {
                    AppError::Timeout
                } else {
                    AppError::AccountUnavailable
                })
            }
        }
    }
}
