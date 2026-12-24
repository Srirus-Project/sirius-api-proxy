//! `MasterManifest.json`: the version of the tables and the encrypted files of a source.
use crate::{
    error::MasterError,
    limits::{MAX_ENCRYPTED, MAX_MANIFEST, MAX_TOTAL},
};
use serde::{Deserialize, Serialize};
use sirius_core::names::{safe_component, safe_version};
use std::collections::BTreeSet;

/// The order of the fields, here and in [`Entry`], is part of content hashes.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: String,
    /// Dotted release of the tables (`1.3.0.300`), sent by the game since client 1.3. Provenance
    /// only: kept in the source manifest, excluded from `content_sha256`, absent on older ones.
    #[serde(
        rename = "releaseVersion",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub release_version: Option<String>,
    pub files: Vec<Entry>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub hash: String,
    pub size: u64,
}
impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self, MasterError> {
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(MasterError::Limit);
        }
        let manifest: Self = serde_json::from_slice(bytes).map_err(|_| MasterError::Format)?;
        if !safe_version(&manifest.version)
            || manifest
                .release_version
                .as_deref()
                .is_some_and(|v| !safe_version(v))
            || manifest.files.is_empty()
            || manifest.files.len() > 4096
        {
            return Err(MasterError::Format);
        }
        let mut names = BTreeSet::new();
        let mut total = 0;
        for entry in &manifest.files {
            let stem = entry.name.strip_suffix(".bin").ok_or(MasterError::Format)?;
            if stem == "MasterManifest"
                || !stem.starts_with("Master")
                || !safe_component(stem)
                || !names.insert(&entry.name)
                || entry.hash.len() != 64
                || !entry.hash.bytes().all(|b| b.is_ascii_hexdigit())
                || entry.size <= 64
                || entry.size > MAX_ENCRYPTED
                || entry.size % 32 != 0
            {
                return Err(MasterError::Format);
            }
            total += entry.size;
        }
        if total > MAX_TOTAL {
            return Err(MasterError::Limit);
        }
        Ok(manifest)
    }
}
