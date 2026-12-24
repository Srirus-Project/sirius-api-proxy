//! What the answers of the game have said so far. One lock guards all of it, so that the versions,
//! the CDN and the snapshot that a reader sees belong together.
use chrono::{DateTime, Utc};
use sirius_internal::{observation::Observation, snapshot::ResourceSnapshot};
use tokio::time::Instant;

pub(crate) struct State {
    pub(crate) observation: Observation,
    pub(crate) snapshot: Option<ResourceSnapshot>,
    pub(crate) snapshot_stale: bool,
    pub(crate) cdn_root: String,
    pub(crate) credential_valid: bool,
    /// Global only: body `resourceVersion` of the last successful VERSION response and when it
    /// was observed. `unknown` or unsafe values are never recorded.
    pub(crate) global_version: Option<(String, DateTime<Utc>)>,
    /// Global only: last catalog `.hash` attempt as (root, resource version, hash or failure,
    /// attempted at). Failures are remembered too, so polling cannot multiply CDN requests.
    pub(crate) catalog_hash: Option<(String, String, Option<String>, Instant)>,
    /// When the version headers from the last successful VERSION are due for a refresh.
    pub(crate) version_fresh_until: Option<Instant>,
    /// The game answered `MASTER_VERSION_MISMATCH` to the current `x-master-version`.
    pub(crate) version_suspect: bool,
    /// No refresh before this instant (after a failed refresh, or one that did not change the
    /// version the game called stale).
    pub(crate) version_retry_at: Option<Instant>,
    /// `CLIENT_UPDATE_REQUIRED` was logged and no gRPC success has been seen since.
    pub(crate) client_update_required: bool,
}
impl State {
    /// Before the first answer. `credential_valid` says whether `cdn_root` has a credential.
    pub(crate) fn new(cdn_root: String, credential_valid: bool) -> Self {
        Self {
            observation: Observation::default(),
            snapshot: None,
            snapshot_stale: true,
            cdn_root,
            credential_valid,
            global_version: None,
            catalog_hash: None,
            version_fresh_until: None,
            version_suspect: false,
            version_retry_at: None,
            client_update_required: false,
        }
    }
}
