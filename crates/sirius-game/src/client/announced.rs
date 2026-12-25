//! What the updater of the Master data asks the game for.
use super::{calls::Call, GameClient};
use serde_json::json;
use sirius_core::{error::AppError, names::safe_version, rpc::VERSION};
use std::sync::Arc;

/// The Master data that the game announced in one VERSION answer. What other calls observe after
/// that answer does not get into it, so calls that fail at the same time do not matter.
///
/// Deliberately not Debug or Serialize: this holds a CDN password.
pub struct AnnouncedMaster {
    /// Safe as a path component.
    pub version: String,
    /// Asset version of the same answer, when the game reported one.
    pub resource_version: Option<String>,
    pub cdn_root: String,
    /// The configured password of that root, unless the game announced another one.
    pub cdn_password: Option<String>,
}
impl GameClient {
    /// Asks the game for its Master data. The answer may be shared with identical calls, but what
    /// other calls observe in the meantime is left out.
    pub async fn announced_master(self: &Arc<Self>) -> Result<AnnouncedMaster, AppError> {
        let answer = self.run_call(Call::of(VERSION, json!({}))).await?;
        let announced = answer.announcement.ok_or(AppError::MasterUnavailable)?;
        // The game can say so in a successful answer, too.
        if announced.observed.maintenance {
            return Err(AppError::Maintenance(0));
        }
        if !safe_version(&announced.version) {
            return Err(AppError::MasterUnavailable);
        }
        let cdn = announced.observed.cdn;
        Ok(AnnouncedMaster {
            version: announced.version,
            resource_version: announced.resource_version,
            cdn_password: self.cdn_credentials.password(&cdn).map(str::to_owned),
            cdn_root: cdn.root,
        })
    }
}
