//! Documents that are published to the database.
use crate::state::MasterDatabase;
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
    routing::get,
    Router,
};
use sirius_core::{digest::hash_valid, error::AppError, names::safe_component};
use sirius_http::error::ApiError;
use sirius_master_http::{
    document::{self, Freshness},
    errors,
    query::HistoryQuery,
};
use std::sync::Arc;

pub(super) fn routes(database: Arc<MasterDatabase>) -> Router {
    Router::new()
        .route("/master-data/database/manifest", get(manifest))
        .route(
            "/master-data/database/by-hash/{hash}/manifest",
            get(manifest_by_hash),
        )
        .route(
            "/master-data/database/by-hash/{hash}/tables/{table}",
            get(table),
        )
        .route("/master-data/database/history", get(history))
        .with_state(database)
}

async fn answer(
    database: &MasterDatabase,
    hash: Option<String>,
    table: Option<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if hash.as_deref().is_some_and(|h| !hash_valid(h))
        || table.as_deref().is_some_and(|t| !safe_component(t))
    {
        return Err(AppError::InvalidRequest.into());
    }
    let reader = database.reader()?;
    // The admission wait precedes the read deadline: worst case is both budgets in turn.
    // Manifests contain the first local snapshot UUID for retained content. Retention
    // may permit later re-publication with another UUID, so only exact tables are immutable.
    let (freshness, admission) = match table {
        Some(_) => (Freshness::Immutable, Some(database.tables.admit().await?)),
        None => (Freshness::Revalidate, None),
    };
    let document = reader
        .document(&database.scope, hash.as_deref(), table.as_deref())
        .await
        .map_err(errors::database)?;
    Ok(document::response(
        document, &headers, freshness, admission,
    )?)
}
async fn manifest(
    State(database): State<Arc<MasterDatabase>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    answer(&database, None, None, headers).await
}
async fn manifest_by_hash(
    State(database): State<Arc<MasterDatabase>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    answer(&database, Some(hash), None, headers).await
}
async fn table(
    State(database): State<Arc<MasterDatabase>>,
    Path((hash, table)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    answer(&database, Some(hash), Some(table), headers).await
}
async fn history(
    State(database): State<Arc<MasterDatabase>>,
    Query(query): Query<HistoryQuery<i64>>,
) -> Result<Response, ApiError> {
    let limit = query.limit(200)?;
    if query.before.is_some_and(|n| n <= 0) {
        return Err(AppError::InvalidRequest.into());
    }
    let reader = database.reader()?;
    let page = reader
        .history(&database.scope, limit, query.before)
        .await
        .map_err(errors::database)?;
    Ok(document::history(&page)?)
}
