//! Documents and pages of the history as answers.

use crate::document::{history, response, Freshness};
use axum::{
    body::to_bytes,
    http::{header::IF_NONE_MATCH, HeaderMap, HeaderValue},
    response::Response,
};
use serde::Serialize;
use sirius_core::error::AppError;
use sirius_master::{admission::Gate, published::Document};
use std::{collections::BTreeMap, time::Duration};

fn document() -> Document {
    Document {
        bytes: b"{\"a\":1}".to_vec(),
        etag: "\"abc\"".into(),
        version: "1.2.3".into(),
    }
}
fn names_the_document() -> HeaderMap {
    HeaderMap::from_iter([(IF_NONE_MATCH, HeaderValue::from_static("W/\"abc\""))])
}
/// Status, every header and the body.
async fn parts(response: Response) -> (u16, BTreeMap<String, String>, Vec<u8>) {
    let status = response.status().as_u16();
    let headers = response.headers().iter();
    let headers = headers.map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()));
    let headers = headers.collect();
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    (status, headers, bytes.to_vec())
}
fn headers(expected: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
    expected.iter().map(owned).collect()
}

#[tokio::test]
async fn a_document_names_its_tag_version_and_freshness_with_and_without_a_body() {
    for (freshness, cache_control) in [
        (Freshness::Revalidate, "private, no-cache"),
        (Freshness::Immutable, "private, max-age=31536000, immutable"),
    ] {
        let expected = headers(&[
            ("content-type", "application/json"),
            ("etag", "\"abc\""),
            ("x-master-version", "1.2.3"),
            ("cache-control", cache_control),
        ]);
        let full = response(document(), &HeaderMap::new(), freshness, None).unwrap();
        assert_eq!(
            parts(full).await,
            (200, expected.clone(), b"{\"a\":1}".to_vec())
        );
        let unchanged = response(document(), &names_the_document(), freshness, None).unwrap();
        assert_eq!(parts(unchanged).await, (304, expected, Vec::new()));
    }
}

#[tokio::test]
async fn only_an_answer_with_a_body_holds_the_admission_of_a_table() {
    let gate = Gate::new(1, Duration::from_millis(50));
    let freshness = Freshness::Immutable;
    let admission = gate.admit().await.unwrap();
    let full = response(document(), &HeaderMap::new(), freshness, Some(admission)).unwrap();
    assert_eq!(gate.available(), 0);
    assert_eq!(parts(full).await.2, document().bytes);
    assert_eq!(gate.available(), 1);

    let admission = gate.admit().await.unwrap();
    let unchanged = response(
        document(),
        &names_the_document(),
        freshness,
        Some(admission),
    )
    .unwrap();
    assert_eq!(unchanged.status(), 304);
    assert_eq!(gate.available(), 1);

    let admission = gate.admit().await.unwrap();
    let mut unusable = document();
    unusable.version = "1\n2".into();
    let refused = response(unusable, &HeaderMap::new(), freshness, Some(admission));
    assert!(matches!(refused, Err(AppError::MasterUnavailable)));
    assert_eq!(gate.available(), 1);
}

#[tokio::test]
async fn a_page_of_the_history_is_not_stored_and_keeps_its_order() {
    #[derive(Serialize)]
    struct Page {
        second: u8,
        first: u8,
    }
    let page = history(&Page {
        second: 2,
        first: 1,
    });
    let expected = headers(&[
        ("content-type", "application/json"),
        ("cache-control", "private, no-store"),
    ]);
    let body = b"{\"second\":2,\"first\":1}".to_vec();
    assert_eq!(parts(page.unwrap()).await, (200, expected, body));
    // JSON has no such keys.
    let unusable = history(&BTreeMap::from([((1, 2), 3)]));
    assert!(matches!(unusable, Err(AppError::MasterUnavailable)));
}
