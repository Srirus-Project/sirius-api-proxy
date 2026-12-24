//! A game session for a Global account: the PlayerLogin call, what it sends and what it answers.
use super::{revalidate::sdk_refused, state::Session};
use crate::{
    accounts::{Account, Auth},
    client::GameClient,
    rpc::{header_value, Exchange},
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc::PLAYER_LOGIN};
use sirius_global_sdk::{Device, SdkAccount};
use sirius_protocol::ProtocolBundle;
use std::sync::Arc;

/// OneSDK channel constants of the Global Google-channel APK (`one_global_*` resources),
/// verified live: they are the same for every server. The server is chosen by the API root.
const GLOBAL_CHANNEL_ID: u32 = 2001;
const BRAND_ID: u32 = 5;
const AREA_ID: u32 = 6;
const CLIENT_PACKAGE: &str = "com.bilibili.sirius";
/// Longest player ID and credential that a login may answer.
const MAX_HEADER_VALUE: usize = 4096;

impl GameClient {
    /// Game headers for `account`. A Global account without a session logs in first: SDK
    /// `cache.login` unless the identity's shared session is still valid (another region, or
    /// a persisted session, revalidated it and no TOKEN_* signal or expiry intervened), then
    /// PlayerLogin, bounded by the login interval and daily cap. The caller holds the account's
    /// session lock, so concurrent calls trigger at most one login. Nothing here is retried.
    pub(crate) async fn account_auth(
        &self,
        protocol: &ProtocolBundle,
        account: &Account,
        deadline: tokio::time::Instant,
    ) -> Result<Auth, AppError> {
        if let Some(auth) = account.auth() {
            return Ok(auth);
        }
        let Some(g) = account.global() else {
            return Err(AppError::AccountUnavailable);
        };
        let (Some(login), Some(sdk)) = (&self.settings.global_login, &self.sdk) else {
            return Err(AppError::AccountUnavailable);
        };
        let policy = &self.settings.account_pool;
        let region = self.settings.region.name();
        let now = std::time::Instant::now();
        let refusal_retry = chrono::Duration::seconds(login.sdk_refusal_retry_seconds as i64);
        // A refused identity (in any region, before a restart too) is not retried before the
        // refusal retry time: repeating it only deepens a risk-control block.
        if let Some(refusal) = g.sdk.refusal(Utc::now(), refusal_retry) {
            sdk_refused(account, g, refusal.code, region);
            return Err(AppError::AccountUnavailable);
        }
        {
            let mut state = g.state();
            if let Some(until) = state.next_allowed(now, login) {
                drop(state);
                account.cool_down(until);
                tracing::warn!(
                    error_code = "global_login_rate_limited",
                    account = %account.name,
                    region,
                    "Global login deferred by the login interval or daily cap"
                );
                return Err(AppError::AccountUnavailable);
            }
        }
        let (sdk_account, generation) = match g.sdk.reusable(Utc::now()) {
            Some(shared) => {
                g.state().attempts.push_back(now);
                shared
            }
            None => {
                // One cache.login per identity at a time across regions (and processes sharing
                // the state directory); a waiter reuses the result instead of sending its own.
                let seen = g.sdk.attempts();
                let _revalidation = tokio::time::timeout_at(deadline, g.sdk.login.lock())
                    .await
                    .map_err(|_| AppError::Timeout)?;
                let _exclusive = g.sdk.exclusive(deadline).await?;
                if let Some(refusal) = g.sdk.refusal(Utc::now(), refusal_retry) {
                    sdk_refused(account, g, refusal.code, region);
                    return Err(AppError::AccountUnavailable);
                }
                match g.sdk.reusable(Utc::now()) {
                    Some(shared) => {
                        g.state().attempts.push_back(now);
                        shared
                    }
                    // A cache.login of another region completed and failed since this request
                    // began: repeating it at once would only multiply SDK requests. The next
                    // request may try.
                    None if g.sdk.attempts() != seen => return Err(AppError::UpstreamUnavailable),
                    None => self.revalidate(account, g, sdk, now, deadline).await?,
                }
            }
        };
        g.state().sdk_generation = generation;
        let request = login_request(
            &sdk_account,
            &g.identity.device,
            &self.settings.client_version,
        );
        let login_auth = Auth {
            account: account.name.clone(),
            player_id: String::new(),
            credential: String::new(),
            bid: Some(sdk_account.uid.clone()),
        };
        let Exchange { result, code, .. } = self
            .execute_once(protocol, PLAYER_LOGIN, request, Some(&login_auth), deadline)
            .await;
        let session = match &result {
            Ok(value) => parse_login(value),
            Err(_) => None,
        };
        let Some(session) = session else {
            let result = result.and(Err(AppError::Protocol));
            let charge = self.path.charge();
            account.global_signal(&result, code.as_deref(), policy, login, charge);
            self.settle_charge(account, charge);
            tracing::warn!(
                error_code = code.as_deref().unwrap_or("global_login_failed"),
                account = %account.name,
                region,
                "Global PlayerLogin failed; no retry"
            );
            return Err(match result {
                Err(AppError::Timeout) => AppError::Timeout,
                // Game-wide: not an account or node fault (the account was not penalized).
                Err(AppError::Maintenance(status)) => AppError::Maintenance(status),
                _ => AppError::AccountUnavailable,
            });
        };
        if g.expected_player_id
            .as_ref()
            .is_some_and(|expected| expected != &session.player_id)
        {
            {
                let mut s = g.state();
                s.last_error_code = Some("PLAYER_MISMATCH".into());
                s.last_sdk_code = None;
            }
            account.disable();
            tracing::error!(
                error_code = "PLAYER_MISMATCH",
                account = %account.name,
                region,
                "Global PlayerLogin returned a different player than the identity file pins; account disabled"
            );
            return Err(AppError::AccountUnavailable);
        }
        let auth = Auth {
            account: account.name.clone(),
            player_id: session.player_id.clone(),
            credential: session.credential.clone(),
            bid: Some(sdk_account.uid.clone()),
        };
        tracing::info!(
            account = %account.name,
            region,
            new_player = session.is_new_user,
            "Global PlayerLogin succeeded"
        );
        let mut state = g.state();
        state.session = Some(Arc::new(session));
        state.last_login_at = Some(Utc::now());
        Ok(auth)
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

/// Result of a login as parsed from the PlayerLogin response.
pub(crate) fn parse_login(value: &Value) -> Option<Session> {
    let credential = value.get("credential")?;
    let player_id = credential.get("id")?.as_str()?.to_owned();
    let secret = credential.get("credential")?.as_str()?.to_owned();
    let usable = |value: &str| value.len() <= MAX_HEADER_VALUE && header_value(value);
    if !usable(&player_id) || !usable(&secret) {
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
