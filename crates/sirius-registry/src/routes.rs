//! The routes for consumers: Master documents of the served scope, behind the token of the registry.
use crate::source::{PinnedTable, Selection, Source};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    middleware,
    response::Response,
    routing::get,
    Router,
};
use sirius_http::{bearer, error::ApiError};
use sirius_master::admission::Gate;
use sirius_master_http::{
    bundle,
    document::{self, Freshness},
    query::HistoryQuery,
};
use std::sync::Arc;

/// `tables` admits the reads of single tables. Archives stay under the gate for bundles.
pub(crate) fn router(source: Arc<Source>, tables: Gate, token: String) -> Router {
    let pinned = Router::new()
        .route("/snapshots/{snapshot}/tables/{table}/{hash}", get(table))
        .with_state((source.clone(), tables));
    Router::new()
        .route("/manifest", get(current))
        .route("/bundle", get(bundle_current))
        .route("/by-hash/{hash}/bundle", get(bundle_hash))
        .route("/by-hash/{hash}/manifest", get(by_hash))
        .route("/snapshots/{snapshot}/manifest", get(snapshot_manifest))
        .route("/history", get(history))
        .with_state(source)
        .merge(pinned)
        .route_layer(middleware::from_fn_with_state(
            Arc::<str>::from(token),
            bearer::authorize,
        ))
}

async fn manifest(
    source: &Source,
    selection: Selection,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let document = source.manifest(selection).await?;
    Ok(document::response(
        document,
        headers,
        Freshness::Revalidate,
        None,
    )?)
}
async fn current(
    State(source): State<Arc<Source>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    manifest(&source, Selection::Current, &headers).await
}
async fn by_hash(
    State(source): State<Arc<Source>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    manifest(&source, Selection::Hash(hash), &headers).await
}
async fn snapshot_manifest(
    State(source): State<Arc<Source>>,
    Path(snapshot): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    manifest(&source, Selection::Snapshot(snapshot), &headers).await
}
async fn table(
    State((source, tables)): State<(Arc<Source>, Gate)>,
    Path((snapshot, table, hash)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // Malformed requests never queue for admission.
    let table = PinnedTable::new(snapshot, table, hash)?;
    let admission = tables.admit().await?;
    let document = source.table(table, Some(admission.clone())).await?;
    Ok(document::response(
        document,
        &headers,
        Freshness::Immutable,
        Some(admission),
    )?)
}
async fn history(
    State(source): State<Arc<Source>>,
    Query(query): Query<HistoryQuery<String>>,
) -> Result<Response, ApiError> {
    let limit = query.limit(100)?;
    let page = source.history(limit, query.before).await?;
    Ok(document::history(&page)?)
}

async fn bundle_current(
    State(source): State<Arc<Source>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    bundle(source, Selection::Current, headers).await
}
async fn bundle_hash(
    State(source): State<Arc<Source>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    bundle(source, Selection::Hash(hash), headers).await
}
async fn bundle(
    source: Arc<Source>,
    selection: Selection,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let permit = sirius_master::bundle::permit()?;
    let manifest = source.manifest(selection).await?;
    let load = move |table: bundle::Table| {
        let source = source.clone();
        async move {
            let table = PinnedTable::new(table.snapshot, table.name, table.sha256)?;
            // A table that is gone by now is a 404 here, and a 503 on the API.
            Ok(source.table(table, None).await?.bytes)
        }
    };
    Ok(bundle::answer(permit, manifest, &headers, load).await?)
}
