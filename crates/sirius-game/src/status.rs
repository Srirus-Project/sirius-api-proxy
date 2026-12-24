//! What a client tells about itself: its protocol bundle, its last observation and its accounts.
use crate::client::GameClient;
use serde_json::{json, Value};
use sirius_core::error::AppError;
use sirius_internal::observation::Observation;
use sirius_protocol::ProtocolStatus;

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
        self.state.lock().await.observation.clone()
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
}
