//! What a client tells about itself: its protocol bundle, its last observation and its accounts.
use crate::{
    accounts::AccountState, client::GameClient, metrics, path::Upstream, path_health::Phase,
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sirius_core::error::AppError;
use sirius_internal::observation::Observation;
use sirius_protocol::ProtocolStatus;

/// Whether the game can be used, and what is in the way. Unlike the documents below it names nobody.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// Whether the game has been called since the start.
    pub called: bool,
    /// When a call last got an answer that can be used, outside of maintenance.
    pub last_success_at: Option<DateTime<Utc>>,
    pub maintenance: bool,
    /// The game refuses the client version, and has answered nothing without an error since.
    pub client_outdated: bool,
    /// There are accounts, and each of them is suspended.
    pub no_account: bool,
    pub game_path_open: bool,
    pub sdk_path_open: bool,
    /// The region has a credential for a CDN, and the game uses another one or another CDN.
    pub cdn_credential_unapproved: bool,
}

impl GameClient {
    pub fn protocol_status(&self) -> Result<ProtocolStatus, AppError> {
        Ok(self
            .protocol
            .read()
            .map_err(|_| AppError::ProtocolDefinition)?
            .status
            .clone())
    }
    pub async fn observation(&self) -> Observation {
        self.state.lock().await.observation()
    }
    pub async fn health(&self) -> Health {
        let suspended = |account: &AccountState| matches!(account, AccountState::Suspended(_));
        let accounts = self.accounts.lock().map(|pool| pool.states()).ok();
        // Nobody can use the accounts when their lock is broken.
        let no_account = accounts.is_none_or(|all| !all.is_empty() && all.iter().all(suspended));
        let open = |phase| phase != Phase::Closed;
        let state = self.state.lock().await;
        let last_success_at = state.succeeded_at();
        Health {
            called: last_success_at.is_some() || state.observation().observed_at.is_some(),
            last_success_at,
            maintenance: state.maintenance(),
            client_outdated: state.version().client_outdated(),
            no_account,
            game_path_open: open(self.path.phase()),
            sdk_path_open: self.sdk_path.as_ref().is_some_and(|sdk| open(sdk.phase())),
            cdn_credential_unapproved: !self.cdn_secrets.is_empty()
                && !state.cdn().credential_valid,
        }
    }
    pub fn account_status(&self) -> Result<Value, AppError> {
        let mut status = {
            let pool = self
                .accounts
                .lock()
                .map_err(|_| AppError::AccountUnavailable)?;
            json!({"generation": pool.generation, "accounts": pool.status()})
        };
        status["path"] = self.path.status();
        if let Some(sdk) = &self.sdk_path {
            status["sdk_path"] = sdk.status();
        }
        Ok(status)
    }
    /// Writes the metrics that change without an event, such as the end of a cooldown. To be called
    /// before each scrape.
    pub fn record_metrics(&self) {
        let region = self.settings.region;
        let accounts = self.accounts.lock().map(|pool| pool.states());
        // A region without accounts has no state of them to show.
        if let Some(accounts) = accounts.ok().filter(|accounts| !accounts.is_empty()) {
            metrics::accounts(region, &accounts);
        }
        metrics::path(region, Upstream::Game, self.path.phase());
        if let Some(sdk) = &self.sdk_path {
            metrics::path(region, Upstream::Sdk, sdk.phase());
        }
    }
}
