//! Documents and pages of the history as JSON answers.
use crate::{admission_body, conditional::not_modified};
use axum::{body::Body, http::HeaderMap, response::Response};
use serde::Serialize;
use sirius_core::error::AppError;
use sirius_master::{admission::Admission, published::Document};

/// Whether a client may use a document again without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// The path can lead to another document later.
    Revalidate,
    /// The path names the content of the document.
    Immutable,
}
impl Freshness {
    fn cache_control(self) -> &'static str {
        match self {
            Self::Revalidate => "private, no-cache",
            Self::Immutable => "private, max-age=31536000, immutable",
        }
    }
}

/// The document, or 304 when `headers` name its entity tag. The caller has verified the document
/// before, so that a damaged one never answers 304. `admission` is the permit under which a table
/// was read; a 200 holds it until its body is sent.
pub fn response(
    document: Document,
    headers: &HeaderMap,
    freshness: Freshness,
    admission: Option<Admission>,
) -> Result<Response, AppError> {
    let unchanged = not_modified(headers, &document.etag);
    let response = Response::builder()
        .status(if unchanged { 304 } else { 200 })
        .header("content-type", "application/json")
        .header("etag", document.etag)
        .header("x-master-version", document.version)
        .header("cache-control", freshness.cache_control())
        .body(if unchanged {
            Body::empty()
        } else {
            Body::from(document.bytes)
        })
        .map_err(|_| AppError::MasterUnavailable)?;
    Ok(match admission {
        Some(admission) => admission_body::attach(admission, response),
        None => response,
    })
}

/// One page of the history in the envelope of the caller. It has no entity tag and must not be
/// stored, because every publication changes it.
pub fn history(page: &impl Serialize) -> Result<Response, AppError> {
    let bytes = serde_json::to_vec(page).map_err(|_| AppError::MasterUnavailable)?;
    Response::builder()
        .header("content-type", "application/json")
        .header("cache-control", "private, no-store")
        .body(Body::from(bytes))
        .map_err(|_| AppError::MasterUnavailable)
}
