//! The files of a publication, written from a verified snapshot into a temporary directory.
use crate::{
    error::Error,
    layout::{reindent, version_document, Layout, PUBLICATION_FILE, VERSION_FILE},
};
use sirius_core::{digest::hash_valid, scope::Scope};
use sirius_master::published::{manifest, table, PublishedManifest};
use std::{fs, path::Path};
use tempfile::TempDir;

pub(crate) struct Staging {
    pub(crate) directory: TempDir,
    pub(crate) manifest: PublishedManifest,
    /// The files in `directory`, sorted.
    pub(crate) names: Vec<String>,
}
impl Staging {
    /// Verifies the current snapshot of `scope` in `source` and writes its tables and the metadata
    /// of `layout`.
    pub(crate) fn write(source: &Path, scope: Scope, layout: Layout) -> Result<Self, Error> {
        let document = manifest(source, None, scope).map_err(|_| Error::Snapshot)?;
        let manifest: PublishedManifest =
            serde_json::from_slice(&document.bytes).map_err(|_| Error::Snapshot)?;
        // The hash becomes a commit trailer; lowercase hex cannot inject lines into the message.
        if !hash_valid(&manifest.content_sha256) {
            return Err(Error::Snapshot);
        }
        // Fail before any Git command: an indented publication never carries a synthesized value.
        let (metadata, bytes) = match layout {
            Layout::IndentedRoot => {
                let asset_version = manifest.resource_version.as_deref();
                let asset_version = asset_version.ok_or(Error::AssetVersion)?;
                let document = version_document(&manifest.version, asset_version);
                (VERSION_FILE, document)
            }
            Layout::Native => (PUBLICATION_FILE, publication_document(&manifest)?),
        };
        let directory = tempfile::tempdir().map_err(|_| Error::Snapshot)?;
        let mut names = Vec::new();
        for file in &manifest.files {
            if matches!(file.name.as_str(), PUBLICATION_FILE | VERSION_FILE) {
                return Err(Error::Snapshot);
            }
            let name = file.name.strip_suffix(".json").ok_or(Error::Snapshot)?;
            let document = table(
                source,
                manifest.scope.region,
                &manifest.snapshot,
                name,
                &file.sha256,
            )
            .map_err(|_| Error::Snapshot)?;
            if document.bytes.len() as u64 != file.size {
                return Err(Error::Snapshot);
            }
            let bytes = match layout {
                Layout::Native => document.bytes,
                Layout::IndentedRoot => reindent(&document.bytes).ok_or(Error::Snapshot)?,
            };
            fs::write(directory.path().join(&file.name), bytes).map_err(|_| Error::Snapshot)?;
            names.push(file.name.clone());
        }
        fs::write(directory.path().join(metadata), bytes).map_err(|_| Error::Snapshot)?;
        names.push(metadata.into());
        names.sort();
        Ok(Self {
            directory,
            manifest,
            names,
        })
    }
}
/// Node-local UUIDs are excluded, so an identical import produces the same Git tree.
/// Asset provenance is excluded too, keeping the 1.2.0 native tree a function of content.
fn publication_document(manifest: &PublishedManifest) -> Result<Vec<u8>, Error> {
    let mut metadata = serde_json::to_value(manifest).map_err(|_| Error::Snapshot)?;
    let object = metadata.as_object_mut().ok_or(Error::Snapshot)?;
    object.remove("snapshot");
    object.remove("resource_version");
    serde_json::to_vec_pretty(&metadata).map_err(|_| Error::Snapshot)
}
