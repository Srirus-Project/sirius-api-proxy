//! Parameters, signature and form encoding of the SDK requests, like the Global Android SDK
//! (Google channel; checked against 1.0.1 and 1.0.3).
use crate::{device::Device, identity::SdkAccount};
use md5::{Digest, Md5};

/// Fixed parameters of the Global Google-channel APK (resources and SDK constants, unchanged
/// from 1.0.1 to 1.0.3). `app_ver`, the APK version name, follows the configured client version.
/// The HTTP `channel_id` is always 100; it is not the OneSDK global channel 2001.
const LEADING_PARAMETERS: [(&str, &str); 3] = [
    ("game_id", "17703"),
    ("server_id", "16841"),
    ("merchant_id", "1045"),
];
const FIXED_PARAMETERS: [(&str, &str); 7] = [
    ("sdk_ver", "4.2.12"),
    ("channel_id", "100"),
    ("platform", "google"),
    ("platform_type", "3"),
    ("sdk_log_type", "1"),
    ("ad_ext", ""),
    ("web_code", "6"),
];

/// OneSDK signature: parameter names in Java `String` order (UTF-16 code units), their decoded
/// values concatenated (excluding `item_name`/`item_desc`, case-insensitively), the app key
/// appended, then lower-case hex MD5 of the UTF-8 bytes. `sign` itself is never included.
pub fn sign(parameters: &[(String, String)], app_key: &str) -> String {
    let mut names = parameters.iter().collect::<Vec<_>>();
    names.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut joined = String::new();
    for (name, value) in names {
        if !matches!(name.to_lowercase().as_str(), "item_name" | "item_desc") {
            joined.push_str(value);
        }
    }
    joined.push_str(app_key);
    Md5::digest(joined.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `application/x-www-form-urlencoded` exactly like Python `urlencode` (`quote_plus`): space is
/// `+`, `A-Za-z0-9_.-~` are literal, every other UTF-8 byte is `%XX` upper-case.
pub(crate) fn form_encode(parameters: &[(String, String)]) -> String {
    fn push(out: &mut String, value: &str) {
        for byte in value.bytes() {
            match byte {
                b' ' => out.push('+'),
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                    out.push(byte as char)
                }
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    let mut out = String::new();
    for (i, (name, value)) in parameters.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        push(&mut out, name);
        out.push('=');
        push(&mut out, value);
    }
    out
}

/// Signed parameters for `tourist.login` (`cached` = None) or `cache.login`. `app_ver` is the
/// client version the request presents (the APK version name).
pub(crate) fn prepare(
    device: &Device,
    app_ver: &str,
    app_key: &str,
    timestamp_ms: u128,
    cached: Option<&SdkAccount>,
) -> Vec<(String, String)> {
    let mut parameters = LEADING_PARAMETERS
        .iter()
        .chain(&[("app_ver", app_ver)])
        .chain(FIXED_PARAMETERS.iter())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .chain(
            device
                .parameters()
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string())),
        )
        .collect::<Vec<_>>();
    parameters.push(("timestamp".into(), timestamp_ms.to_string()));
    if let Some(account) = cached {
        parameters.push(("access_key".into(), account.access_key.clone()));
        // NetworkUtil adds uid and mid when the SDK User is loaded.
        parameters.push(("uid".into(), account.uid.clone()));
        if let Some(mid) = &account.mid {
            parameters.push(("mid".into(), mid.clone()));
        }
    }
    let signature = sign(&parameters, app_key);
    parameters.push(("sign".into(), signature));
    parameters
}
