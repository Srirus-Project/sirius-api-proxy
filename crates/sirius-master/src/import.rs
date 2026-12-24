//! From a source directory or a registry download to an installed snapshot.
use crate::{
    decoder::MasterDecoder,
    error::MasterError,
    files::{read_bounded, write_synced},
    json_shape::validate_json,
    limits::{MAX_ENCRYPTED, MAX_MANIFEST, MAX_TOTAL},
    manifest::Manifest,
    published::PublishedManifest,
    snapshot::ImportReceipt,
    store::{PreparedImport, WriterLock},
    tables::{file, Inventory},
};
use sirius_core::{
    digest::digest,
    files::{sync_directory, sync_existing_file},
    names::safe_version,
    region::Region,
};
use std::{fs, path::Path};

/// Import the client bundled/encrypted directory. Publish only after every table
/// passes size, SHA-256, cipher padding, gzip and JSON validation.
pub fn import_directory(
    input: &Path,
    output: &Path,
    decoder: &MasterDecoder,
) -> Result<ImportReceipt, MasterError> {
    import_directory_with_resource_version(input, output, decoder, None)
}
/// Local JP import with an operator-supplied asset version (there is no game observation).
pub fn import_directory_with_resource_version(
    input: &Path,
    output: &Path,
    decoder: &MasterDecoder,
    resource_version: Option<&str>,
) -> Result<ImportReceipt, MasterError> {
    import_directory_for_region(input, output, decoder, resource_version, Region::Jp)
}
/// Local import recorded for an explicit region. The output directory must not already hold
/// another region's snapshots.
pub fn import_directory_for_region(
    input: &Path,
    output: &Path,
    decoder: &MasterDecoder,
    resource_version: Option<&str>,
    region: Region,
) -> Result<ImportReceipt, MasterError> {
    if !region.master_supported() {
        return Err(MasterError::Format);
    }
    let _lock = WriterLock::acquire(output)?;
    prepare_directory(
        input,
        output,
        decoder,
        "local-import",
        resource_version.map(str::to_owned),
        region,
    )?
    .publish(output)
}

pub fn prepare_directory(
    input: &Path,
    output: &Path,
    decoder: &MasterDecoder,
    source: &'static str,
    resource_version: Option<String>,
    region: Region,
) -> Result<PreparedImport, MasterError> {
    if !region.master_supported()
        || resource_version
            .as_deref()
            .is_some_and(|v| !safe_version(v))
    {
        return Err(MasterError::Format);
    }
    let manifest_bytes = read_bounded(&input.join("MasterManifest.json"), MAX_MANIFEST)?;
    let manifest = Manifest::parse(&manifest_bytes)?;
    fs::create_dir_all(output)?;
    let staging = tempfile::Builder::new()
        .prefix(".master-stage-")
        .tempdir_in(output)?;
    let mut total = 0;
    let mut indexed_files = Vec::new();
    for entry in &manifest.files {
        let bytes = read_bounded(&input.join(&entry.name), MAX_ENCRYPTED)?;
        let json = decoder.decode(entry, &bytes)?;
        total += json.len() as u64;
        if total > MAX_TOTAL {
            return Err(MasterError::Limit);
        }
        write_synced(
            &staging.path().join(entry.name.replace(".bin", ".json")),
            &json,
        )?;
        indexed_files.push(file(entry.name.replace(".bin", ".json"), &json));
    }
    indexed_files.sort_by(|a, b| a.name.cmp(&b.name));
    let index = Inventory {
        schema_version: 1,
        version: manifest.version.clone(),
        files: indexed_files,
    };
    index.validate(&manifest)?;
    write_synced(
        &staging.path().join("tables.json"),
        &serde_json::to_vec(&index).map_err(|_| MasterError::Format)?,
    )?;
    write_synced(&staging.path().join("MasterManifest.json"), &manifest_bytes)?;
    let snapshot = format!("master-{}", uuid::Uuid::new_v4().simple());
    let receipt = ImportReceipt {
        version: manifest.version,
        snapshot: snapshot.clone(),
        tables: manifest.files.len(),
        json_bytes: total,
        source,
        region,
        resource_version,
    };
    write_synced(
        &staging.path().join("receipt.json"),
        &serde_json::to_vec(&receipt).map_err(|_| MasterError::Format)?,
    )?;
    sync_directory(staging.path())?;
    Ok(PreparedImport { staging, receipt })
}

/// Validate staged plaintext from a pinned owner; never publish from the blocking worker.
pub fn prepare_registry(
    staging: tempfile::TempDir,
    manifest: &PublishedManifest,
) -> Result<PreparedImport, MasterError> {
    manifest.validate(&manifest.scope)?;
    let mut total = 0;
    for entry in &manifest.files {
        let path = staging.path().join(&entry.name);
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(MasterError::Format);
        }
        let bytes = read_bounded(&path, entry.size)?;
        if bytes.len() as u64 != entry.size || digest(&bytes) != entry.sha256 {
            return Err(MasterError::Integrity);
        }
        validate_json(&bytes).map_err(|_| MasterError::Format)?;
        sync_existing_file(&path)?;
        total += entry.size;
    }
    let index = Inventory {
        schema_version: 1,
        version: manifest.version.clone(),
        files: manifest.files.clone(),
    };
    write_synced(
        &staging.path().join("tables.json"),
        &serde_json::to_vec(&index).map_err(|_| MasterError::Format)?,
    )?;
    write_synced(
        &staging.path().join("MasterManifest.json"),
        &serde_json::to_vec(&manifest.source_manifest).map_err(|_| MasterError::Format)?,
    )?;
    let receipt = ImportReceipt {
        version: manifest.version.clone(),
        snapshot: format!("master-{}", uuid::Uuid::new_v4().simple()),
        tables: manifest.files.len(),
        json_bytes: total,
        source: "registry",
        region: manifest.scope.region,
        resource_version: manifest.resource_version.clone(),
    };
    write_synced(
        &staging.path().join("receipt.json"),
        &serde_json::to_vec(&receipt).map_err(|_| MasterError::Format)?,
    )?;
    sync_directory(staging.path())?;
    Ok(PreparedImport { staging, receipt })
}
