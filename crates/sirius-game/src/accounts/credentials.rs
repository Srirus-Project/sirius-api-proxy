//! Where the game credential of an account comes from. The configuration allows one kind of account
//! per region, and this is the only place that tells them apart: everybody else asks the account.
use super::{health::Verdict, AccountConfig, PoolPolicy};
use crate::{
    login::{GlobalAccount, LoginStatus},
    rpc::{header_value, UNDER_MAINTENANCE},
    settings::GameSettings,
};
use serde::Deserialize;
use sirius_core::{error::AppError, files::read_private_file, rpc::version_signal, secret::secret};
use sirius_global_sdk::SdkSessions;
use std::time::Instant;

/// The player that an authenticated call names. Built per call; never stored or logged.
pub(crate) struct Auth {
    /// Configured account name (not a secret): the source of path-health attribution.
    pub account: String,
    pub player_id: String,
    pub credential: String,
    /// Global only: the SDK uid sent as `x-player-bid`.
    pub bid: Option<String>,
}
pub(super) enum Credentials {
    /// JP: the same credential for every call.
    Static(StaticCredentials),
    /// HK, EN and KR: an SDK identity that has to log in.
    Global(Box<GlobalAccount>),
}
/// Also the format of a `credentials_file`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StaticCredentials {
    player_id: String,
    credential: String,
}
/// An account that cannot be used next to the others, or not at all.
pub(super) fn unusable() -> AppError {
    AppError::Config("invalid or duplicate account identity")
}
impl StaticCredentials {
    fn load(config: &AccountConfig) -> Result<Self, AppError> {
        let loaded = if let Some(path) = &config.credentials_file {
            let bytes = read_private_file(
                path,
                16384,
                "account credentials file unavailable",
                "invalid account credentials file",
                "account credentials file must be private to its owner",
            )?;
            serde_json::from_slice::<Self>(&bytes)
                .map_err(|_| AppError::Config("invalid account credentials file"))?
        } else {
            let named = |variable: &Option<String>| {
                let variable = variable.as_deref().ok_or(AppError::AccountUnavailable)?;
                Ok::<_, AppError>(secret(variable)?)
            };
            Self {
                player_id: named(&config.player_id_env)?,
                credential: named(&config.credential_env)?,
            }
        };
        if !header_value(&loaded.player_id) || !header_value(&loaded.credential) {
            return Err(unusable());
        }
        Ok(loaded)
    }
    fn judge(error: Option<&AppError>, code: Option<&str>) -> Verdict {
        // Maintenance and stale version headers say nothing about this account, whatever
        // the gRPC status (also covers gRPC 14 + maintenance).
        if code == Some(UNDER_MAINTENANCE) || version_signal(code) {
            return Verdict::Neutral;
        }
        match error {
            None => Verdict::Healthy,
            Some(AppError::Grpc(7 | 16)) => Verdict::CredentialRefused,
            Some(error) => Verdict::of(error),
        }
    }
}
impl Credentials {
    /// Reads the file or the variables that `config` names. A Global identity shares its SDK
    /// session through `sessions`.
    pub(super) fn load(
        config: &AccountConfig,
        settings: &GameSettings,
        sessions: &SdkSessions,
    ) -> Result<Self, AppError> {
        let Some(path) = &config.global_identity_file else {
            return StaticCredentials::load(config).map(Self::Static);
        };
        let login = settings.required_login()?.clone();
        let account = GlobalAccount::load(path, settings.region, login, sessions)?;
        Ok(Self::Global(Box::new(account)))
    }
    /// Two accounts of a region must not have the same: aliases would log each other out
    /// (`CONCURRENT_DEVICE`) and acquire independent locks.
    pub(super) fn identity(&self) -> &str {
        match self {
            Self::Static(c) => &c.player_id,
            Self::Global(g) => g.uid(),
        }
    }
    /// The player of the account, unless it has to log in first.
    pub(super) fn auth(&self, account: &str) -> Option<Auth> {
        match self {
            Self::Static(c) => Some(Auth {
                account: account.to_owned(),
                player_id: c.player_id.clone(),
                credential: c.credential.clone(),
                bid: None,
            }),
            Self::Global(g) => g.auth(account),
        }
    }
    /// See [`super::Account::cache_scope`].
    pub(super) fn cache_scope(&self, account: &str) -> Result<Vec<u8>, AppError> {
        match self {
            // Unchanged JP scope, so existing JP cache keys stay valid.
            Self::Static(c) => serde_json::to_vec(&(&c.player_id, &c.credential)),
            Self::Global(g) => serde_json::to_vec(&("global", account, g.uid())),
        }
        .map_err(|_| AppError::Protocol)
    }
    /// What the outcome of a call says about the account. A Global account may lose its game
    /// session over it.
    pub(super) fn judge(
        &self,
        error: Option<&AppError>,
        code: Option<&str>,
        policy: &PoolPolicy,
    ) -> Verdict {
        match self {
            Self::Static(_) => StaticCredentials::judge(error, code),
            Self::Global(g) => g.judge(error, code, policy),
        }
    }
    /// None when the account never logs in.
    pub(super) fn login_status(&self, now: Instant) -> Option<LoginStatus> {
        match self {
            Self::Static(_) => None,
            Self::Global(g) => Some(g.status(now)),
        }
    }
    /// See [`super::Pool::inherit`]. A static credential has nothing to pass on.
    pub(super) fn inherit(&self, previous: &Self, disabled: bool) {
        if let (Self::Global(new), Self::Global(old)) = (self, previous) {
            new.inherit(old, disabled);
        }
    }
    pub(super) fn global(&self) -> Option<&GlobalAccount> {
        match self {
            Self::Static(_) => None,
            Self::Global(g) => Some(g),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_core::rpc::{CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH};
    use AppError::{Grpc, Maintenance, NotFound, Protocol, Timeout, Transport};

    #[test]
    fn a_failure_of_a_static_account_is_judged_by_its_status_unless_it_is_about_something_else() {
        let by_status = [
            (None, Verdict::Healthy),
            (Some(Grpc(7)), Verdict::CredentialRefused),
            (Some(Grpc(16)), Verdict::CredentialRefused),
            (Some(Timeout), Verdict::PathFault),
            (Some(Transport), Verdict::PathFault),
            (Some(Protocol), Verdict::PathFault),
            (Some(Grpc(14)), Verdict::PathFault),
            (Some(Grpc(8)), Verdict::Transient),
            (Some(Grpc(13)), Verdict::Transient),
            (Some(Grpc(5)), Verdict::Neutral),
            (Some(Maintenance(14)), Verdict::Neutral),
            (Some(NotFound), Verdict::Neutral),
        ];
        for (error, verdict) in by_status {
            // The signals of Global accounts mean nothing here.
            for code in [None, Some("TOKEN_EXPIRED"), Some("BAN_ACCOUNT")] {
                let judged = StaticCredentials::judge(error.as_ref(), code);
                assert_eq!(judged, verdict, "{error:?} {code:?}");
            }
            for code in [
                UNDER_MAINTENANCE,
                MASTER_VERSION_MISMATCH,
                CLIENT_UPDATE_REQUIRED,
            ] {
                let judged = StaticCredentials::judge(error.as_ref(), Some(code));
                assert_eq!(judged, Verdict::Neutral, "{error:?} {code}");
            }
        }
    }
}
