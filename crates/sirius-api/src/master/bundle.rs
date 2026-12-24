//! All tables of an installed snapshot in one answer.
use crate::state::MasterFiles;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
    routing::get,
    Router,
};
use sirius_core::{digest::hash_valid, error::AppError};
use sirius_http::error::ApiError;
use sirius_master::{bundle::permit, history::manifest_by_hash, published};
use sirius_master_http::{
    bundle::{self, Table},
    store,
};
use std::sync::Arc;

pub(super) fn routes(files: Arc<MasterFiles>) -> Router {
    Router::new()
        .route("/master-data/bundle", get(current))
        .route("/master-data/by-hash/{hash}/bundle", get(by_hash))
        .with_state(files)
}

async fn current(
    State(files): State<Arc<MasterFiles>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    answer(&files, None, headers).await
}
async fn by_hash(
    State(files): State<Arc<MasterFiles>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !hash_valid(&hash) {
        return Err(AppError::InvalidRequest.into());
    }
    answer(&files, Some(hash), headers).await
}
async fn answer(
    files: &MasterFiles,
    hash: Option<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let permit = permit()?;
    let root = files.directory()?.to_owned();
    let scope = files.scope.clone();
    let region = scope.region;
    let source = root.clone();
    let manifest = store::read(None, move || match hash {
        Some(hash) => manifest_by_hash(&source, scope, &hash),
        None => published::manifest(&source, None, scope),
    })
    .await?;
    let load = move |table: Table| {
        let root = root.clone();
        async move {
            let read = move || {
                published::table(&root, region, &table.snapshot, &table.name, &table.sha256)
            };
            // The manifest names the table, so a missing one is a fault of the store and no 404. The
            // registry answers 404.
            match store::read(None, read).await {
                Ok(document) => Ok(document.bytes),
                Err(_) => Err(AppError::MasterUnavailable),
            }
        }
    };
    Ok(bundle::answer(permit, manifest, &headers, load).await?)
}
