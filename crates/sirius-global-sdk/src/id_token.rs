//! How long an `id_token` may be sent.
use base64::Engine;
use chrono::{DateTime, Utc};

/// An `id_token` this close to its `exp` is revalidated instead of being sent.
const EXPIRY_MARGIN_SECONDS: i64 = 300;

/// `exp` of a JWT `id_token`, if it is one.
pub(crate) fn expiry(id_token: &str) -> Option<i64> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()?
        .get("exp")?
        .as_i64()
}
/// A JWT `id_token` that has expired or is about to. A token without `exp` does not expire
/// here: the game rejects it with `TOKEN_*`, which marks the session stale.
pub(crate) fn expiring(id_token: &str, now: DateTime<Utc>) -> bool {
    expiry(id_token).is_some_and(|exp| exp - EXPIRY_MARGIN_SECONDS <= now.timestamp())
}
