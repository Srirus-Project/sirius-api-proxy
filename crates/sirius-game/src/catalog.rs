//! The catalog of the game's resources: which release a client gets, where the files of a Global
//! release are, and the hash that identifies one.
use semver::Version;
use serde::Deserialize;
use sirius_core::{error::AppError, region::Platform};
use sirius_net::download::{DownloadError, Network};
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Release {
    version: String,
    #[serde(rename = "iOS")]
    ios: Option<String>,
    #[serde(rename = "Android")]
    android: Option<String>,
    #[serde(rename = "minClientVersion")]
    minimum: Option<String>,
}
/// Global client layout: (`catalog_{version}.bin`, its `.hash`, bundle directory) under
/// `{root}/asset/{platform}`.
pub(crate) fn global_catalog_urls(
    root: &str,
    platform: &str,
    version: &str,
) -> (String, String, String) {
    let base = format!("{root}/asset/{platform}");
    (
        format!("{base}/catalog_{version}.bin"),
        format!("{base}/catalog_{version}.hash"),
        base,
    )
}
/// Maximum accepted `.hash` body; the client's catalog hash is 32 hex digits.
const MAX_CATALOG_HASH: u64 = 256;
/// Parses a catalog `.hash` body the way the client does (trimmed) and requires 32 hex digits.
pub(crate) fn catalog_hash(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    (text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| text.to_ascii_lowercase())
}
/// One bounded `.hash` GET per attempt: no redirects (client policy), exact 200, at most
/// [`MAX_CATALOG_HASH`] bytes. Errors never carry the URL, credential or response body.
pub async fn fetch_catalog_hash(
    http: &reqwest::Client,
    network: &Network,
    url: &str,
    basic: Option<(&str, &str)>,
) -> Result<String, AppError> {
    // update_timeout_seconds bounds every attempt and retry delay together, as in Master
    // updates; request_timeout_ms still bounds each single request.
    let attempts = async {
        let body = network.download(http, url, basic, MAX_CATALOG_HASH).await;
        let status = match &body {
            Err(DownloadError::Http(code)) => Some(*code),
            _ => None,
        };
        let hash = body.ok().and_then(|bytes| catalog_hash(&bytes));
        hash.ok_or_else(|| {
            tracing::warn!(
                error_code = "catalog_hash_unavailable",
                status,
                "Global catalog hash request failed; resource snapshot stays unavailable"
            );
            AppError::SnapshotUnavailable
        })
    };
    match tokio::time::timeout(
        std::time::Duration::from_secs(network.update_timeout_seconds),
        attempts,
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!(
                error_code = "catalog_hash_deadline",
                "Global catalog hash request exceeded update_timeout_seconds; resource snapshot stays unavailable"
            );
            Err(AppError::SnapshotUnavailable)
        }
    }
}
pub(crate) fn select_platform(
    raw: &str,
    client: &str,
    platform: Platform,
) -> Result<(String, String), AppError> {
    let v: serde_json::Value = serde_json::from_str(raw).map_err(|_| AppError::Protocol)?;
    let client = Version::parse(client).map_err(|_| AppError::Protocol)?;
    let chosen = if let Some(live) = v.get("live") {
        let releases: Vec<Release> =
            serde_json::from_value(live.clone()).map_err(|_| AppError::Protocol)?;
        let mut candidates = BTreeMap::new();
        for r in releases {
            let min = Version::parse(r.minimum.as_deref().ok_or(AppError::Protocol)?)
                .map_err(|_| AppError::Protocol)?;
            if candidates.insert(min, r).is_some() {
                return Err(AppError::Protocol);
            }
        }
        candidates
            .into_iter()
            .rfind(|(min, _)| min <= &client)
            .map(|(_, r)| r)
            .ok_or(AppError::SnapshotUnavailable)?
    } else {
        serde_json::from_value::<Release>(v).map_err(|_| AppError::Protocol)?
    };
    let hash = match platform {
        Platform::Ios => chosen.ios,
        Platform::Android => chosen.android,
    }
    .ok_or(AppError::SnapshotUnavailable)?;
    for part in [&chosen.version, &hash] {
        if part.is_empty()
            || part.len() > 256
            || matches!(part.as_str(), "." | "..")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        {
            return Err(AppError::Protocol);
        }
    }
    Ok((chosen.version, hash))
}
/// A Global resource version usable as a CDN path component; `unknown` means "not reported".
pub(crate) fn resource_version_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !matches!(value, "." | ".." | "unknown")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
