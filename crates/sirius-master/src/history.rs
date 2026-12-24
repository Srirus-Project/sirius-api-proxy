//! Reads along the chain of committed installations.
use crate::{
    chain::{publication, retention_boundary, Publication},
    error::MasterError,
    published::{manifest, Document, PublishedManifest},
    snapshot::{snapshot_directory, snapshot_name},
    store::predecessor,
};
use serde::Serialize;
use sirius_core::{digest::hash_valid, scope::Scope};
use std::{collections::BTreeSet, path::Path};

#[derive(Serialize)]
pub struct HistoryEntry {
    pub snapshot: String,
    pub version: String,
    /// The snapshot's recorded asset version, or null when none was recorded.
    pub resource_version: Option<String>,
    pub content_sha256: String,
    pub published_at: Option<chrono::DateTime<chrono::Utc>>,
    pub file_count: usize,
    pub total_size: u64,
}
#[derive(Serialize)]
pub struct History {
    pub schema_version: u32,
    pub scope: Scope,
    pub head: String,
    pub entries: Vec<HistoryEntry>,
    pub has_more: bool,
    /// Pass this snapshot as `before` to continue with older committed entries.
    pub next_before: Option<String>,
    /// Older snapshots have no predecessor record; their chronology is unknown.
    pub legacy_boundary: bool,
    /// Older committed snapshots were removed by snapshot retention. Absent means false:
    /// omitted so the serialization of directories never pruned is unchanged.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retention_boundary: bool,
}

pub fn history(root: &Path, scope: Scope, limit: usize) -> Result<History, MasterError> {
    history_page(root, scope, limit, None)
}

/// Whether a request may use `value` as `before` or as the name of a snapshot.
pub fn valid_history_cursor(value: &str) -> bool {
    snapshot_name(value)
}

pub fn history_page(
    root: &Path,
    scope: Scope,
    limit: usize,
    before: Option<&str>,
) -> Result<History, MasterError> {
    if !(1..=100).contains(&limit) {
        return Err(MasterError::Limit);
    }
    history_page_inner(root, scope, limit, before)
}

/// Traverse only the chain pinned by CURRENT; never include uncommitted directories.
pub fn committed_history(root: &Path, scope: Scope) -> Result<History, MasterError> {
    let history = history_page_inner(root, scope, 10_000, None)?;
    if history.has_more {
        return Err(MasterError::Limit);
    }
    Ok(history)
}

fn history_page_inner(
    root: &Path,
    scope: Scope,
    limit: usize,
    before: Option<&str>,
) -> Result<History, MasterError> {
    let boundary = retention_boundary(root)?;
    history_walk(root, scope, limit, before, boundary)
}

/// Test entry point: walk with the retention boundary a reader read before a pass moved it.
#[cfg(test)]
pub(crate) fn history_page_with_boundary(
    root: &Path,
    scope: Scope,
    limit: usize,
    before: Option<&str>,
    boundary: Option<String>,
) -> Result<History, MasterError> {
    history_walk(root, scope, limit, before, boundary)
}

fn history_walk(
    root: &Path,
    scope: Scope,
    limit: usize,
    before: Option<&str>,
    boundary: Option<String>,
) -> Result<History, MasterError> {
    if before.is_some_and(|v| !valid_history_cursor(v)) {
        return Err(MasterError::Format);
    }
    let head = predecessor(root)?.ok_or(MasterError::NotFound)?;
    let mut cursor_found = before.is_none();
    let mut next = Some(head.clone());
    let mut visited = BTreeSet::new();
    let mut entries = Vec::<HistoryEntry>::new();
    let mut legacy_boundary = false;
    let mut retained = false;
    while let Some(snapshot) = next.take() {
        if visited.len() == 10_000 {
            return Err(MasterError::Limit);
        }
        if !visited.insert(snapshot.clone()) {
            return Err(MasterError::Format);
        }
        let (doc, publication) = match chain_step(root, &scope, &snapshot, &visited) {
            Ok(step) => step,
            Err(error) => {
                let crossed = crossed_boundary(root, error, &snapshot, &visited)?;
                if before == Some(crossed.as_str()) {
                    entries.clear();
                } else if let Some(at) = entries.iter().position(|e| e.snapshot == crossed) {
                    entries.truncate(at + 1);
                } else {
                    // The cursor itself lies beyond the new boundary: it was pruned.
                    return Err(MasterError::NotFound);
                }
                retained = true;
                break;
            }
        };
        let value: PublishedManifest =
            serde_json::from_slice(&doc.bytes).map_err(|_| MasterError::Format)?;
        if publication.is_none() {
            legacy_boundary = true;
        }
        let published_at = publication.as_ref().map(|p| p.published_at);
        next = publication.and_then(|p| p.previous_snapshot);
        if next.is_some() && boundary.as_deref() == Some(snapshot.as_str()) {
            next = None;
            retained = true;
        }
        if !cursor_found {
            cursor_found = before == Some(snapshot.as_str());
            continue;
        }
        entries.push(HistoryEntry {
            snapshot,
            version: value.version,
            resource_version: value.resource_version,
            content_sha256: value.content_sha256,
            published_at,
            file_count: value.files.len(),
            total_size: value.files.iter().map(|f| f.size).sum(),
        });
        if entries.len() == limit {
            break;
        }
    }
    if !cursor_found {
        return Err(MasterError::NotFound);
    }
    let next_before = if next.is_some() {
        entries.last().map(|entry| entry.snapshot.clone())
    } else {
        None
    };
    Ok(History {
        schema_version: 1,
        scope,
        head,
        entries,
        has_more: next.is_some(),
        next_before,
        legacy_boundary,
        retention_boundary: retained,
    })
}

/// One committed chain step. A directory renamed away by a concurrent retention pass
/// surfaces as missing, never as a legacy snapshot without a publication record.
fn chain_step(
    root: &Path,
    scope: &Scope,
    snapshot: &str,
    visited: &BTreeSet<String>,
) -> Result<(Document, Option<Publication>), MasterError> {
    let directory = snapshot_directory(root, snapshot)?;
    let document = manifest(root, Some(snapshot), scope.clone())?;
    let record = publication(&directory, snapshot, visited)?;
    if record.is_none() {
        snapshot_directory(root, snapshot)?;
    }
    Ok((document, record))
}

/// A reader that read the boundary before a retention pass moved it can find an older
/// snapshot renamed away mid-walk. Only a new boundary this walk already crossed explains
/// that; any other missing directory remains an explicit error, never hidden as retention.
fn crossed_boundary(
    root: &Path,
    error: MasterError,
    failed: &str,
    visited: &BTreeSet<String>,
) -> Result<String, MasterError> {
    let missing = match &error {
        MasterError::NotFound => true,
        MasterError::Io(e) => e.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    };
    if !missing {
        return Err(error);
    }
    match retention_boundary(root) {
        Ok(Some(boundary)) if boundary != failed && visited.contains(&boundary) => Ok(boundary),
        _ => Err(error),
    }
}
/// Find the newest committed installation with this scoped content identity.
/// UUID and response ETag may change after an identical reimport; content identity does not.
/// The walk stops at the retention boundary: pruned content identities are not found.
pub fn manifest_by_hash(root: &Path, scope: Scope, hash: &str) -> Result<Document, MasterError> {
    if !hash_valid(hash) {
        return Err(MasterError::Format);
    }
    let boundary = retention_boundary(root)?;
    by_hash_walk(root, scope, hash, boundary)
}

/// Test entry point: look up with the retention boundary a reader read before a pass.
#[cfg(test)]
pub(crate) fn manifest_by_hash_with_boundary(
    root: &Path,
    scope: Scope,
    hash: &str,
    boundary: Option<String>,
) -> Result<Document, MasterError> {
    by_hash_walk(root, scope, hash, boundary)
}

fn by_hash_walk(
    root: &Path,
    scope: Scope,
    hash: &str,
    boundary: Option<String>,
) -> Result<Document, MasterError> {
    let mut next = predecessor(root)?;
    let mut visited = BTreeSet::new();
    while let Some(snapshot) = next.take() {
        if visited.len() == 10_000 {
            return Err(MasterError::Limit);
        }
        if !visited.insert(snapshot.clone()) {
            return Err(MasterError::Format);
        }
        let (document, record) = match chain_step(root, &scope, &snapshot, &visited) {
            Ok(step) => step,
            Err(error) => {
                crossed_boundary(root, error, &snapshot, &visited)?;
                return Err(MasterError::NotFound);
            }
        };
        let value: PublishedManifest =
            serde_json::from_slice(&document.bytes).map_err(|_| MasterError::Format)?;
        if value.content_sha256 == hash {
            return Ok(document);
        }
        if boundary.as_deref() == Some(snapshot.as_str()) {
            break;
        }
        next = record.and_then(|r| r.previous_snapshot);
    }
    Err(MasterError::NotFound)
}
