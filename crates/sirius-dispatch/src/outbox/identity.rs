//! What one delivery is about.
use super::Error;
use crate::{jobs::Request, names::component};
use serde::{Deserialize, Serialize};
use sirius_core::digest::{digest, hash_valid};

/// The order of the fields is part of the key.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    /// SHA-256 of the normalized configured destination; no credentials.
    pub destination_sha256: String,
    pub request: Request,
    pub profile_revision: String,
    pub environment: String,
    pub platform: String,
    pub resource_version: String,
    pub platform_hash: String,
    pub require_full_catalog: bool,
    pub require_full_export: bool,
    pub require_publication: bool,
}
impl Identity {
    /// The index of the ledger and the `Idempotency-Key` that the updater remembers.
    pub fn key(&self) -> Result<String, Error> {
        if !hash_valid(&self.destination_sha256)
            || !self.request.valid()
            || [
                &self.profile_revision,
                &self.environment,
                &self.resource_version,
                &self.platform_hash,
            ]
            .iter()
            .any(|v| !component(v))
            || !matches!(self.platform.as_str(), "iOS" | "Android")
        {
            return Err(Error::Invalid);
        }
        let bytes = serde_json::to_vec(&(1u8, self)).map_err(|_| Error::Invalid)?;
        Ok(format!("sirius-{}", digest(&bytes)))
    }
    /// Whether both are for the same target and job, whatever they deliver and on which terms. Only
    /// the later one of the two is worth a job.
    pub(crate) fn same_delivery(&self, other: &Self) -> bool {
        self.destination_sha256 == other.destination_sha256
            && self.request == other.request
            && self.environment == other.environment
            && self.platform == other.platform
    }
}
/// Whether [`Identity::key`] could have answered this text, which also makes it safe in a path.
pub(crate) fn valid_key(key: &str) -> bool {
    key.strip_prefix("sirius-").is_some_and(hash_valid)
}
