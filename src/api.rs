use crate::{
    error::{ApiError, AppError},
    peer::Operation,
    region_runtime::RegionRuntime,
};
use axum::{
    extract::{Path, Query, Request, State},
    http::HeaderMap,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sirius_core::{
    digest::hash_valid,
    family::Family,
    names::safe_component,
    region::Region,
    rpc::{PLAYER_DATA, WHOAMI},
};
use sirius_http::compression;
use sirius_master::{
    error::MasterError,
    history::{history_page, manifest_by_hash, valid_history_cursor},
    published::{self, Document},
    store::read_current_in,
};
use sirius_master_http::{
    bundle,
    document::{self, Freshness},
    errors,
    query::HistoryQuery,
    store,
};
use std::sync::Arc;

pub(crate) use sirius_http::bearer::authorize;

/// Public API routes accept the static bearer or, when `client_auth` is configured, exactly
/// one per-client token. Presenting both, duplicates, or a user token on a profile without
/// client authorization is rejected. Internal routes never accept user tokens.
async fn authorize_api(
    State((token, region)): State<(Arc<str>, Arc<RegionRuntime>)>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let users = headers.get_all(crate::client_auth::HEADER).iter().count();
    if users == 0 {
        return authorize(State(token), request, next).await;
    }
    let auth = region.client_auth().ok_or(AppError::Unauthorized)?;
    if users != 1 || headers.contains_key("authorization") {
        return Err(AppError::Unauthorized.into());
    }
    let value = headers
        .get(crate::client_auth::HEADER)
        .and_then(|h| h.to_str().ok())
        .ok_or(AppError::Unauthorized)?;
    auth.authorize(value).await?;
    Ok(next.run(request).await)
}
/// The routes of a deployment with one region.
#[cfg(test)]
pub(crate) fn router(
    region: Arc<RegionRuntime>,
    api_token: String,
    internal_token: String,
) -> Router {
    let health = sirius_http::health::router("sirius-api-proxy", crate::config::VERSION);
    health.merge(router_at(
        region,
        api_token,
        internal_token,
        "/api/v1",
        "/internal/v1",
        None,
    ))
}

pub fn router_at(
    region: Arc<RegionRuntime>,
    api_token: String,
    internal_token: String,
    api_prefix: &str,
    internal_prefix: &str,
    compression: Option<&compression::Config>,
) -> Router {
    let api = Router::new()
        .route("/system", get(system))
        .route("/servers", get(servers))
        .route("/regions", get(regions))
        .route("/master-data", get(master_status))
        .route("/master-data/manifest", get(registry_current))
        .route("/master-data/bundle", get(registry_bundle_current))
        .route(
            "/master-data/by-hash/{hash}/bundle",
            get(registry_bundle_hash),
        )
        .route("/master-data/database/manifest", get(database_current))
        .route(
            "/master-data/database/by-hash/{hash}/manifest",
            get(database_manifest),
        )
        .route(
            "/master-data/database/by-hash/{hash}/tables/{table}",
            get(database_table),
        )
        .route("/master-data/database/history", get(database_history))
        .route(
            "/master-data/by-hash/{hash}/manifest",
            get(registry_by_hash),
        )
        .route("/master-data/history", get(registry_history))
        .route(
            "/master-data/snapshots/{snapshot}/manifest",
            get(registry_manifest),
        )
        .route(
            "/master-data/snapshots/{snapshot}/tables/{table}/{hash}",
            get(registry_table),
        )
        .route("/master-data/tables/{table}", get(master_table))
        .route("/announcements", get(announcements))
        .route("/announcements/{id}", get(announcement))
        .route("/players/by-profile-id/{profile_id}", get(profile))
        .route("/events/{event_id}/rankings", get(event_ranking))
        .route(
            "/events/{event_id}/players/{player_id}/deck",
            get(event_deck),
        )
        .route("/songs/{song_id}/rankings", get(music_ranking))
        .route(
            "/challenge-songs/{challenge_song_id}/rankings",
            get(challenge_ranking),
        )
        .route_layer(middleware::from_fn_with_state(
            (Arc::<str>::from(api_token), region.clone()),
            authorize_api,
        ));
    // Public reads only; internal account, identity and player-data output stays identity.
    let api = compression::wrap(api, compression);
    let internal = Router::new()
        .route("/nodes", get(nodes))
        .route("/protocol", get(protocol_status))
        .route("/protocol/reload", post(protocol_reload))
        .route("/resources/snapshot", get(snapshot))
        .route("/account", get(account))
        .route("/accounts", get(accounts))
        .route("/accounts/reload", post(reload_accounts))
        .route("/accounts/{name}/identity", get(named_account))
        .route("/accounts/{name}/player-data", get(named_player_data))
        .route("/master-data/updater", get(master_update_status))
        .route("/master-data/database", get(master_database_status))
        .route("/master-data/git", get(master_git_status))
        .route(
            "/master-data/sync",
            post(master_sync_hint).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/account/player-data", get(player_data))
        .route_layer(middleware::from_fn_with_state(
            Arc::<str>::from(internal_token),
            authorize,
        ));
    Router::new()
        .nest(api_prefix, api)
        .nest(internal_prefix, internal)
        .with_state(region)
}

async fn master_sync_hint(
    State(c): State<Arc<RegionRuntime>>,
    Json(hint): Json<crate::master_sync::UpdateHint>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    c.hub().request_sync(&hint)?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({"status":"accepted"})),
    ))
}

async fn nodes(State(c): State<Arc<RegionRuntime>>) -> Json<Value> {
    Json(c.queries().status())
}
async fn protocol_status(
    State(c): State<Arc<RegionRuntime>>,
) -> Result<Json<crate::protocol::ProtocolStatus>, ApiError> {
    Ok(Json(c.client().protocol_status()?))
}
async fn protocol_reload(
    State(c): State<Arc<RegionRuntime>>,
) -> Result<Json<crate::protocol::ProtocolStatus>, ApiError> {
    Ok(Json(c.client().reload_protocol().await?))
}

/// CURRENT-relative reads revalidate with a content ETag. Integrity, region and table
/// checks all run before the conditional match, so corruption answers 503, never 304.
/// Table reads (not the status document) pass the table read admission first.
async fn master_document(
    c: Arc<RegionRuntime>,
    table: Option<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let directory = c
        .master_directory()
        .ok_or(AppError::MasterUnavailable)?
        .to_path_buf();
    let region = c.scope().region;
    let admission = match table {
        Some(_) => Some(c.table_reads().admit().await?),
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
async fn master_status(
    State(c): State<Arc<RegionRuntime>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    master_document(c, None, headers).await
}
async fn master_table(
    State(c): State<Arc<RegionRuntime>>,
    Path(table): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    master_document(c, Some(table), headers).await
}
/// Per-operation status: `live_verified` was exercised against the production service;
/// `implemented_unverified` uses the verified protocol but was not exercised live.
fn operations(region: Region) -> Value {
    const OPERATIONS: [&str; 10] = [
        "version",
        "announcements",
        "profile",
        "event_ranking",
        "event_deck",
        "music_ranking",
        "challenge_ranking",
        "account_login",
        "account_identity",
        "player_data",
    ];
    let status = |operation: &str| match region.family() {
        Family::Cn => "reserved",
        Family::Jp if operation == "account_login" => "static_credentials",
        Family::Jp => "live_verified",
        Family::Global
            if matches!(
                operation,
                "version"
                    | "account_login"
                    | "player_data"
                    | "announcements"
                    | "profile"
                    | "music_ranking"
            ) =>
        {
            "live_verified"
        }
        Family::Global => "implemented_unverified",
    };
    let mut map = serde_json::Map::new();
    for operation in OPERATIONS {
        map.insert(operation.into(), json!(status(operation)));
    }
    map.insert(
        "servers".into(),
        json!(match region.family() {
            Family::Cn => "reserved",
            Family::Jp => "unsupported",
            Family::Global => "live_verified",
        }),
    );
    Value::Object(map)
}
/// What this proxy offers for every region, in the order of [`Region::ALL`].
fn regions_body(selected: Region) -> Value {
    let regions = Region::ALL.map(|region| {
        let family = region.family();
        json!({
            "region": region,
            "area_id": region.area_id(),
            "protocol_family": family,
            "reserved": family == Family::Cn,
            "master_data": region.master_supported(),
            "capability": match family {
                Family::Cn => "reserved",
                Family::Jp => "jp_proxy",
                Family::Global => "global_proxy",
            },
            "operations": operations(region),
        })
    });
    json!({"selected": selected, "regions": regions})
}
async fn regions(State(c): State<Arc<RegionRuntime>>) -> Json<Value> {
    Json(regions_body(c.scope().region))
}
async fn servers(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.queries().call(Operation::Servers {}).await?))
}
async fn system(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    let region = c.scope().region;
    let platform = c.scope().platform;
    let execution = c.queries().query(Operation::Version {}).await;
    match execution.result {
        Ok(_) => Ok(Json(
            json!({"status":"available","region":region,"area_id":region.area_id(),"platform":platform,"protocol_family":region.family(),"supported_rpcs":c.client().supported_routes(),"observation":execution.observation}),
        )),
        Err(AppError::Grpc(_) | AppError::Maintenance(_)) => Ok(Json(
            json!({"status":"unavailable","region":region,"platform":platform,"observation":execution.observation}),
        )),
        Err(e) => Err(e.into()),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    #[serde(default)]
    tab: i32,
}
async fn announcements(
    State(c): State<Arc<RegionRuntime>>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(0..=2).contains(&q.tab) {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(
        c.queries()
            .call(Operation::Announcements { tab: q.tab })
            .await?,
    ))
}
async fn announcement(
    State(c): State<Arc<RegionRuntime>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(
        c.queries().call(Operation::Announcement { id }).await?,
    ))
}
async fn profile(
    State(c): State<Arc<RegionRuntime>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(
        c.queries()
            .call(Operation::Profile { profile_id: id })
            .await?,
    ))
}
async fn snapshot(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().snapshot().await?))
}

async fn accounts(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().account_status()?))
}
async fn reload_accounts(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().reload_accounts().await?))
}
async fn named_account(
    State(c): State<Arc<RegionRuntime>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().call_account(&name, WHOAMI).await?))
}
async fn named_player_data(
    State(c): State<Arc<RegionRuntime>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().call_account(&name, PLAYER_DATA).await?))
}

async fn account(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().call(WHOAMI, json!({})).await?))
}

async fn master_update_status(State(c): State<Arc<RegionRuntime>>) -> Json<Value> {
    Json(c.hub().update_status())
}

async fn player_data(State(c): State<Arc<RegionRuntime>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(c.client().call(PLAYER_DATA, json!({})).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RankingQuery {
    ranks: String,
}

fn parse_ranks(raw: &str) -> Result<Vec<i32>, AppError> {
    // Local request budget, not a claim about the upstream server's limit.
    if raw.len() > 1100 {
        return Err(AppError::InvalidRequest);
    }
    let values = raw
        .split(',')
        .map(|s| s.parse::<i32>().map_err(|_| AppError::InvalidRequest))
        .collect::<Result<Vec<_>, _>>()?;
    if values.is_empty() || values.len() > 100 || values.iter().any(|v| *v <= 0) {
        return Err(AppError::InvalidRequest);
    }
    let mut unique = values.clone();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() != values.len() {
        return Err(AppError::InvalidRequest);
    }
    Ok(values)
}
async fn event_ranking(
    State(c): State<Arc<RegionRuntime>>,
    Path(id): Path<i64>,
    Query(q): Query<RankingQuery>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    let ranks = parse_ranks(&q.ranks)?;
    Ok(Json(
        c.queries()
            .call(Operation::EventRanking {
                event_id: id,
                ranks,
            })
            .await?,
    ))
}
async fn event_deck(
    State(c): State<Arc<RegionRuntime>>,
    Path((id, player)): Path<(i64, String)>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0
        || player.is_empty()
        || player.len() > 128
        || !player
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(
        c.queries()
            .call(Operation::EventDeck {
                event_id: id,
                player_id: player,
            })
            .await?,
    ))
}
async fn public_ranking(
    c: Arc<RegionRuntime>,
    id: i64,
    operation: Operation,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(c.queries().call(operation).await?))
}
async fn music_ranking(
    State(c): State<Arc<RegionRuntime>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    public_ranking(c, id, Operation::MusicRanking { music_id: id }).await
}
async fn challenge_ranking(
    State(c): State<Arc<RegionRuntime>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    public_ranking(
        c,
        id,
        Operation::ChallengeRanking {
            challenge_music_id: id,
        },
    )
    .await
}

async fn registry_response(
    c: Arc<RegionRuntime>,
    snapshot: Option<String>,
    table: Option<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let root = c
        .master_directory()
        .ok_or(AppError::MasterUnavailable)?
        .to_owned();
    let scope = c.scope().clone();
    let (freshness, admission) = match table {
        Some(_) => (Freshness::Immutable, Some(c.table_reads().admit().await?)),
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
async fn registry_current(
    State(c): State<Arc<RegionRuntime>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    registry_response(c, None, None, headers).await
}
async fn registry_manifest(
    State(c): State<Arc<RegionRuntime>>,
    Path(snapshot): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    registry_response(c, Some(snapshot), None, headers).await
}
async fn registry_table(
    State(c): State<Arc<RegionRuntime>>,
    Path((snapshot, table, hash)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    registry_response(c, Some(snapshot), Some((table, hash)), headers).await
}

async fn registry_history(
    State(c): State<Arc<RegionRuntime>>,
    Query(query): Query<HistoryQuery<String>>,
) -> Result<Response, ApiError> {
    let limit = query.limit(100)?;
    let before = query.before;
    if before.as_deref().is_some_and(|v| !valid_history_cursor(v)) {
        return Err(AppError::InvalidRequest.into());
    }
    let root = c
        .master_directory()
        .ok_or(AppError::MasterUnavailable)?
        .to_owned();
    let scope = c.scope().clone();
    let page = store::read(None, move || {
        history_page(&root, scope, limit, before.as_deref())
    })
    .await?;
    Ok(document::history(&page)?)
}

async fn registry_by_hash(
    State(c): State<Arc<RegionRuntime>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !hash_valid(&hash) {
        return Err(AppError::InvalidRequest.into());
    }
    let root = c
        .master_directory()
        .ok_or(AppError::MasterUnavailable)?
        .to_owned();
    let scope = c.scope().clone();
    let document = store::read(None, move || manifest_by_hash(&root, scope, &hash)).await?;
    Ok(document::response(
        document,
        &headers,
        Freshness::Revalidate,
        None,
    )?)
}

async fn master_database_status(State(c): State<Arc<RegionRuntime>>) -> Json<Value> {
    Json(c.hub().database_status())
}
async fn master_git_status(State(c): State<Arc<RegionRuntime>>) -> Json<Value> {
    Json(c.hub().git_status())
}

async fn database_response(
    c: Arc<RegionRuntime>,
    hash: Option<String>,
    table: Option<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if hash.as_deref().is_some_and(|h| !hash_valid(h))
        || table.as_deref().is_some_and(|t| !safe_component(t))
    {
        return Err(AppError::InvalidRequest.into());
    }
    let reader = c.master_database().ok_or(AppError::MasterUnavailable)?;
    // The admission wait precedes the read deadline: worst case is both budgets in turn.
    // Manifests contain the first local snapshot UUID for retained content. Retention
    // may permit later re-publication with another UUID, so only exact tables are immutable.
    let (freshness, admission) = match table {
        Some(_) => (Freshness::Immutable, Some(c.table_reads().admit().await?)),
        None => (Freshness::Revalidate, None),
    };
    let document = reader
        .document(c.scope(), hash.as_deref(), table.as_deref())
        .await
        .map_err(errors::database)?;
    Ok(document::response(
        document, &headers, freshness, admission,
    )?)
}
async fn database_current(
    State(c): State<Arc<RegionRuntime>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    database_response(c, None, None, headers).await
}
async fn database_manifest(
    State(c): State<Arc<RegionRuntime>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    database_response(c, Some(hash), None, headers).await
}
async fn database_table(
    State(c): State<Arc<RegionRuntime>>,
    Path((hash, table)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    database_response(c, Some(hash), Some(table), headers).await
}
async fn database_history(
    State(c): State<Arc<RegionRuntime>>,
    Query(query): Query<HistoryQuery<i64>>,
) -> Result<Response, ApiError> {
    let limit = query.limit(200)?;
    if query.before.is_some_and(|n| n <= 0) {
        return Err(AppError::InvalidRequest.into());
    }
    let reader = c.master_database().ok_or(AppError::MasterUnavailable)?;
    let page = reader
        .history(c.scope(), limit, query.before)
        .await
        .map_err(errors::database)?;
    Ok(document::history(&page)?)
}

async fn registry_bundle_current(
    State(c): State<Arc<RegionRuntime>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    registry_bundle(c, None, headers).await
}
async fn registry_bundle_hash(
    State(c): State<Arc<RegionRuntime>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !hash_valid(&hash) {
        return Err(AppError::InvalidRequest.into());
    }
    registry_bundle(c, Some(hash), headers).await
}
async fn registry_bundle(
    c: Arc<RegionRuntime>,
    hash: Option<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let permit = sirius_master::bundle::permit()?;
    let root = c
        .master_directory()
        .ok_or(AppError::MasterUnavailable)?
        .to_owned();
    let scope = c.scope().clone();
    let region = scope.region;
    let source = root.clone();
    let manifest = store::read(None, move || match hash {
        Some(hash) => manifest_by_hash(&source, scope, &hash),
        None => published::manifest(&source, None, scope),
    })
    .await?;
    let load = move |table: bundle::Table| {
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
