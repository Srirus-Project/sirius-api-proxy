//! The SDK identity of an account and the private file that holds it.
use crate::device::Device;
use http::HeaderValue;
use serde::Deserialize;
use serde_json::Value;
use sirius_core::{error::AppError, files::read_private_file, region::Region};
use std::{collections::BTreeMap, path::Path};

pub(crate) const IDENTITY_SCHEMA: u32 = 1;
pub(crate) const MAX_IDENTITY_BYTES: u64 = 16 * 1024;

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
/// Like [`header_safe`]. A blank value in an identity file is a mistake too.
fn header_value(value: &str) -> bool {
    !value.trim().is_empty() && header_safe(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityFile {
    schema: u32,
    sdk: SdkSection,
    device: Device,
    #[serde(default)]
    players: BTreeMap<String, PlayerPin>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SdkSection {
    uid: Value,
    access_key: String,
    #[serde(default)]
    id_token: String,
    #[serde(default)]
    mid: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerPin {
    expected_player_id: String,
}

/// A validated identity file.
pub struct Identity {
    pub sdk: SdkAccount,
    pub device: Device,
    /// Optional per-region pins: a PlayerLogin answering another player disables the account.
    pub players: BTreeMap<&'static str, String>,
}
impl Identity {
    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let invalid = || AppError::Config("invalid Global identity file");
        let file: IdentityFile = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if file.schema != IDENTITY_SCHEMA {
            return Err(invalid());
        }
        file.device.validate().map_err(|_| invalid())?;
        let sdk = SdkAccount {
            uid: text(&file.sdk.uid).ok_or_else(invalid)?,
            access_key: file.sdk.access_key,
            id_token: file.sdk.id_token,
            mid: file.sdk.mid.as_ref().and_then(text),
        };
        if !header_value(&sdk.uid)
            || !header_value(&sdk.access_key)
            || !(sdk.id_token.is_empty() || header_value(&sdk.id_token))
        {
            return Err(invalid());
        }
        let mut players = BTreeMap::new();
        for (name, pin) in file.players {
            let region = Region::from_config_name(&name)
                .filter(|r| r.family().logs_in_through_sdk())
                .ok_or_else(invalid)?;
            if !header_value(&pin.expected_player_id) {
                return Err(invalid());
            }
            players.insert(region.name(), pin.expected_player_id);
        }
        Ok(Self {
            sdk,
            device: file.device,
            players,
        })
    }
    pub fn load(path: &Path) -> Result<Self, AppError> {
        let bytes = read_private_file(
            path,
            MAX_IDENTITY_BYTES,
            "Global identity file unavailable",
            "invalid Global identity file",
            "Global identity file must be private to its owner",
        )?;
        Self::parse(&bytes)
    }
}
