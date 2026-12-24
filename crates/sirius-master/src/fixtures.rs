//! Master snapshots, scopes, histories and retention for tests.

use crate::{
    decoder::MasterDecoder,
    error::MasterError,
    history::History,
    import::{import_directory_for_region, prepare_registry},
    manifest::{Entry, Manifest},
    published::{content_hash, PublishedManifest},
    retention::prune,
    rijndael::Rijndael256,
    snapshot::ImportReceipt,
    store::WriterLock,
    tables::{file, Inventory},
};
use serde_json::json;
use sirius_core::{
    digest::digest,
    region::{Platform, Region},
    scope::Scope,
};
use std::path::{Path, PathBuf};

pub fn master_fixture() -> (Manifest, MasterDecoder, &'static [u8]) {
    let manifest = Manifest {
        version: "fixture-v1".into(),
        release_version: None,
        files: vec![Entry {
            name: "MasterFixture.bin".into(),
            size: 160,
            hash: "2ab094c0a35d383567fc5582498aae73593d341b0ccb304826d07850c0498def".into(),
        }],
    };
    let decoder = MasterDecoder::new(
        &std::array::from_fn(|i| i as u8),
        std::array::from_fn(|i| (i + 32) as u8),
    );
    (
        manifest,
        decoder,
        include_bytes!("../../../tests/fixtures/master-synthetic.bin"),
    )
}

pub fn remote_master_manifest() -> Vec<u8> {
    let (mut manifest, _, _) = master_fixture();
    manifest.version = "master-fixture".into();
    manifest.release_version = Some("1.3.0.300".into());
    serde_json::to_vec(&manifest).unwrap()
}

/// Imports the encrypted directory as one of JP, the region of [`registry_scope`].
pub fn import_directory(
    input: &Path,
    output: &Path,
    decoder: &MasterDecoder,
) -> Result<ImportReceipt, MasterError> {
    import_directory_with_resource_version(input, output, decoder, None)
}
/// The same with an asset version.
pub fn import_directory_with_resource_version(
    input: &Path,
    output: &Path,
    decoder: &MasterDecoder,
    resource_version: Option<&str>,
) -> Result<ImportReceipt, MasterError> {
    import_directory_for_region(input, output, decoder, resource_version, Region::Jp)
}

pub fn registry_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, ImportReceipt) {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    let output = root.path().join("output");
    std::fs::create_dir(&input).unwrap();
    let (manifest, decoder, data) = master_fixture();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.join("MasterFixture.bin"), data).unwrap();
    let receipt = import_directory(&input, &output, &decoder).unwrap();
    (root, input, output, receipt)
}

pub fn registry_scope() -> Scope {
    Scope {
        region: Region::Jp,
        environment: "release".into(),
        platform: Platform::Ios,
    }
}

/// The scope of the store in `tests/fixtures/contracts`.
pub fn contract_scope() -> Scope {
    Scope {
        environment: "contract".into(),
        ..registry_scope()
    }
}

/// Builds an encrypted Master file whose decrypted, gunzipped body is `body`. The first
/// plaintext block is the skipped header, so CBC can be built backwards from decryption.
pub fn encrypted_master_body(body: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(body).unwrap();
    let mut plaintext = vec![0u8; 32];
    plaintext.extend(gzip.finish().unwrap());
    let padding = 32 - plaintext.len() % 32;
    plaintext.extend(std::iter::repeat_n(padding as u8, padding));
    let cipher = Rijndael256::new(&std::array::from_fn(|i| i as u8));
    let blocks = plaintext.as_chunks::<32>().0;
    let mut ciphertext = vec![[0x5a_u8; 32]; blocks.len()];
    for i in (1..blocks.len()).rev() {
        let decrypted = cipher.decrypt_block(&ciphertext[i]);
        ciphertext[i - 1] = std::array::from_fn(|j| decrypted[j] ^ blocks[i][j]);
    }
    let mut data = vec![0u8; 32];
    data.extend(ciphertext.concat());
    data
}

/// Install a verified snapshot from plaintext tables (the owner/consumer install path).
pub fn install_plain_master(
    output: &Path,
    version: &str,
    resource_version: Option<&str>,
    tables: &[(&str, &[u8])],
) -> ImportReceipt {
    let mut tables = tables.to_vec();
    tables.sort_by_key(|(name, _)| *name);
    let source = Manifest {
        version: version.into(),
        release_version: None,
        files: tables
            .iter()
            .map(|(name, _)| Entry {
                name: format!("{name}.bin"),
                hash: digest(name.as_bytes()),
                size: 96,
            })
            .collect(),
    };
    let files: Vec<_> = tables
        .iter()
        .map(|(name, bytes)| file(format!("{name}.json"), bytes))
        .collect();
    let inventory = Inventory {
        schema_version: 1,
        version: version.into(),
        files: files.clone(),
    };
    let manifest = PublishedManifest {
        schema_version: 1,
        scope: registry_scope(),
        snapshot: "master-owner".into(),
        version: version.into(),
        resource_version: resource_version.map(Into::into),
        content_sha256: content_hash(&registry_scope(), &source, &inventory).unwrap(),
        files,
        source_manifest: source,
    };
    std::fs::create_dir_all(output).unwrap();
    let _writer = WriterLock::acquire(output).unwrap();
    let staging = tempfile::Builder::new()
        .prefix(".master-sync-")
        .tempdir_in(output)
        .unwrap();
    for (name, bytes) in &tables {
        std::fs::write(staging.path().join(format!("{name}.json")), bytes).unwrap();
    }
    prepare_registry(staging, &manifest)
        .unwrap()
        .publish(output)
        .unwrap()
}

pub fn global_scope(region: Region) -> Scope {
    Scope {
        region,
        environment: "release".into(),
        platform: Platform::Android,
    }
}

/// Import `count` more committed installations, each with a distinct Master version.
pub fn retention_imports(input: &Path, output: &Path, count: usize) -> Vec<ImportReceipt> {
    let (mut manifest, decoder, _) = master_fixture();
    (0..count)
        .map(|_| {
            manifest.version = format!("retention-{}", uuid::Uuid::new_v4().simple());
            std::fs::write(
                input.join("MasterManifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            import_directory(input, output, &decoder).unwrap()
        })
        .collect()
}

/// A chain of `total` committed installations, oldest first.
pub fn retention_chain(total: usize) -> (tempfile::TempDir, PathBuf, PathBuf, Vec<String>) {
    let (root, input, output, first) = registry_fixture();
    let mut chain = vec![first.snapshot];
    chain.extend(
        retention_imports(&input, &output, total - 1)
            .into_iter()
            .map(|r| r.snapshot),
    );
    (root, input, output, chain)
}

pub fn master_snapshot_directories(root: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("master-"))
        .collect::<Vec<_>>();
    names.sort();
    names
}

pub fn retention_prune(root: &Path, keep: usize) -> usize {
    let writer = WriterLock::acquire(root).unwrap();
    prune(&writer, root, keep).unwrap()
}

pub fn history_snapshots(history: &History) -> Vec<&str> {
    history
        .entries
        .iter()
        .map(|entry| entry.snapshot.as_str())
        .collect()
}

/// A registry fixture whose single table is replaced by a >= 64 KiB JSON array with a matching
/// tables.json index, so the served bytes cross the compression threshold.
pub fn large_registry_fixture() -> (tempfile::TempDir, PathBuf, ImportReceipt, Vec<u8>) {
    let (root, _input, output, receipt) = registry_fixture();
    let rows = (0..2000)
        .map(|i| json!({"id": i, "name": format!("fixture-row-{i}"), "value": i * 7}))
        .collect::<Vec<_>>();
    let table = serde_json::to_vec(&rows).unwrap();
    assert!(table.len() >= 64 * 1024);
    let snapshot = output.join(&receipt.snapshot);
    std::fs::write(snapshot.join("MasterFixture.json"), &table).unwrap();
    let mut index: Inventory =
        serde_json::from_slice(&std::fs::read(snapshot.join("tables.json")).unwrap()).unwrap();
    index.files = vec![file("MasterFixture.json".into(), &table)];
    std::fs::write(
        snapshot.join("tables.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    (root, output, receipt, table)
}
