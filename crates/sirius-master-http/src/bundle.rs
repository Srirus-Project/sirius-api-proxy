//! The answer that carries a verified archive.
use crate::conditional::not_modified;
use axum::{body::Body, http::HeaderMap, response::Response};
use sirius_core::error::AppError;
use sirius_master::{
    bundle::{build, Bundle},
    published::{Document, PublishedManifest},
};
use std::{
    future::Future,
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
/// One table of an archive. It must be read from this snapshot, never from CURRENT.
pub struct Table {
    pub snapshot: String,
    pub name: String,
    pub sha256: String,
}
/// Packs `manifest` with every table that it names, and answers with the archive or with 304 when
/// `headers` name its entity tag. Errors of `load` are passed on unchanged. The caller takes `permit`
/// before it reads the manifest.
pub async fn answer<F, Fut>(
    permit: OwnedSemaphorePermit,
    manifest: Document,
    headers: &HeaderMap,
    mut load: F,
) -> Result<Response, AppError>
where
    F: FnMut(Table) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, AppError>>,
{
    let manifest: PublishedManifest =
        serde_json::from_slice(&manifest.bytes).map_err(|_| AppError::MasterUnavailable)?;
    let snapshot = manifest.snapshot.clone();
    let version = manifest.version.clone();
    let content_hash = manifest.content_sha256.clone();
    let bundle = build(
        manifest,
        |file| {
            let table = file.name.strip_suffix(".json").map(|name| Table {
                snapshot: snapshot.clone(),
                name: name.to_owned(),
                sha256: file.sha256,
            });
            let bytes = table.map(&mut load);
            async move { bytes.ok_or(AppError::MasterUnavailable)?.await }
        },
        permit,
    )
    .await?;
    response(bundle, headers, &version, &content_hash)
}
/// The archive as a download, or 304 when `headers` name its entity tag. The body keeps the permit.
pub(crate) fn response(
    bundle: Bundle,
    headers: &HeaderMap,
    version: &str,
    content_hash: &str,
) -> Result<Response, AppError> {
    let unchanged = not_modified(headers, &bundle.etag);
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
