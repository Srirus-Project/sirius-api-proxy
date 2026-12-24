//! Replacing the protocol bundle or the accounts under a running client. The new part is loaded and
//! checked first, and the calls that began with the old one finish with it.
use crate::{accounts::Pool, client::GameClient};
use chrono::Utc;
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_internal::observation::Observation;
use sirius_protocol::{compatible, ProtocolBundle, ProtocolStatus};
use std::sync::Arc;

impl GameClient {
    pub async fn reload_protocol(&self) -> Result<ProtocolStatus, AppError> {
        let _reload = self.reload_lock.lock().await;
        let directory = self.settings.protocol_directory.clone();
        let mut candidate = tokio::task::spawn_blocking(move || ProtocolBundle::load(&directory))
            .await
            .map_err(|_| AppError::ProtocolDefinition)??;
        // Compiling does not pause RPCs. Activation waits for the current logical
        // calls (including Version/Whoami bootstrap) to finish using their old bundle.
        let _calls = self.protocol_calls.write().await;
        let current = self
            .protocol
            .read()
            .map_err(|_| AppError::ProtocolDefinition)?
            .clone();
        candidate.expect_family(self.settings.region.family())?;
        if current.status.sha256 == candidate.status.sha256 {
            return Ok(current.status.clone());
        }
        compatible(&current.pool, &candidate.pool)?;
        candidate.status.generation = current
            .status
            .generation
            .checked_add(1)
            .ok_or(AppError::ProtocolDefinition)?;
        candidate.status.loaded_at = Utc::now();
        let status = candidate.status.clone();
        let mut state = self.state.lock().await;
        *self
            .protocol
            .write()
            .map_err(|_| AppError::ProtocolDefinition)? = Arc::new(candidate);
        state.observation = Observation::default();
        state.global_version = None;
        state.version_fresh_until = None;
        state.version_suspect = false;
        state.version_retry_at = None;
        state.snapshot_stale = true;
        Ok(status)
    }
    pub async fn reload_accounts(&self) -> Result<Value, AppError> {
        let _reload = self.reload_lock.lock().await;
        let generation = self
            .accounts
            .lock()
            .map_err(|_| AppError::AccountUnavailable)?
            .generation
            .checked_add(1)
            .ok_or(AppError::AccountUnavailable)?;
        let settings = self.settings.clone();
        let sessions = self.sdk_sessions.clone();
        let origins = self.origins;
        let candidate = tokio::task::spawn_blocking(move || {
            Pool::load_with(&settings, generation, &sessions, origins)
        })
        .await
        .map_err(|_| AppError::AccountUnavailable)??;
        // Activation drains logical calls before replacing locks and credentials.
        let _calls = self.protocol_calls.write().await;
        {
            let mut pool = self
                .accounts
                .lock()
                .map_err(|_| AppError::AccountUnavailable)?;
            candidate.inherit_login_history(&pool);
            *pool = candidate;
        }
        self.account_status()
    }
}
