//! What the asset updater reads about the resources of one region.
use chrono::{DateTime, Utc};
use serde::Serialize;
use sirius_core::region::Region;

/// Resource snapshot served at `/internal/v1/resources/snapshot`.
///
/// JP snapshots keep schema 2 exactly (no layout fields), so existing consumers are unaffected.
/// Global (HK/EN/KR) snapshots use schema 3 and state the CDN layout explicitly: consumers must
/// recompute `catalog_url`/`bundle_base_url` from the layout and reject any difference.
#[derive(Clone, Debug, Serialize)]
pub struct ResourceSnapshot {
    pub schema_version: u8,
    pub region: Region,
    pub environment: String,
    pub platform: &'static str,
    pub client_version: String,
    pub protocol_version: String,
    pub master_version: Option<String>,
    pub resource_version: String,
    pub platform_hash: String,
    pub effective_cdn_root: String,
    pub credential_ref: String,
    pub observed_at: DateTime<Utc>,
    pub source: &'static str,
    /// Schema 3: `jp` (`/asset/{version}/{platform}/{hash}/catalog_main.bin`) or `global`
    /// (`/asset/{platform}/catalog_{version}.bin`, bundles in `/asset/{platform}`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_layout: Option<&'static str>,
    /// Schema 3: base (Japanese, no locale suffix) catalog URL under `effective_cdn_root`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_url: Option<String>,
    /// Schema 3: directory that remote bundle paths are resolved against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_base_url: Option<String>,
    /// Schema 3: `basic` (then `credential_ref` names the credential) or `none` (empty ref).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cdn_authorization: Option<&'static str>,
}
