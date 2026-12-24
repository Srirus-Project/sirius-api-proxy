//! CURRENT: who may move it, how an installation moves it and what it points to.
use crate::{
    chain::Publication,
    error::MasterError,
    files::{read_bounded, read_regular, write_synced},
    json_shape::validate_json,
    limits::{MAX_JSON, MAX_MANIFEST},
    manifest::Manifest,
    snapshot::{
        recorded_region, recorded_resource_version, snapshot_directory, snapshot_name,
        snapshot_region, source_with_provenance, ImportReceipt,
    },
    tables::verify_indexed_digest,
};
use sirius_core::{
    digest::digest,
    file_lock::Exclusive,
    files::{replace, sync_directory},
    names::safe_component,
    region::Region,
};
use std::{fs, path::Path};

/// Whoever holds it is the only one that installs or removes snapshots of the directory.
pub struct WriterLock {
    _file: Exclusive,
}
impl WriterLock {
    pub fn acquire(directory: &Path) -> Result<Self, MasterError> {
        fs::create_dir_all(directory)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(".writer.lock"))?;
        let file = Exclusive::acquire(file).map_err(|_| MasterError::Busy)?;
        Ok(Self { _file: file })
    }
}

/// A complete snapshot in a staging directory of the output. Dropping it removes that directory.
pub struct PreparedImport {
    pub(crate) staging: tempfile::TempDir,
    pub(crate) receipt: ImportReceipt,
}
impl PreparedImport {
    /// Install the snapshot and move CURRENT to it. The caller holds the [`WriterLock`] of `output`.
    pub fn publish(self, output: &Path) -> Result<ImportReceipt, MasterError> {
        let snapshot = &self.receipt.snapshot;
        let previous_snapshot = predecessor(output)?;
        // One directory holds one region's history: never chain onto another region.
        if let Some(previous) = &previous_snapshot {
            if snapshot_region(output, previous)? != self.receipt.region {
                return Err(MasterError::Format);
            }
        }
        let publication = Publication {
            schema_version: 1,
            snapshot: snapshot.clone(),
            previous_snapshot,
            published_at: chrono::Utc::now(),
        };
        write_synced(
            &self.staging.path().join("publication.json"),
            &serde_json::to_vec(&publication).map_err(|_| MasterError::Format)?,
        )?;
        sync_directory(self.staging.path())?;
        fs::rename(self.staging.path(), output.join(snapshot))?;
        sync_directory(output)?;
        replace(&output.join("CURRENT"), snapshot.as_bytes())?;
        Ok(self.receipt)
    }
}

pub fn current_snapshot(root: &Path) -> Result<String, MasterError> {
    let bytes = read_regular(&root.join("CURRENT"), 128)?;
    let snapshot = String::from_utf8(bytes).map_err(|_| MasterError::Format)?;
    snapshot_directory(root, &snapshot)?;
    Ok(snapshot)
}
/// The snapshot that the next installation follows, `None` in a new directory.
pub(crate) fn predecessor(root: &Path) -> Result<Option<String>, MasterError> {
    let pointer = match read_regular(&root.join("CURRENT"), 128) {
        Ok(bytes) => bytes,
        Err(MasterError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let snapshot = String::from_utf8(pointer).map_err(|_| MasterError::Format)?;
    let directory = snapshot_directory(root, &snapshot)?;
    source_with_provenance(&directory)?;
    Ok(Some(snapshot))
}

pub struct MasterDocument {
    pub version: String,
    /// Lowercase hex SHA-256 of `bytes`, computed from the same pinned snapshot after
    /// integrity checks.
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// [`read_current_in`] for whatever region the directory belongs to.
#[cfg(any(test, feature = "test-support"))]
pub fn read_current(directory: &Path, table: Option<&str>) -> Result<MasterDocument, MasterError> {
    read_current_checked(directory, table, None)
}
/// Pin CURRENT once, so concurrent imports cannot mix two versions in one read. The installed
/// snapshot must belong to `region` (a receipt without a region is a legacy JP snapshot).
/// Cross-region directories are rejected.
pub fn read_current_in(
    directory: &Path,
    table: Option<&str>,
    region: Region,
) -> Result<MasterDocument, MasterError> {
    read_current_checked(directory, table, Some(region))
}
fn read_current_checked(
    directory: &Path,
    table: Option<&str>,
    expected: Option<Region>,
) -> Result<MasterDocument, MasterError> {
    read_current_inner(directory, table, expected).map(|(document, _)| document)
}
/// For unchanged polls only: the installed `table` of `region` is `version` and intact. An
/// indexed table whose length and SHA-256 match was validated as JSON before its index was
/// written, so only legacy unindexed tables are parsed again.
pub fn current_table_intact(directory: &Path, table: &str, region: Region, version: &str) -> bool {
    matches!(
        read_current_inner(directory, Some(table), Some(region)),
        Ok((document, indexed))
            if document.version == version && (indexed || validate_json(&document.bytes).is_ok())
    )
}
/// Also reports whether a table read was checked against the snapshot index.
fn read_current_inner(
    directory: &Path,
    table: Option<&str>,
    expected: Option<Region>,
) -> Result<(MasterDocument, bool), MasterError> {
    let pointer = read_bounded(&directory.join("CURRENT"), 128)?;
    let snapshot = std::str::from_utf8(&pointer).map_err(|_| MasterError::Format)?;
    if !snapshot_name(snapshot) {
        return Err(MasterError::Format);
    }
    let directory = directory.join(snapshot);
    let manifest = Manifest::parse(&read_bounded(
        &directory.join("MasterManifest.json"),
        MAX_MANIFEST,
    )?)?;
    let receipt: serde_json::Value =
        serde_json::from_slice(&read_bounded(&directory.join("receipt.json"), 4096)?)
            .map_err(|_| MasterError::Format)?;
    let region = recorded_region(&receipt)?;
    if expected.is_some_and(|expected| expected != region) {
        return Err(MasterError::Format);
    }
    let (sha256, bytes, indexed) = if let Some(table) = table {
        if !safe_component(table)
            || !manifest
                .files
                .iter()
                .any(|f| f.name == format!("{table}.bin"))
        {
            return Err(MasterError::NotFound);
        }
        let bytes = read_bounded(&directory.join(format!("{table}.json")), MAX_JSON)?;
        let sha256 = digest(&bytes);
        let indexed =
            verify_indexed_digest(&directory, &manifest, table, bytes.len() as u64, &sha256)?;
        (sha256, bytes, indexed)
    } else {
        let source = receipt
            .get("source")
            .and_then(serde_json::Value::as_str)
            .filter(|source| matches!(*source, "local-import" | "remote" | "registry"))
            .ok_or(MasterError::Format)?;
        if receipt["version"] != manifest.version || receipt["snapshot"] != snapshot {
            return Err(MasterError::Format);
        }
        let mut status = serde_json::json!({
            "version":manifest.version, "snapshot":snapshot,
            "source":source, "region":region,
            "tables":manifest.files.iter().map(|f|f.name.trim_end_matches(".bin")).collect::<Vec<_>>()
        });
        if let Some(resource) = recorded_resource_version(&receipt)? {
            status["resource_version"] = resource.into();
        }
        let bytes = serde_json::to_vec(&status).map_err(|_| MasterError::Format)?;
        (digest(&bytes), bytes, false)
    };
    Ok((
        MasterDocument {
            version: manifest.version,
            sha256,
            bytes,
        },
        indexed,
    ))
}
