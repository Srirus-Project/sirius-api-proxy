//! One installed snapshot in memory, with every byte checked against its hashes.

use crate::Error;
use sirius_core::scope::Scope;
use sirius_master::{
    published::{self, PublishedManifest},
    tables::File,
};
use std::path::Path;

pub(crate) struct Snapshot {
    pub manifest: PublishedManifest,
    pub manifest_bytes: Vec<u8>,
    pub tables: Vec<(File, Vec<u8>, serde_json::Value)>,
}
impl Snapshot {
    /// Reads the snapshot `id`, or the one that CURRENT names. Blocks on the disk.
    pub fn verified(source: &Path, scope: Scope, id: Option<&str>) -> Result<Self, Error> {
        let document =
            published::manifest(source, id, scope.clone()).map_err(|_| Error::Snapshot)?;
        let manifest: PublishedManifest =
            serde_json::from_slice(&document.bytes).map_err(|_| Error::Snapshot)?;
        manifest.validate(&scope).map_err(|_| Error::Snapshot)?;
        let mut tables = Vec::new();
        for file in &manifest.files {
            let name = file.name.strip_suffix(".json").ok_or(Error::Snapshot)?;
            let data =
                published::table(source, scope.region, &manifest.snapshot, name, &file.sha256)
                    .map_err(|_| Error::Snapshot)?;
            if data.bytes.len() as u64 != file.size {
                return Err(Error::Snapshot);
            }
            let value = serde_json::from_slice(&data.bytes).map_err(|_| Error::Snapshot)?;
            tables.push((file.clone(), data.bytes, value));
        }
        Ok(Self {
            manifest,
            manifest_bytes: document.bytes,
            tables,
        })
    }
    /// The size of all tables together.
    pub fn bytes(&self) -> u64 {
        self.tables.iter().map(|(file, _, _)| file.size).sum()
    }
}
