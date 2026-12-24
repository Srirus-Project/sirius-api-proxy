//! Values of `If-None-Match`.

use crate::conditional::not_modified;
use axum::http::{header::IF_NONE_MATCH, HeaderMap, HeaderValue};

const ETAG: &str = "\"abc\"";

fn matches(values: &[&[u8]]) -> bool {
    let mut headers = HeaderMap::new();
    for value in values {
        headers.append(IF_NONE_MATCH, HeaderValue::from_bytes(value).unwrap());
    }
    not_modified(&headers, ETAG)
}

#[test]
fn if_none_match_accepts_strong_weak_and_listed_tags() {
    let accepted: [&[&[u8]]; 9] = [
        &[b"\"abc\""],
        &[b" \"abc\" "],
        &[b"W/\"abc\""],
        &[b"\"x\", \"abc\""],
        &[b"\"x\",W/\"abc\",\"y\""],
        &[b"*"],
        &[b"\"x\", *"],
        &[b"\"abc\"", b"\"x\""],
        &[b"\"abc\",\"abc\""],
    ];
    for values in accepted {
        assert!(matches(values), "{values:?}");
    }
    let refused: [&[&[u8]]; 10] = [
        &[],
        &[b""],
        &[b"\"x\""],
        &[b"abc"],
        &[b"\"ABC\""],
        &[b"\"abcd\""],
        &[b"w/\"abc\""],
        &[b"\"*\""],
        &[b"\"abc\", \xff"],
        // Only the first header counts.
        &[b"\"x\"", b"\"abc\""],
    ];
    for values in refused {
        assert!(!matches(values), "{values:?}");
    }
}
