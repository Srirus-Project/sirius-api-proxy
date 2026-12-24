//! Documents of the installed snapshots.
use crate::state::MasterFiles;
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
    routing::get,
    Router,
};
use sirius_core::{digest::hash_valid, error::AppError};
use sirius_http::error::ApiError;
use sirius_master::{
    error::MasterError,
    history::{history_page, manifest_by_hash, valid_history_cursor},
    published::{self, Document},
    store::read_current_in,
};
use sirius_master_http::{
    document::{self, Freshness},
    query::HistoryQuery,
    store,
};
use std::sync::Arc;

pub(super) fn routes(files: Arc<MasterFiles>) -> Router {
    Router::new()
        .route("/master-data", get(status))
        .route("/master-data/tables/{table}", get(table))
        .route("/master-data/manifest", get(manifest))
        .route("/master-data/by-hash/{hash}/manifest", get(by_hash))
        .route("/master-data/history", get(history))
        .route(
            "/master-data/snapshots/{snapshot}/manifest",
            get(snapshot_manifest),
        )
        .route(
            "/master-data/snapshots/{snapshot}/tables/{table}/{hash}",
            get(snapshot_table),
        )
        .with_state(files)
}

/// CURRENT-relative reads revalidate with a content ETag. Integrity, region and table
/// checks all run before the conditional match, so corruption answers 503, never 304.
/// Table reads (not the status document) pass the table read admission first.
async fn current(
    files: &MasterFiles,
    table: Option<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let directory = files.directory()?.to_owned();
    let region = files.scope.region;
    let admission = match table {
        Some(_) => Some(files.tables.admit().await?),
        None => None,
    };
    let current = store::read(admission.clone(), move || {
        read_current_in(&directory, table.as_deref(), region)
    })
    .await?;
    let document = Document {
        etag: format!("\"{}\"", current.sha256),
        version: current.version,
        bytes: current.bytes,
    };
    Ok(document::response(
        document,
        &headers,
        Freshness::Revalidate,
        admission,
    )?)
}
async fn status(
    State(files): State<Arc<MasterFiles>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    current(&files, None, headers).await
}
async fn table(
    State(files): State<Arc<MasterFiles>>,
    Path(table): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    current(&files, Some(table), headers).await
}

/// A document of `snapshot`, or of the current one: a table with its hash, or else the manifest.
async fn of_snapshot(
    files: &MasterFiles,
    snapshot: Option<String>,
    table: Option<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let root = files.directory()?.to_owned();
    let scope = files.scope.clone();
    let (freshness, admission) = match table {
        Some(_) => (Freshness::Immutable, Some(files.tables.admit().await?)),
        None => (Freshness::Revalidate, None),
    };
    let document = store::read(admission.clone(), move || match table {
        Some((table, hash)) => published::table(
            &root,
            scope.region,
            snapshot.as_deref().ok_or(MasterError::Format)?,
            &table,
            &hash,
        ),
        None => published::manifest(&root, snapshot.as_deref(), scope),
    })
    .await?;
    Ok(document::response(
        document, &headers, freshness, admission,
    )?)
}
async fn manifest(
    State(files): State<Arc<MasterFiles>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    of_snapshot(&files, None, None, headers).await
}
async fn snapshot_manifest(
    State(files): State<Arc<MasterFiles>>,
    Path(snapshot): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    of_snapshot(&files, Some(snapshot), None, headers).await
}
async fn snapshot_table(
    State(files): State<Arc<MasterFiles>>,
    Path((snapshot, table, hash)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    of_snapshot(&files, Some(snapshot), Some((table, hash)), headers).await
}

async fn history(
    State(files): State<Arc<MasterFiles>>,
    Query(query): Query<HistoryQuery<String>>,
) -> Result<Response, ApiError> {
    let limit = query.limit(100)?;
    let before = query.before;
    if before.as_deref().is_some_and(|v| !valid_history_cursor(v)) {
        return Err(AppError::InvalidRequest.into());
    }
    let root = files.directory()?.to_owned();
    let scope = files.scope.clone();
    let page = store::read(None, move || {
        history_page(&root, scope, limit, before.as_deref())
    })
    .await?;
    Ok(document::history(&page)?)
}
async fn by_hash(
    State(files): State<Arc<MasterFiles>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !hash_valid(&hash) {
        return Err(AppError::InvalidRequest.into());
    }
    let root = files.directory()?.to_owned();
    let scope = files.scope.clone();
    let document = store::read(None, move || manifest_by_hash(&root, scope, &hash)).await?;
    Ok(document::response(
        document,
        &headers,
        Freshness::Revalidate,
        None,
    )?)
}
