//! The answer that carries a verified archive.
use axum::{body::Body, http::HeaderMap, response::Response};
use sirius_core::error::AppError;
use sirius_master::bundle::Bundle;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::OwnedSemaphorePermit,
};

struct Reader {
    file: tokio::fs::File,
    _permit: OwnedSemaphorePermit,
}
impl AsyncRead for Reader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().file).poll_read(cx, buf)
    }
}
/// The archive as a download, or 304 when `headers` name its entity tag. The body keeps the permit.
pub fn response(
    bundle: Bundle,
    headers: &HeaderMap,
    version: &str,
    content_hash: &str,
) -> Result<Response, AppError> {
    let unchanged = headers
        .get("if-none-match")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|s| {
                let s = s.trim();
                s == "*" || s.strip_prefix("W/").unwrap_or(s) == bundle.etag
            })
        });
    let mut response = Response::builder()
        .status(if unchanged { 304 } else { 200 })
        .header("content-type", "application/x-tar")
        .header("etag", &bundle.etag)
        .header("cache-control", "private, no-cache")
        .header("x-master-version", version)
        .header("x-master-content-sha256", content_hash)
        .header(
            "content-disposition",
            format!("attachment; filename=\"master-{content_hash}.tar\""),
        );
    if !unchanged {
        response = response.header("content-length", bundle.len);
    }
    let body = if unchanged {
        Body::empty()
    } else {
        let reader = Reader {
            file: tokio::fs::File::from_std(bundle.file),
            _permit: bundle.permit,
        };
        Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
            reader,
            64 * 1024,
        ))
    };
    response.body(body).map_err(|_| AppError::MasterUnavailable)
}
