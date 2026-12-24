//! Runtime .proto bundles. Compilation and imports use a bounded in-memory snapshot.
use crate::{
    contract::{method, validate_contract},
    native, source,
};
use chrono::{DateTime, Utc};
use prost::Message;
use prost_reflect::DescriptorPool;
use serde::Serialize;
use sirius_core::{error::AppError, family::Family};
use std::path::Path;

#[derive(Clone, Serialize)]
pub struct ProtocolStatus {
    pub family: Family,
    pub version: String,
    pub sha256: String,
    pub generation: u64,
    pub loaded_at: DateTime<Utc>,
    pub files: usize,
    pub source: &'static str,
    pub codec: &'static str,
    pub native_sha256: &'static str,
}
pub struct ProtocolBundle {
    pub pool: DescriptorPool,
    pub status: ProtocolStatus,
}
impl ProtocolBundle {
    pub fn encode(&self, route: &str, value: serde_json::Value) -> Result<Vec<u8>, AppError> {
        if self.status.codec == "native" {
            if let Some(encoded) = native::encode(self.status.family, route, &value)? {
                return Ok(encoded);
            }
        }
        let method = method(&self.pool, route)?;
        let message = prost_reflect::DynamicMessage::deserialize(method.input(), value)
            .map_err(|_| AppError::InvalidRequest)?;
        Ok(message.encode_to_vec())
    }
    pub fn decode(&self, route: &str, bytes: &[u8]) -> Result<serde_json::Value, AppError> {
        if self.status.codec == "native" {
            if let Some(decoded) = native::decode(self.status.family, route, bytes)? {
                return Ok(decoded);
            }
        }
        let method = method(&self.pool, route)?;
        let message = prost_reflect::DynamicMessage::decode(method.output(), bytes)
            .map_err(|_| AppError::Protocol)?;
        serde_json::to_value(message).map_err(|_| AppError::Protocol)
    }

    pub fn load(directory: &Path) -> Result<Self, AppError> {
        let compiled = source::compile(directory).map_err(|_| AppError::ProtocolDefinition)?;
        let pool = DescriptorPool::decode(compiled.encoded.as_slice())
            .map_err(|_| AppError::ProtocolDefinition)?;
        validate_contract(&pool, compiled.family)?;
        let native_sha256 =
            native::fingerprint(compiled.family).ok_or(AppError::ProtocolDefinition)?;
        let codec = if compiled.sha256 == native_sha256 {
            "native"
        } else {
            "dynamic"
        };
        Ok(Self {
            pool,
            status: ProtocolStatus {
                family: compiled.family,
                version: compiled.version,
                sha256: compiled.sha256,
                generation: 1,
                loaded_at: Utc::now(),
                files: compiled.files,
                source: "proto",
                codec,
                native_sha256,
            },
        })
    }
}
