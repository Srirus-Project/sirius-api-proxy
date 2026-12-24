//! What the service offers: for the selected region with the state of its game, and for every region.
use axum::{extract::State, routing::get, Json, Router};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    family::Family,
    region::{Platform, Region},
    rpc,
    scope::Scope,
};
use sirius_http::error::ApiError;
use sirius_internal::peer::Operation;
use sirius_routing::QueryService;
use std::sync::Arc;

#[derive(Clone)]
struct Selected {
    queries: Arc<QueryService>,
    region: Region,
    platform: Platform,
}
pub(super) fn routes(queries: Arc<QueryService>, scope: &Scope) -> Router {
    Router::new()
        .route("/system", get(system))
        .route("/regions", get(regions))
        .with_state(Selected {
            queries,
            region: scope.region,
            platform: scope.platform,
        })
}

async fn system(State(selected): State<Selected>) -> Result<Json<Value>, ApiError> {
    let Selected {
        queries,
        region,
        platform,
    } = selected;
    let execution = queries.query(Operation::Version {}).await;
    match execution.result {
        Ok(_) => Ok(Json(
            json!({"status":"available","region":region,"area_id":region.area_id(),"platform":platform,"protocol_family":region.family(),"supported_rpcs":rpc::for_family(region.family()),"observation":execution.observation}),
        )),
        Err(AppError::Grpc(_) | AppError::Maintenance(_)) => Ok(Json(
            json!({"status":"unavailable","region":region,"platform":platform,"observation":execution.observation}),
        )),
        Err(e) => Err(e.into()),
    }
}
async fn regions(State(selected): State<Selected>) -> Json<Value> {
    Json(regions_body(selected.region))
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
