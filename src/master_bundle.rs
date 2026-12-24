//! Old path of the snapshot archives. They are built in `sirius-master` and answered in
//! `sirius-master-http`.
use crate::{error::AppError, master_registry as registry};
use axum::{http::HeaderMap, response::Response};
pub(crate) use sirius_master::bundle::permit;
use std::future::Future;
use tokio::sync::OwnedSemaphorePermit;

pub(crate) struct Bundle(sirius_master::bundle::Bundle);
pub(crate) async fn build<F, Fut>(
    manifest: registry::PublishedManifest,
    load: F,
    permit: OwnedSemaphorePermit,
) -> Result<Bundle, AppError>
where
    F: FnMut(registry::File) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, AppError>>,
{
    let bundle = sirius_master::bundle::build(manifest, load, permit).await?;
    Ok(Bundle(bundle))
}
impl Bundle {
    pub(crate) fn response(
        self,
        headers: HeaderMap,
        version: &str,
        content_hash: &str,
    ) -> Result<Response, AppError> {
        sirius_master_http::bundle::response(self.0, &headers, version, content_hash)
    }
}
