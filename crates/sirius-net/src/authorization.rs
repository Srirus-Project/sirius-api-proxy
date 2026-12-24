//! Authorization towards a CDN.
use serde::Deserialize;

/// How requests to the CDN of a region are authorized.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CdnAuthorization {
    /// HTTP Basic with a configured credential reference (required for JP).
    #[default]
    Basic,
    /// No Authorization header. Global Master CDNs were verified not to require one.
    None,
}
