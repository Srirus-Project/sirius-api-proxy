//! Snapshot archives without their HTTP form.

use crate::{
    bundle::build,
    fixtures::{registry_fixture, registry_scope},
    published::{content_hash, manifest, PublishedManifest},
    tables::{file, Inventory},
};
use sirius_core::error::AppError;
use std::sync::Arc;
use tokio::sync::Semaphore;

#[tokio::test]
async fn master_bundle_rejects_verified_bytes_that_are_not_json() {
    let (_root, _input, output, _receipt) = registry_fixture();
    let manifest: PublishedManifest =
        serde_json::from_slice(&manifest(&output, None, registry_scope()).unwrap().bytes).unwrap();
    let permit = || Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let bundle = |manifest: PublishedManifest, bytes: Vec<u8>| {
        build(
            manifest,
            move |_| std::future::ready(Ok::<_, AppError>(bytes.clone())),
            permit(),
        )
    };
    let valid = include_bytes!("../../../../tests/fixtures/master-synthetic.json").to_vec();
    assert!(bundle(manifest.clone(), valid).await.is_ok());
    // Size and digest match the (re-hashed) manifest, but the bytes are not JSON.
    let invalid = b"{\"items\":\"\xff\"}".to_vec();
    let mut forged = manifest;
    forged.files = vec![file("MasterFixture.json".into(), &invalid)];
    forged.content_sha256 = content_hash(
        &forged.scope,
        &forged.source_manifest,
        &Inventory {
            schema_version: 1,
            version: forged.version.clone(),
            files: forged.files.clone(),
        },
    )
    .unwrap();
    assert!(matches!(
        bundle(forged, invalid).await,
        Err(AppError::MasterUnavailable)
    ));
}
