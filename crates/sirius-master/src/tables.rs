//! `tables.json`: size and digest of every decoded table of a snapshot.
use crate::{
    error::MasterError,
    files::read_regular,
    json_shape::validate_json,
    limits::{MAX_INDEX, MAX_JSON, MAX_TOTAL},
    manifest::Manifest,
};
use serde::{Deserialize, Serialize};
use sirius_core::digest::{digest, hash_valid};
use std::{fs, path::Path};

/// The order of the fields is part of content hashes.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub schema_version: u32,
    pub version: String,
    pub files: Vec<File>,
}
pub(crate) fn file(name: String, bytes: &[u8]) -> File {
    File {
        name,
        size: bytes.len() as u64,
        sha256: digest(bytes),
    }
}
impl Inventory {
    pub fn validate(&self, source: &Manifest) -> Result<(), MasterError> {
        if self.schema_version != 1
            || self.version != source.version
            || self.files.len() != source.files.len()
        {
            return Err(MasterError::Format);
        }
        let mut expected = source
            .files
            .iter()
            .map(|e| e.name.replace(".bin", ".json"))
            .collect::<Vec<_>>();
        expected.sort();
        let mut total = 0u64;
        for (entry, name) in self.files.iter().zip(expected) {
            if entry.name != name
                || entry.size == 0
                || entry.size > MAX_JSON
                || !hash_valid(&entry.sha256)
            {
                return Err(MasterError::Format);
            }
            total = total.checked_add(entry.size).ok_or(MasterError::Limit)?;
        }
        if total > MAX_TOTAL {
            return Err(MasterError::Limit);
        }
        Ok(())
    }
}
pub(crate) fn inventory(directory: &Path, source: &Manifest) -> Result<Inventory, MasterError> {
    let path = directory.join("tables.json");
    let value = match fs::symlink_metadata(&path) {
        Ok(_) => serde_json::from_slice::<Inventory>(&read_regular(&path, MAX_INDEX)?)
            .map_err(|_| MasterError::Format)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Existing 1.1 snapshots remain readable. Compute their manifest in memory;
            // pinned blob reads still verify the caller's digest, without rescanning all tables.
            let mut files = Vec::new();
            let mut total = 0u64;
            for entry in &source.files {
                let name = entry.name.replace(".bin", ".json");
                let bytes = read_regular(&directory.join(&name), MAX_JSON)?;
                total += bytes.len() as u64;
                if total > MAX_TOTAL {
                    return Err(MasterError::Limit);
                }
                validate_json(&bytes).map_err(|_| MasterError::Format)?;
                files.push(file(name, &bytes));
            }
            files.sort_by(|a, b| a.name.cmp(&b.name));
            Inventory {
                schema_version: 1,
                version: source.version.clone(),
                files,
            }
        }
        Err(e) => return Err(e.into()),
    };
    value.validate(source)?;
    Ok(value)
}
/// Strengthens ordinary table reads as well; absent indexes preserve 1.1 compatibility.
/// `size`/`sha256` describe bytes the caller already read, so they are hashed only once.
/// `Ok(true)` means the index exists and matched; `Ok(false)` is a legacy unindexed snapshot.
pub(crate) fn verify_indexed_digest(
    directory: &Path,
    source: &Manifest,
    table: &str,
    size: u64,
    sha256: &str,
) -> Result<bool, MasterError> {
    let path = directory.join("tables.json");
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let index: Inventory = serde_json::from_slice(&read_regular(&path, MAX_INDEX)?)
                .map_err(|_| MasterError::Format)?;
            index.validate(source)?;
            let entry = index
                .files
                .iter()
                .find(|e| e.name == format!("{table}.json"))
                .ok_or(MasterError::Format)?;
            if entry.size != size || entry.sha256 != sha256 {
                return Err(MasterError::Integrity);
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
