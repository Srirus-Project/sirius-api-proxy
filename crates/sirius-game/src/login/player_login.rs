//! A game session for a Global account: the PlayerLogin call, what it sends and what it answers.
use super::{state::Session, GlobalAccount};
use crate::{
    accounts::{Account, SessionGuard},
    client::GameClient,
    codes::CLIENT_UPDATE_REQUIRED,
    player::{sendable, Auth},
    rpc::{Caller, Exchange},
};
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc::PLAYER_LOGIN};
use sirius_global_sdk::{Device, SdkAccount};
use sirius_protocol::ProtocolBundle;
use std::time::Instant;

/// OneSDK channel constants of the Global Google-channel APK (`one_global_*` resources),
/// verified live: they are the same for every server. The server is chosen by the API root.
const GLOBAL_CHANNEL_ID: u32 = 2001;
const BRAND_ID: u32 = 5;
const AREA_ID: u32 = 6;
const CLIENT_PACKAGE: &str = "com.bilibili.sirius";
/// Longest player ID and credential that a login may answer.
const MAX_HEADER_VALUE: usize = 4096;

impl GameClient {
    /// The player to call as. A Global account without a game session logs in first: SDK
    /// `cache.login` unless the identity's shared session is still valid (another region, or
    /// a persisted session, revalidated it and no TOKEN_* signal or expiry intervened), then
    /// PlayerLogin, bounded by the login interval and daily cap. The session lock is held, so
    /// concurrent calls trigger at most one login. Nothing here is retried.
    pub(crate) async fn session_auth(
        &self,
        protocol: &ProtocolBundle,
        session: &SessionGuard<'_>,
        deadline: tokio::time::Instant,
    ) -> Result<Auth, AppError> {
        let account = session.account();
        if let Some(auth) = account.auth() {
            return Ok(auth);
        }
        let (Some(global), Some(sdk)) = (account.global(), &self.sdk) else {
            return Err(AppError::AccountUnavailable);
        };
        let now = Instant::now();
        // A refused identity (in any region, before a restart too) is not retried before the
        // refusal retry time: repeating it only deepens a risk-control block.
        self.admit_identity(account, global)?;
        self.admit_client(global).await?;
        self.admit_login(account, global, now)?;
        let (sdk_account, generation) = self
            .sdk_account(account, global, sdk, now, deadline)
            .await?;
        global.state().sdk_ready(generation);
        self.player_login(protocol, session, global, &sdk_account, deadline)
            .await
    }
    /// While the game demands a newer client it refuses every login, so none is spent on it. The next
    /// call that succeeds ends this, at the latest the Version call that a business call makes once
    /// the versions are too old. The demand itself has been logged.
    async fn admit_client(&self, global: &GlobalAccount) -> Result<(), AppError> {
        if !self.state.lock().await.version().client_outdated() {
            return Ok(());
        }
        global.state().failed(CLIENT_UPDATE_REQUIRED, None);
        Err(AppError::AccountUnavailable)
    }
    /// Cools the account down until its login interval and daily cap allow another attempt.
    fn admit_login(
        &self,
        account: &Account,
        global: &GlobalAccount,
        now: Instant,
    ) -> Result<(), AppError> {
        let Some(until) = global.next_login(now) else {
            return Ok(());
        };
        account.cool_down(until);
        tracing::warn!(
            error_code = "global_login_rate_limited",
            account = %account.name,
            region = self.settings.region.name(),
            "Global login deferred by the login interval or daily cap"
        );
        Err(AppError::AccountUnavailable)
    }
    /// One PlayerLogin with the SDK user `sdk_account`. It rotates the credential of the player,
    /// so nothing else of the account may run: `session` proves it.
    async fn player_login(
        &self,
        protocol: &ProtocolBundle,
        session: &SessionGuard<'_>,
        global: &GlobalAccount,
        sdk_account: &SdkAccount,
        deadline: tokio::time::Instant,
    ) -> Result<Auth, AppError> {
        let account = session.account();
        let region = self.settings.region.name();
        let request = login_request(
            sdk_account,
            &global.identity.device,
            &self.settings.client_version,
        );
        let caller = Caller::Login {
            account: &account.name,
            bid: &sdk_account.uid,
        };
        let Exchange { result, code, .. } = self
            .execute_once(protocol, PLAYER_LOGIN, request, caller, deadline)
            .await;
        let game_session =
            match result.and_then(|value| parse_login(&value).ok_or(AppError::Protocol)) {
                Ok(game_session) => game_session,
                Err(error) => {
                    self.report(account, Some(&error), code.as_deref());
                    tracing::warn!(
                        error_code = code.as_deref().unwrap_or("global_login_failed"),
                        account = %account.name,
                        region,
                        "Global PlayerLogin failed; no retry"
                    );
                    return Err(match error {
                        // Game-wide: not an account or node fault (the account was not penalized).
                        AppError::Timeout | AppError::Maintenance(_) => error,
                        _ => AppError::AccountUnavailable,
                    });
                }
            };
        if global.expects(&game_session.player_id) == Some(false) {
            global.state().failed("PLAYER_MISMATCH", None);
            account.disable();
            tracing::error!(
                error_code = "PLAYER_MISMATCH",
                account = %account.name,
                region,
                "Global PlayerLogin returned a different player than the identity file pins; account disabled"
            );
            return Err(AppError::AccountUnavailable);
        }
        let auth = global.player(&account.name, &game_session);
        tracing::info!(
            account = %account.name,
            region,
            new_player = game_session.is_new_user,
            "Global PlayerLogin succeeded"
        );
        global.state().logged_in(game_session);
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
    let usable = |value: &str| value.len() <= MAX_HEADER_VALUE && sendable(value);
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
