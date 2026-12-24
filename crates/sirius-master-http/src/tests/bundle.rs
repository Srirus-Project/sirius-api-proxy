//! Snapshot archives as downloads.

use crate::bundle::{answer, response, Table};
use axum::{
    body::to_bytes,
    http::{header::IF_NONE_MATCH, HeaderMap},
};
use sirius_core::{digest::digest, error::AppError, region::Region};
use sirius_master::{
    bundle,
    fixtures::{master_fixture, registry_fixture, registry_scope},
    import::import_directory,
    published::{self, PublishedManifest},
    store::current_snapshot,
};
use sirius_testkit::{http::unpack_master_bundle, locks::BUNDLE_TEST_LOCK};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

fn read(root: &Path, table: &Table) -> Result<Vec<u8>, AppError> {
    published::table(
        root,
        Region::Jp,
        &table.snapshot,
        &table.name,
        &table.sha256,
    )
    .map(|document| document.bytes)
    .map_err(|_| AppError::MasterUnavailable)
}

#[tokio::test]
async fn an_archive_asks_for_the_tables_of_its_manifest_and_revalidates() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    let (_root, _input, source, receipt) = registry_fixture();
    let manifest = || published::manifest(&source, None, registry_scope()).unwrap();
    let expected: PublishedManifest = serde_json::from_slice(&manifest().bytes).unwrap();
    let asked = Mutex::new(Vec::new());
    let load = |table: Table| {
        let bytes = read(&source, &table);
        asked.lock().unwrap().push(table);
        async move { bytes }
    };
    let permit = bundle::permit().unwrap();
    let full = answer(permit, manifest(), &HeaderMap::new(), load)
        .await
        .unwrap();
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].snapshot, receipt.snapshot);
        assert_eq!(asked[0].name, "MasterFixture");
        assert_eq!(asked[0].sha256, expected.files[0].sha256);
    }
    assert_eq!(full.status(), 200);
    let headers = full.headers().clone();
    assert_eq!(headers["content-type"], "application/x-tar");
    assert_eq!(headers["cache-control"], "private, no-cache");
    assert_eq!(headers["x-master-version"], expected.version);
    assert_eq!(headers["x-master-content-sha256"], expected.content_sha256);
    assert_eq!(
        headers["content-disposition"],
        format!(
            "attachment; filename=\"master-{}.tar\"",
            expected.content_sha256
        )
    );
    let bytes = to_bytes(full.into_body(), 1024 * 1024).await.unwrap();
    let files = unpack_master_bundle(&bytes);
    assert_eq!(
        digest(&files["tables/MasterFixture.json"]),
        asked.lock().unwrap()[0].sha256
    );

    let known = HeaderMap::from_iter([(IF_NONE_MATCH, headers["etag"].clone())]);
    let permit = bundle::permit().unwrap();
    let unchanged = answer(permit, manifest(), &known, load).await.unwrap();
    assert_eq!(unchanged.status(), 304);
    assert_eq!(unchanged.headers()["etag"], headers["etag"]);
    assert!(unchanged.headers().get("content-length").is_none());
    // Both permits are free again although this answer still exists.
    let _both = (bundle::permit().unwrap(), bundle::permit().unwrap());
    assert!(to_bytes(unchanged.into_body(), 1).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_archive_passes_on_the_error_of_a_read() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    let (_root, _input, source, _) = registry_fixture();
    let mut manifest = published::manifest(&source, None, registry_scope()).unwrap();
    let headers = HeaderMap::new();
    let gone = |_: Table| async { Err(AppError::NotFound) };
    let permit = bundle::permit().unwrap();
    let missing = published::manifest(&source, None, registry_scope()).unwrap();
    let missing = answer(permit, missing, &headers, gone).await;
    assert!(matches!(missing, Err(AppError::NotFound)));
    manifest.bytes.truncate(10);
    let permit = bundle::permit().unwrap();
    let damaged = answer(permit, manifest, &headers, gone).await;
    assert!(matches!(damaged, Err(AppError::MasterUnavailable)));
    let _both = (bundle::permit().unwrap(), bundle::permit().unwrap());
}

#[tokio::test]
async fn master_bundle_pins_verifies_limits_admission_and_cleans_cancellation() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    let (_root, input, source, _) = registry_fixture();
    let doc = published::manifest(&source, None, registry_scope()).unwrap();
    let manifest: PublishedManifest = serde_json::from_slice(&doc.bytes).unwrap();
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
                import_directory(&input, &root, &decoder).unwrap();
                published::table(
                    &root,
                    Region::Jp,
                    &id,
                    file.name.strip_suffix(".json").unwrap(),
                    &file.sha256,
                )
                .map(|d| d.bytes)
                .map_err(|_| AppError::MasterUnavailable)
            }
        },
        bundle::permit().unwrap(),
    )
    .await
    .unwrap();
    assert_ne!(current_snapshot(&source).unwrap(), original);
    let response = response(
        archive,
        &Default::default(),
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
    assert_eq!(etag, format!("\"{}\"", digest(&bytes)));
    let files = unpack_master_bundle(&bytes);
    assert_eq!(files.len(), 2);
    assert_eq!(
        files["tables/MasterFixture.json"],
        include_bytes!("../../../../tests/fixtures/master-synthetic.json")
    );
    let packed: PublishedManifest =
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
