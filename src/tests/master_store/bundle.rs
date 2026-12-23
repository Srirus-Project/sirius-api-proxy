//! Verified snapshot archives.

use crate::tests::support::{
    master_fixture, registry_fixture, registry_scope, unpack_master_bundle, BUNDLE_TEST_LOCK,
};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn master_bundle_rejects_verified_bytes_that_are_not_json() {
    use crate::{error::AppError, master_registry as registry};
    let (_root, _input, output, _receipt) = registry_fixture();
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let permit = || {
        std::sync::Arc::new(tokio::sync::Semaphore::new(1))
            .try_acquire_owned()
            .unwrap()
    };
    let bundle = |manifest: registry::PublishedManifest, bytes: Vec<u8>| {
        crate::master_bundle::build(
            manifest,
            move |_| std::future::ready(Ok::<_, AppError>(bytes.clone())),
            permit(),
        )
    };
    let valid = include_bytes!("../../../tests/fixtures/master-synthetic.json").to_vec();
    assert!(bundle(manifest.clone(), valid).await.is_ok());
    // Size and digest match the (re-hashed) manifest, but the bytes are not JSON.
    let invalid = b"{\"items\":\"\xff\"}".to_vec();
    let mut forged = manifest;
    forged.files = vec![registry::file("MasterFixture.json".into(), &invalid)];
    forged.content_sha256 = registry::content_hash(
        &forged.scope,
        &forged.source_manifest,
        &registry::Inventory {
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

#[tokio::test]
async fn master_bundle_pins_verifies_limits_admission_and_cleans_cancellation() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    use crate::{master_bundle as bundle, master_registry as registry};
    use axum::body::to_bytes;
    let (_root, input, source, _) = registry_fixture();
    let doc = registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: registry::PublishedManifest = serde_json::from_slice(&doc.bytes).unwrap();
    let original = manifest.snapshot.clone();
    std::fs::write(
        source.join(&original).join("unlisted.json"),
        b"{\"private\":true}",
    )
    .unwrap();
    let (mut newer, decoder, _) = master_fixture();
    newer.version = "during-bundle".into();
    let decoder = Arc::new(decoder);
    let archive = bundle::build(
        manifest.clone(),
        |file| {
            let root = source.clone();
            let input = input.clone();
            let id = original.clone();
            let newer = newer.clone();
            let decoder = decoder.clone();
            async move {
                std::fs::write(
                    input.join("MasterManifest.json"),
                    serde_json::to_vec(&newer).unwrap(),
                )
                .unwrap();
                crate::master::import_directory(&input, &root, &decoder).unwrap();
                registry::table(
                    &root,
                    crate::region::Region::Jp,
                    &id,
                    file.name.strip_suffix(".json").unwrap(),
                    &file.sha256,
                )
                .map(|d| d.bytes)
                .map_err(|_| crate::error::AppError::MasterUnavailable)
            }
        },
        bundle::permit().unwrap(),
    )
    .await
    .unwrap();
    assert_ne!(registry::current_snapshot(&source).unwrap(), original);
    let response = archive
        .response(
            Default::default(),
            &manifest.version,
            &manifest.content_sha256,
        )
        .unwrap();
    let length = response.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    // Admission spans both construction and the response body lifetime.
    let second = bundle::permit().unwrap();
    assert!(bundle::permit().is_err());
    drop(second);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(bytes.len(), length);
    assert_eq!(etag, format!("\"{}\"", registry::digest(&bytes)));
    let files = unpack_master_bundle(&bytes);
    assert_eq!(files.len(), 2);
    assert_eq!(
        files["tables/MasterFixture.json"],
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    let packed: registry::PublishedManifest =
        serde_json::from_slice(&files["metadata/manifest.json"]).unwrap();
    assert_eq!(packed.snapshot, original);
    assert!(bundle::build(
        manifest.clone(),
        |_| async { Ok(b"{}".to_vec()) },
        bundle::permit().unwrap()
    )
    .await
    .is_err());
    let task = tokio::spawn(bundle::build(
        manifest.clone(),
        |_| async { std::future::pending().await },
        bundle::permit().unwrap(),
    ));
    tokio::task::yield_now().await;
    task.abort();
    let _ = task.await;
    // A canceled blocking write may finish briefly, but must release its anonymous file/permit.
    let both = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(first) = bundle::permit() {
                if let Ok(second) = bundle::permit() {
                    break (first, second);
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(both);
}
