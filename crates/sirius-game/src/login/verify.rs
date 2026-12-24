//! The login check of the command line.
use crate::client::GameClient;
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc::WHOAMI};
use std::sync::Arc;

impl GameClient {
    /// One-shot login check for `global-account verify`: SDK `cache.login` (or the persisted
    /// SDK session while it is valid: `sdk_cache_login` is then `reused`) and PlayerLogin once
    /// (the process has no session yet), without Whoami or any other RPC. The summary carries
    /// no token; the player ID only when `show_player_id` is set.
    pub async fn verify_global_account(
        self: &Arc<Self>,
        name: &str,
        show_player_id: bool,
    ) -> Result<Value, AppError> {
        if !self.settings.region.family().logs_in_through_sdk() {
            return Err(AppError::UnsupportedRegionOperation);
        }
        let revalidations = self
            .accounts
            .lock()
            .map_err(|_| AppError::AccountUnavailable)?
            .find(name)
            .and_then(|a| a.global().map(|g| g.sdk.revalidations()));
        let identity = self
            .call_selected(WHOAMI, json!({}), Some(name), None, None)
            .await?;
        let account = self
            .accounts
            .lock()
            .map_err(|_| AppError::AccountUnavailable)?
            .find(name)
            .ok_or(AppError::NotFound)?;
        let g = account.global().ok_or(AppError::AccountUnavailable)?;
        let state = g.state();
        let session = state.session.as_ref().ok_or(AppError::AccountUnavailable)?;
        let mut summary = json!({
            "region": self.settings.region,
            "account": name,
            "sdk_cache_login": if Some(g.sdk.revalidations()) == revalidations { "reused" } else { "ok" },
            "player_login": "ok",
            "credential_received": true,
            "new_player": session.is_new_user,
            "cp_server_name": session.cp_server_name,
            "player_pin": match &g.expected_player_id {
                None => "unset",
                Some(expected) if expected == &session.player_id => "match",
                Some(_) => "mismatch",
            },
        });
        if show_player_id {
            summary["player_id"] = identity.value["playerId"].clone();
        }
        Ok(summary)
    }
}
