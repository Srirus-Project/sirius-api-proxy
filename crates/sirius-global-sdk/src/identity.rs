//! The SDK identity of an account.
use http::HeaderValue;
use serde_json::Value;

/// An SDK identity: `uid` (sent as `x-player-bid` and PlayerLogin `sdkUid`), `access_key`
/// (PlayerLogin `sdkAccessToken`) and the optional OpenID `id_token`.
#[derive(Clone)]
pub struct SdkAccount {
    pub uid: String,
    pub access_key: String,
    pub id_token: String,
    pub mid: Option<String>,
}

/// An SDK id or token as text: the SDK writes some of them as numbers.
pub(crate) fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) if n.is_u64() || n.is_i64() => Some(n.to_string()),
        _ => None,
    }
}
/// Whether the game can be sent `value` as a header.
pub(crate) fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4096 && value.parse::<HeaderValue>().is_ok()
}
