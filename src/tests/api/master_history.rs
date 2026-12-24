//! Installation history and pruned snapshots.

use crate::{
    api,
    tests::support::{
        api_region, body, config, fixture, master_fixture, registry_fixture, registry_scope,
        retention_chain, retention_prune,
    },
};
use hyper::Request;
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn master_publication_history_http_is_authorized_bounded_and_local() {
    let (_root, _input, output, first) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output);
    let app = api::router(api_region(&game, cfg), "api".into(), "internal".into());
    for (query, token, expected) in [
        ("", "wrong", 401),
        ("?limit=0", "api", 400),
        ("?limit=101", "api", 400),
        ("?unknown=1", "api", 400),
        ("?limit=1", "api", 200),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/master-data/history{query}"))
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
        if expected == 200 {
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["head"], first.snapshot);
            assert_eq!(value["entries"][0]["snapshot"], first.snapshot);
            assert_eq!(value["scope"]["region"], "jp");
        }
    }
    assert!(game.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_history_pages_follow_commits_across_new_publications_and_reject_orphans() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second = master::import_directory(&input, &output, &decoder).unwrap();
    let orphan = master::import_directory(&input, &output, &decoder).unwrap();
    std::fs::write(output.join("CURRENT"), &second.snapshot).unwrap();
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(api_region(&f, cfg), "api".into(), "internal".into());
    let get = |query: &str, token: &str| {
        Request::get(format!("/api/v1/master-data/history?{query}"))
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get("limit=1", "internal"))
            .await
            .unwrap()
            .status(),
        401
    );
    let response = app.clone().oneshot(get("limit=1", "api")).await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("no-store"));
    let page = body(response).await;
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    assert_eq!(page["entries"][0]["snapshot"], second.snapshot);
    assert_eq!(page["next_before"], second.snapshot);
    assert_eq!(page["has_more"], true);
    let third = master::import_directory(&input, &output, &decoder).unwrap();
    let query = format!("limit=1&before={}", second.snapshot);
    for _ in 0..2 {
        let response = app.clone().oneshot(get(&query, "api")).await.unwrap();
        assert_eq!(response.status(), 200);
        let page = body(response).await;
        assert_eq!(page["head"], third.snapshot);
        assert_eq!(page["entries"].as_array().unwrap().len(), 1);
        assert_eq!(page["entries"][0]["snapshot"], first.snapshot);
        assert_eq!(page["has_more"], false);
        assert!(page["next_before"].is_null());
    }
    let page = registry::history_page(&output, registry_scope(), 1, Some(&first.snapshot)).unwrap();
    assert!(page.entries.is_empty() && !page.has_more && page.next_before.is_none());
    for cursor in [&orphan.snapshot, "master-missing"] {
        assert_eq!(
            app.clone()
                .oneshot(get(&format!("before={cursor}"), "api"))
                .await
                .unwrap()
                .status(),
            404
        );
    }
    for query in [
        "before=",
        "before=..%2Fmaster-x",
        "limit=0",
        "limit=101",
        "unknown=1",
    ] {
        assert_eq!(
            app.clone()
                .oneshot(get(query, "api"))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert!(!registry::valid_history_cursor(&format!(
        "master-{}",
        "a".repeat(129)
    )));
    // Legacy boundaries cannot be crossed by a cursor naming an existing directory.
    std::fs::remove_file(output.join(&second.snapshot).join("publication.json")).unwrap();
    let page =
        registry::history_page(&output, registry_scope(), 1, Some(&second.snapshot)).unwrap();
    assert!(page.entries.is_empty() && page.legacy_boundary && !page.has_more);
    assert!(matches!(
        registry::history_page(&output, registry_scope(), 1, Some(&first.snapshot)),
        Err(master::MasterError::NotFound)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retention_history_pages_stop_at_boundary() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(6);
    assert_eq!(retention_prune(&output, 3), 3);
    let mut before = None::<String>;
    let mut seen = Vec::new();
    loop {
        let page = registry::history_page(&output, registry_scope(), 1, before.as_deref()).unwrap();
        seen.extend(page.entries.iter().map(|e| e.snapshot.clone()));
        match page.next_before {
            Some(next) => {
                assert!(page.has_more && !page.retention_boundary);
                before = Some(next);
            }
            None => {
                assert!(!page.has_more && page.retention_boundary);
                break;
            }
        }
    }
    assert_eq!(seen, [&chain[5], &chain[4], &chain[3]].map(String::clone));
    let last = registry::history_page(&output, registry_scope(), 1, Some(&chain[3])).unwrap();
    assert!(last.entries.is_empty() && !last.has_more && last.next_before.is_none());
    assert!(last.retention_boundary);
    assert!(matches!(
        registry::history_page(&output, registry_scope(), 1, Some(&chain[1])),
        Err(MasterError::NotFound)
    ));
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(api_region(&f, cfg), "api".into(), "internal".into());
    let get = |query: String| {
        Request::get(format!("/api/v1/master-data/history{query}"))
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(get(format!("?before={}", chain[1])))
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    let response = app.clone().oneshot(get(String::new())).await.unwrap();
    assert_eq!(response.status(), 200);
    let page = body(response).await;
    assert_eq!(page["retention_boundary"], true);
    assert_eq!(page["entries"].as_array().unwrap().len(), 3);
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retention_by_hash_and_pinned_reads_return_404_for_pruned_content() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(4);
    let before = registry::history(&output, registry_scope(), 100).unwrap();
    let hash_of = |snapshot: &str| {
        before
            .entries
            .iter()
            .find(|e| e.snapshot == snapshot)
            .unwrap()
            .content_sha256
            .clone()
    };
    let (kept, pruned) = (chain[2].clone(), chain[1].clone());
    let (kept_hash, pruned_hash) = (hash_of(&kept), hash_of(&pruned));
    let table_sha = registry::digest(include_bytes!(
        "../../../tests/fixtures/master-synthetic.json"
    ));
    assert_eq!(retention_prune(&output, 2), 2);
    assert!(matches!(
        registry::manifest_by_hash(&output, registry_scope(), &pruned_hash),
        Err(MasterError::NotFound)
    ));
    assert!(registry::manifest_by_hash(&output, registry_scope(), &kept_hash).is_ok());
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let app = api::router(api_region(&f, cfg), "api".into(), "internal".into());
    for (path, expected) in [
        (format!("by-hash/{pruned_hash}/manifest"), 404),
        (format!("by-hash/{kept_hash}/manifest"), 200),
        (format!("by-hash/{pruned_hash}/bundle"), 404),
        (format!("by-hash/{kept_hash}/bundle"), 200),
        (format!("snapshots/{pruned}/manifest"), 404),
        (format!("snapshots/{kept}/manifest"), 200),
        (
            format!("snapshots/{pruned}/tables/MasterFixture/{table_sha}"),
            404,
        ),
        (
            format!("snapshots/{kept}/tables/MasterFixture/{table_sha}"),
            200,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/master-data/{path}"))
                    .header("authorization", "Bearer api")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected, "{path}");
    }
    assert!(f.received.lock().unwrap().is_empty());
}
