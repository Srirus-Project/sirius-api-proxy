//! Conditional requests.
use axum::http::{header::IF_NONE_MATCH, HeaderMap};

/// Whether `If-None-Match` holds `etag` or `*`. Weak tags match as well, because a compressed answer
/// carries the tag of its document as a weak one.
pub(crate) fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    let tags = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok());
    tags.is_some_and(|tags| {
        tags.split(',').any(|tag| {
            let tag = tag.trim();
            tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag
        })
    })
}
