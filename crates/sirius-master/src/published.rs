//! Manifests and pinned tables of installed snapshots, as the API and the registry serve them.
use crate::{
    error::MasterError,
    files::read_regular,
    json_shape::validate_json,
    limits::MAX_JSON,
    manifest::Manifest,
    snapshot::{snapshot_directory, source, source_with_provenance},
    store::current_snapshot,
    tables::{inventory, verify_indexed_digest, File, Inventory},
};
use serde::{Deserialize, Serialize};
use sirius_core::{
    digest::{digest, hash_valid},
    names::{safe_component, safe_version},
    region::Region,
    scope::Scope,
};
use std::path::Path;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedManifest {
    pub schema_version: u32,
    pub scope: Scope,
    pub snapshot: String,
    pub version: String,
    /// Asset (resource) version recorded with this installation, from the same game VERSION
    /// observation as `version` (or carried from the owner). Absent on legacy snapshots.
    /// Provenance only: excluded from `content_sha256`, which identifies table content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_version: Option<String>,
    pub content_sha256: String,
    pub files: Vec<File>,
    /// Original encrypted-file metadata, without any CDN credentials or keys.
    pub source_manifest: Manifest,
}
impl PublishedManifest {
    pub fn validate(&self, scope: &Scope) -> Result<(), MasterError> {
        if self.schema_version != 1
            || &self.scope != scope
            || !scope.region.master_supported()
            || !self.snapshot.starts_with("master-")
            || !safe_component(&self.snapshot)
            || self.version != self.source_manifest.version
            || self
                .resource_version
                .as_deref()
                .is_some_and(|v| !safe_version(v))
        {
            return Err(MasterError::Format);
        }
        let source = Manifest::parse(
            &serde_json::to_vec(&self.source_manifest).map_err(|_| MasterError::Format)?,
        )?;
        if source
            .files
            .windows(2)
            .any(|pair| pair[0].name >= pair[1].name)
        {
            return Err(MasterError::Format);
        }
        let inventory = Inventory {
            schema_version: 1,
            version: self.version.clone(),
            files: self.files.clone(),
        };
        inventory.validate(&source)?;
        if content_hash(scope, &source, &inventory)? != self.content_sha256 {
            return Err(MasterError::Integrity);
        }
        Ok(())
    }
}
pub(crate) fn content_hash(
    scope: &Scope,
    source: &Manifest,
    inventory: &Inventory,
) -> Result<String, MasterError> {
    // Provenance like `resource_version`: it must not change the identity of the tables.
    let source = &Manifest {
        release_version: None,
        ..source.clone()
    };
    let bytes=serde_json::to_vec(&serde_json::json!({"schema_version":1,"scope":scope,"source_manifest":source,"files":inventory.files})).map_err(|_|MasterError::Format)?;
    Ok(digest(&bytes))
}
pub struct Document {
    pub bytes: Vec<u8>,
    pub etag: String,
    pub version: String,
}
pub fn manifest(
    root: &Path,
    snapshot: Option<&str>,
    scope: Scope,
) -> Result<Document, MasterError> {
    if !scope.region.master_supported()
        || scope.environment.is_empty()
        || scope.environment.len() > 256
        || !scope
            .environment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(MasterError::Format);
    }
    let snapshot = match snapshot {
        Some(v) => v.to_owned(),
        None => current_snapshot(root)?,
    };
    let directory = snapshot_directory(root, &snapshot)?;
    let (mut source, resource_version, region) = source_with_provenance(&directory)?;
    // Content identity is scoped: a snapshot is served only under the region that made it.
    if region != scope.region {
        return Err(MasterError::Format);
    }
    source.files.sort_by(|a, b| a.name.cmp(&b.name));
    let inventory = inventory(&directory, &source)?;
    let content = content_hash(&scope, &source, &inventory)?;
    let manifest = PublishedManifest {
        schema_version: 1,
        scope,
        snapshot,
        version: source.version.clone(),
        resource_version,
        content_sha256: content,
        files: inventory.files,
        source_manifest: source,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(|_| MasterError::Format)?;
    Ok(Document {
        etag: format!("\"{}\"", digest(&bytes)),
        version: manifest.version,
        bytes,
    })
}
pub fn table(
    root: &Path,
    region: Region,
    snapshot: &str,
    table: &str,
    expected_hash: &str,
) -> Result<Document, MasterError> {
    table_read(root, region, snapshot, table, expected_hash, true)
}
/// For unchanged polls only. An indexed table whose length and SHA-256 match was validated
/// as JSON before its index was written, so only legacy unindexed tables are parsed again.
pub fn table_intact(
    root: &Path,
    region: Region,
    snapshot: &str,
    table: &str,
    expected_hash: &str,
) -> bool {
    table_read(root, region, snapshot, table, expected_hash, false).is_ok()
}
fn table_read(
    root: &Path,
    region: Region,
    snapshot: &str,
    table: &str,
    expected_hash: &str,
    validate_indexed: bool,
) -> Result<Document, MasterError> {
    if !safe_component(table) || !hash_valid(expected_hash) {
        return Err(MasterError::NotFound);
    }
    let directory = snapshot_directory(root, snapshot)?;
    let source = source(&directory, region)?;
    if !source
        .files
        .iter()
        .any(|entry| entry.name == format!("{table}.bin"))
    {
        return Err(MasterError::NotFound);
    }
    let bytes = read_regular(&directory.join(format!("{table}.json")), MAX_JSON)?;
    if digest(&bytes) != expected_hash {
        return Err(MasterError::Integrity);
    }
    // The check above proved `expected_hash` is the digest of these bytes.
    let indexed = verify_indexed_digest(
        &directory,
        &source,
        table,
        bytes.len() as u64,
        expected_hash,
    )?;
    if validate_indexed || !indexed {
        validate_json(&bytes).map_err(|_| MasterError::Format)?;
    }
    Ok(Document {
        etag: format!("\"{expected_hash}\""),
        version: source.version,
        bytes,
    })
}
