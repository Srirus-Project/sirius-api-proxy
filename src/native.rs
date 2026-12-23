//! Native wire and Protobuf JSON codecs generated at project build time.
use crate::error::AppError;
use prost::Message;
use serde::{de::DeserializeOwned, Serialize};
use sirius_core::family::Family;
// Each protocol family has independent generated messages and dispatch tables.
#[allow(clippy::all, dead_code)]
mod jp {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/jp/messages.rs"));
    include!(concat!(env!("OUT_DIR"), "/jp/dispatch.rs"));
}
#[allow(clippy::all, dead_code)]
mod global {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/global/messages.rs"));
    include!(concat!(env!("OUT_DIR"), "/global/dispatch.rs"));
}
#[cfg(test)]
pub const SHA256: &str = jp::SHA256;
/// The bundle the generated codecs of a family belong to.
pub fn fingerprint(family: Family) -> Option<&'static str> {
    match family {
        Family::Jp => Some(jp::SHA256),
        Family::Global => Some(global::SHA256),
        Family::Cn => None,
    }
}
pub fn encode(
    family: Family,
    route: &str,
    value: &serde_json::Value,
) -> Result<Option<Vec<u8>>, AppError> {
    match family {
        Family::Jp => jp::encode(route, value),
        Family::Global => global::encode(route, value),
        Family::Cn => Err(AppError::ProtocolDefinition),
    }
}
pub fn decode(
    family: Family,
    route: &str,
    bytes: &[u8],
) -> Result<Option<serde_json::Value>, AppError> {
    match family {
        Family::Jp => jp::decode(route, bytes),
        Family::Global => global::decode(route, bytes),
        Family::Cn => Err(AppError::ProtocolDefinition),
    }
}
fn encode_message<T: Message + DeserializeOwned>(
    value: &serde_json::Value,
) -> Result<Option<Vec<u8>>, AppError> {
    // pbjson rejects unknown numeric enums; the caller uses the pinned dynamic
    // schema for JSON cases unsupported by the generator.
    Ok(T::deserialize(value)
        .ok()
        .map(|message| message.encode_to_vec()))
}
fn decode_message<T: Message + Default + Serialize>(
    bytes: &[u8],
) -> Result<Option<serde_json::Value>, AppError> {
    let message = T::decode(bytes).map_err(|_| AppError::Protocol)?;
    Ok(serde_json::to_value(message).ok())
}
