//! One installed snapshot: its directory, its source manifest and the receipt of its import.
use crate::{error::MasterError, files::read_regular, limits::MAX_MANIFEST, manifest::Manifest};
use serde::Serialize;
use sirius_core::{
    names::{safe_component, safe_version},
    region::Region,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub struct ImportReceipt {
    pub version: String,
    pub snapshot: String,
    pub tables: usize,
    pub json_bytes: u64,
    pub source: &'static str,
    /// Region whose game/owner produced this snapshot. Receipts written before 1.2.1 have no
    /// region; they are legacy JP snapshots (the only region with Master storage then).
    pub region: Region,
    /// Asset (resource) version observed in the same game VERSION response that produced
    /// `version`, or carried from the owner manifest. Absent for legacy snapshots and imports
    /// without an explicit value; never synthesized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_version: Option<String>,
}
/// Read the optional asset-version provenance of a snapshot receipt. A present value must be
/// a safe version string; absence is the legacy state.
pub(crate) fn recorded_resource_version(
    receipt: &serde_json::Value,
) -> Result<Option<String>, MasterError> {
    match receipt.get("resource_version") {
        None => Ok(None),
        Some(serde_json::Value::String(value)) if safe_version(value) => Ok(Some(value.clone())),
        Some(_) => Err(MasterError::Format),
    }
}
/// The region recorded in a snapshot receipt; absent means a legacy JP snapshot, and the
/// deprecated alias of `hk` is read as `hk`.
pub(crate) fn recorded_region(receipt: &serde_json::Value) -> Result<Region, MasterError> {
    match receipt.get("region") {
        None => Ok(Region::Jp),
        // Receipts written by pre-1.2.1 builds may record the deprecated alias of `hk`.
        Some(value) => value
            .as_str()
            .and_then(Region::from_recorded_name)
            .filter(|region| region.master_supported())
            .ok_or(MasterError::Format),
    }
}
/// Checks the name of a snapshot from a file or a request before it becomes a path.
pub(crate) fn snapshot_name(value: &str) -> bool {
    value.starts_with("master-") && safe_component(value)
}
pub(crate) fn snapshot_directory(root: &Path, snapshot: &str) -> Result<PathBuf, MasterError> {
    if !snapshot_name(snapshot) {
        return Err(MasterError::NotFound);
    }
    let path = root.join(snapshot);
    let metadata = fs::symlink_metadata(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MasterError::NotFound
        } else {
            e.into()
        }
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(MasterError::Format);
    }
    Ok(path)
}
pub(crate) fn source(directory: &Path, region: Region) -> Result<Manifest, MasterError> {
    let (source, _, recorded) = source_with_provenance(directory)?;
    if recorded != region {
        return Err(MasterError::Format);
    }
    Ok(source)
}
/// Region recorded by a committed snapshot (legacy receipts without one are JP).
pub(crate) fn snapshot_region(root: &Path, snapshot: &str) -> Result<Region, MasterError> {
    let directory = snapshot_directory(root, snapshot)?;
    source_with_provenance(&directory).map(|(_, _, region)| region)
}
pub(crate) fn source_with_provenance(
    directory: &Path,
) -> Result<(Manifest, Option<String>, Region), MasterError> {
    let source = Manifest::parse(&read_regular(
        &directory.join("MasterManifest.json"),
        MAX_MANIFEST,
    )?)?;
    let receipt: serde_json::Value =
        serde_json::from_slice(&read_regular(&directory.join("receipt.json"), 4096)?)
            .map_err(|_| MasterError::Format)?;
    if receipt["version"] != source.version
        || receipt["snapshot"].as_str() != directory.file_name().and_then(|name| name.to_str())
        || receipt["tables"].as_u64() != Some(source.files.len() as u64)
        || !matches!(
            receipt["source"].as_str(),
            Some("local-import" | "remote" | "registry")
        )
    {
        return Err(MasterError::Format);
    }
    let resource_version = recorded_resource_version(&receipt)?;
    let region = recorded_region(&receipt)?;
    Ok((source, resource_version, region))
}
