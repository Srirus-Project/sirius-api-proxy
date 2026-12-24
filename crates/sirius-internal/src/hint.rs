//! The announcement of a Master publication.
use serde::{Deserialize, Serialize};
use sirius_core::scope::Scope;

/// A wakeup hint only; the configured owner manifest remains authoritative.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateHint {
    pub scope: Scope,
    pub content_sha256: String,
}
