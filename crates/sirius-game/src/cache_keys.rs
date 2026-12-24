//! What makes two calls the same: for one shared execution, and for a stored response. Credentials
//! never enter a key as they are.
use crate::{accounts::Account, client::GameClient};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sirius_core::{digest::digest, error::AppError};
use sirius_protocol::ProtocolBundle;

impl GameClient {
    /// Identity of a shared execution: everything that selects the upstream call and its schema,
    /// including the protocol a peer caller asserted.
    pub(crate) fn flight_key(
        &self,
        route: &str,
        input: &Value,
        expected_protocol: Option<&str>,
    ) -> Result<[u8; 32], AppError> {
        let (sha256, generation) = {
            let protocol = self
                .protocol
                .read()
                .map_err(|_| AppError::ProtocolDefinition)?;
            (protocol.status.sha256.clone(), protocol.status.generation)
        };
        let scope = json!({"schema":1,"region":self.settings.region,"environment":self.settings.environment,
            "endpoint":self.settings.endpoint,"platform":self.settings.platform,"client":self.settings.client_version,
            "protocol":sha256,"protocol_generation":generation,"expected_protocol":expected_protocol,
            "route":route,"input":input});
        let bytes = serde_json::to_vec(&scope).map_err(|_| AppError::Protocol)?;
        Ok(Sha256::digest(bytes).into())
    }
    pub(crate) async fn response_cache_key(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: &Value,
        account: Option<&Account>,
    ) -> Result<Option<String>, AppError> {
        let Some(ttl) = self.response_cache.ttl(route) else {
            return Ok(None);
        };
        let state = self.state.lock().await;
        if state.maintenance() {
            return Ok(None);
        }
        let master = state.version().master().map(str::to_owned);
        drop(state);
        let generation = self
            .accounts
            .lock()
            .map_err(|_| AppError::AccountUnavailable)?
            .generation;
        // Global scopes never include the rotating game credential (see Account::cache_scope).
        let account_scope = account.map(Account::cache_scope).transpose()?;
        let account_scope = account_scope.map(|scope| digest(&scope));
        let scope = json!({"schema":2,"stale_ms":self.response_cache.stale_window(),"region":self.settings.region,"environment":self.settings.environment,
            "endpoint":self.settings.endpoint,"platform":self.settings.platform,"client":self.settings.client_version,
            "protocol":protocol.status.sha256,"protocol_generation":protocol.status.generation,
            "account":account_scope,"account_generation":generation,"master":master,"route":route,"input":input,"ttl_ms":ttl});
        let bytes = serde_json::to_vec(&scope).map_err(|_| AppError::Protocol)?;
        Ok(Some(digest(&bytes)))
    }
}
