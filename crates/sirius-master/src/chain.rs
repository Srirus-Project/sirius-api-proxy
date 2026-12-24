//! The records that link the installations of a directory: `publication.json` in a snapshot names
//! its predecessor, `retention.json` beside CURRENT names the oldest snapshot that was kept.
use crate::{
    error::MasterError,
    files::{read_regular, replace},
};
use serde::{Deserialize, Serialize};
use sirius_core::names::safe_component;
use std::{collections::BTreeSet, path::Path};

/// Installed with the snapshot before CURRENT changes. The predecessor is the last
/// committed snapshot, never a directory discovered by scanning staging/orphans.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub schema_version: u32,
    pub snapshot: String,
    pub previous_snapshot: Option<String>,
    pub published_at: chrono::DateTime<chrono::Utc>,
}
/// `None` for a snapshot from before the record. `visited` holds the newer part of the chain, which
/// a predecessor can never be in.
pub(crate) fn publication(
    directory: &Path,
    snapshot: &str,
    visited: &BTreeSet<String>,
) -> Result<Option<Publication>, MasterError> {
    match read_regular(&directory.join("publication.json"), 4096) {
        Ok(bytes) => {
            let record: Publication =
                serde_json::from_slice(&bytes).map_err(|_| MasterError::Format)?;
            if record.schema_version != 1
                || record.snapshot != snapshot
                || record.previous_snapshot.as_ref().is_some_and(|previous| {
                    !previous.starts_with("master-")
                        || !safe_component(previous)
                        || visited.contains(previous)
                })
            {
                return Err(MasterError::Format);
            }
            Ok(Some(record))
        }
        Err(MasterError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `retention.json`: the oldest retained snapshot. Data, not configuration: readers honour
/// it even after retention is unconfigured, because older snapshots no longer exist.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionRecord {
    schema_version: u32,
    boundary: String,
}

pub fn retention_boundary(root: &Path) -> Result<Option<String>, MasterError> {
    let bytes = match read_regular(&root.join("retention.json"), 4096) {
        Ok(bytes) => bytes,
        Err(MasterError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let record: RetentionRecord =
        serde_json::from_slice(&bytes).map_err(|_| MasterError::Format)?;
    if record.schema_version != 1
        || !record.boundary.starts_with("master-")
        || !safe_component(&record.boundary)
    {
        return Err(MasterError::Format);
    }
    Ok(Some(record.boundary))
}

pub(crate) fn write_retention(root: &Path, boundary: &str) -> Result<(), MasterError> {
    let record = RetentionRecord {
        schema_version: 1,
        boundary: boundary.to_owned(),
    };
    let bytes = serde_json::to_vec(&record).map_err(|_| MasterError::Format)?;
    replace(root, "retention.json", &bytes)
}
