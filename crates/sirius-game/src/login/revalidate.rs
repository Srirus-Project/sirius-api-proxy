//! The SDK side of a login: the client for it, `cache.login`, when it may be sent and what a refusal
//! does to an account.
use super::GlobalAccount;
use crate::{
    accounts::Account,
    client::GameClient,
    metrics::{waiting, Lock},
    path::UpstreamAttempt,
    path_health::{Outcome, PathHealth},
    settings::GameSettings,
};
use chrono::Utc;
use sirius_core::{error::AppError, file_lock::Exclusive, secret::secret};
use sirius_global_sdk::{OriginPolicy, SdkAccount, SdkClient, SdkError, CAPTCHA_CODE};
use sirius_net::proxy::http_proxy;
use std::time::{Duration, Instant};

/// Why a `cache.login` is sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SdkLogin {
    /// A call needs a game session.
    Call,
    Keepalive,
}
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
    let login = settings.required_login()?;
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
/// Proof that nobody else revalidates the SDK identity: no other region of this process, and no
/// other process that shares the state directory. Only [`GlobalAccount::lock_revalidation`] makes
/// one. It says nothing about the game session, so whoever has only this may not log in.
pub(crate) struct RevalidationGuard<'a> {
    global: &'a GlobalAccount,
    /// Released before the lock of this process, so that the next region finds it free. None
    /// without a state directory, or when its lock file cannot be used.
    _between_processes: Option<Exclusive>,
    _between_regions: tokio::sync::MutexGuard<'a, ()>,
}
impl GlobalAccount {
    /// Waits until `deadline`. The SDK session then also knows what other processes wrote.
    pub(crate) async fn lock_revalidation(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<RevalidationGuard<'_>, AppError> {
        let between_regions = tokio::time::timeout_at(deadline, self.sdk.login.lock())
            .await
            .map_err(|_| AppError::Timeout)?;
        Ok(RevalidationGuard {
            global: self,
            _between_processes: self.sdk.exclusive(deadline).await?,
            _between_regions: between_regions,
        })
    }
}
impl GameClient {
    /// Disables an account whose SDK identity is under a refusal received earlier (possibly by
    /// another region or before a restart), without sending anything.
    pub(super) fn admit_identity(
        &self,
        account: &Account,
        global: &GlobalAccount,
    ) -> Result<(), AppError> {
        let Some(refusal) = global.refusal() else {
            return Ok(());
        };
        let error = if refusal.code == CAPTCHA_CODE {
            SdkError::Captcha
        } else {
            SdkError::Refused(refusal.code)
        };
        global.state().failed(error.code(), error.sdk_code());
        account.disable();
        tracing::warn!(
            error_code = error.code(),
            sdk_code = error.sdk_code(),
            account = %account.name,
            region = self.settings.region.name(),
            "Global SDK identity is under an earlier refusal; not retried before sdk_refusal_retry_seconds"
        );
        Err(AppError::AccountUnavailable)
    }
    /// The SDK user for a login that began at `now`, and the generation of the SDK session it is
    /// from: the shared one while it may be used, or a revalidated one. The login counts from here
    /// on, unless nothing could be sent.
    pub(super) async fn sdk_account(
        &self,
        account: &Account,
        global: &GlobalAccount,
        sdk: &SdkClient,
        now: Instant,
        deadline: tokio::time::Instant,
    ) -> Result<(SdkAccount, u64), AppError> {
        if let Some(shared) = global.sdk.reusable(Utc::now()) {
            global.state().attempted(now);
            return Ok(shared);
        }
        // One cache.login per identity at a time across regions (and processes sharing the state
        // directory); a waiter reuses the result instead of sending its own.
        let seen = global.sdk.attempts();
        let held = self.wait_for_identity(global, deadline).await?;
        self.admit_identity(account, global)?;
        if let Some(shared) = global.sdk.reusable(Utc::now()) {
            global.state().attempted(now);
            return Ok(shared);
        }
        // A cache.login of another region completed and failed since this request began:
        // repeating it at once would only multiply SDK requests. The next request may try.
        if global.sdk.attempts() != seen {
            return Err(AppError::UpstreamUnavailable);
        }
        self.revalidate(SdkLogin::Call, account, &held, sdk, now, deadline)
            .await
    }
    /// The SDK keepalive of one account: a `cache.login` when the last success of its identity is
    /// at least `global_login.sdk_keepalive_seconds` old. Returns whether one succeeded. It does
    /// not wait for the calls of the account, whose game session stays as it is.
    pub(crate) async fn revalidate_when_due(&self, account: &Account) -> bool {
        let (Some(global), Some(sdk)) = (account.global(), &self.sdk) else {
            return false;
        };
        if account.is_disabled() || !global.keepalive_due() {
            return false;
        }
        let now = Instant::now();
        let timeout = Duration::from_millis(global.config.sdk_timeout_ms * 2);
        let deadline = tokio::time::Instant::now() + timeout;
        let Ok(held) = self.wait_for_identity(global, deadline).await else {
            return false;
        };
        // Another region (or process) may have revalidated while this one waited.
        if !global.keepalive_due() || global.next_login(now).is_some() {
            return false;
        }
        self.revalidate(SdkLogin::Keepalive, account, &held, sdk, now, deadline)
            .await
            .is_ok()
    }
    async fn wait_for_identity<'a>(
        &self,
        global: &'a GlobalAccount,
        deadline: tokio::time::Instant,
    ) -> Result<RevalidationGuard<'a>, AppError> {
        let taking = global.lock_revalidation(deadline);
        waiting(self.settings.region, Lock::SdkLogin, taking).await
    }
    /// SDK `cache.login` of the identity that `held` locks; `account` is the one that asks for it.
    /// An open SDK path refuses before the attempt is counted: it spends no login.
    async fn revalidate(
        &self,
        purpose: SdkLogin,
        account: &Account,
        held: &RevalidationGuard<'_>,
        sdk: &SdkClient,
        now: Instant,
        deadline: tokio::time::Instant,
    ) -> Result<(SdkAccount, u64), AppError> {
        let global = held.global;
        let region = self.settings.region.name();
        let _sdk_ticket = self
            .sdk_path
            .as_ref()
            .and_then(PathHealth::admit)
            .ok_or(AppError::UpstreamUnavailable)?;
        global.state().attempted(now);
        let session = &global.sdk;
        let identity = &global.identity;
        let base = session.base().unwrap_or_else(|| identity.sdk.clone());
        let mut attempt = UpstreamAttempt::sdk(self, purpose, deadline);
        let outcome = tokio::time::timeout_at(deadline, sdk.cache_login(&identity.device, &base))
            .await
            .unwrap_or(Err(SdkError::Transport));
        session.completed();
        attempt.over(match &outcome {
            Err(error) if error.transient() => Some(Outcome::Fault(error.code())),
            Err(SdkError::Config) => None,
            _ => Some(Outcome::Healthy),
        });
        attempt.ended(outcome.as_ref().map(|_| ()).map_err(|error| error.code()));
        drop(attempt);
        match outcome {
            Ok(refreshed) => {
                let generation = session.validated(refreshed.clone());
                Ok((refreshed, generation))
            }
            Err(error) => {
                global.state().failed(error.code(), error.sdk_code());
                // Shared with every region and kept across restarts (with a state directory).
                match error {
                    SdkError::Refused(code) => session.refused(code),
                    SdkError::Captcha => session.refused(CAPTCHA_CODE),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login::LoginConfig;
    use sirius_core::region::Region;
    use sirius_global_sdk::SdkSessions;
    use sirius_testkit::sdk::identity_file;
    use std::path::Path;

    /// The lock belongs to the identity, not to the account or the region.
    #[tokio::test]
    async fn a_revalidation_guard_keeps_other_regions_and_processes_out_until_it_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        let identity = identity_file(root.path(), serde_json::json!({}));
        let state = root.path().join("state");
        let process = |directory: Option<&Path>| {
            let sessions = SdkSessions::open(directory).unwrap();
            [Region::Hk, Region::En].map(|region| {
                let config = LoginConfig::default();
                GlobalAccount::load(&identity, region, config, &sessions).unwrap()
            })
        };
        let soon = || tokio::time::Instant::now() + Duration::from_millis(200);
        for directory in [None, Some(state.as_path())] {
            let ours = process(directory);
            let theirs = process(directory);
            let held = ours[0].lock_revalidation(soon()).await.unwrap();
            assert_eq!(held._between_processes.is_some(), directory.is_some());
            let refused = ours[1].lock_revalidation(soon()).await;
            assert!(matches!(refused, Err(AppError::Timeout)));
            // Processes know of each other through the state directory only.
            let other = theirs[0].lock_revalidation(soon()).await;
            match directory {
                None => drop(other.unwrap()),
                Some(_) => assert!(matches!(other, Err(AppError::Timeout))),
            }
            drop(held);
            drop(ours[1].lock_revalidation(soon()).await.unwrap());
            drop(theirs[0].lock_revalidation(soon()).await.unwrap());
        }
    }
}
