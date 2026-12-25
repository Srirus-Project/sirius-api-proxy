//! What a client tells about itself: its protocol bundle, its last observation and its accounts.
use super::GameClient;
use crate::{metrics, upstream::Upstream, verdict::AccountState};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_internal::observation::Observation;
use sirius_protocol::{ProtocolStatus, Unknowns};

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
        self.protocol.status()
    }
    pub async fn observation(&self) -> Observation {
        self.state.lock().await.observation()
    }
    pub async fn health(&self) -> Health {
        let suspended = |account: &AccountState| matches!(account, AccountState::Suspended(_));
        let accounts = self.accounts.states().ok();
        // Nobody can use the accounts when their lock is broken.
        let no_account = accounts.is_none_or(|all| !all.is_empty() && all.iter().all(suspended));
        let state = self.state.lock().await;
        let last_success_at = state.succeeded_at();
        Health {
            called: last_success_at.is_some() || state.observation().observed_at.is_some(),
            last_success_at,
            maintenance: state.maintenance(),
            client_outdated: state.version().client_outdated(),
            no_account,
            game_path_open: self.paths.is_open(Upstream::Game),
            sdk_path_open: self.paths.is_open(Upstream::Sdk),
            cdn_credential_unapproved: state.cdn_unapproved(),
        }
    }
    pub fn account_status(&self) -> Result<Value, AppError> {
        self.paths.status()
    }
    /// What the answers have contained since the active bundle was loaded and it does not define.
    /// Nothing means that nothing was seen, not that the bundle is as new as the game.
    pub async fn unknown_definitions(&self) -> Unknowns {
        self.state.lock().await.findings().unknown().clone()
    }
    /// Writes the metrics that change without an event, such as the end of a cooldown. To be called
    /// before each scrape.
    pub fn record_metrics(&self) {
        let accounts = self.accounts.states();
        // A region without accounts has no state of them to show.
        if let Some(accounts) = accounts.ok().filter(|accounts| !accounts.is_empty()) {
            metrics::accounts(self.settings.region, &accounts);
        }
        self.paths.record_metrics();
    }
}
