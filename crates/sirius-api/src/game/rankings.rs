//! Rankings and the decks of those who are in them.
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_http::error::ApiError;
use sirius_internal::peer::Operation;
use sirius_routing::QueryService;
use std::sync::Arc;

pub(super) fn routes(queries: Arc<QueryService>) -> Router {
    Router::new()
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
        .with_state(queries)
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
    State(queries): State<Arc<QueryService>>,
    Path(id): Path<i64>,
    Query(q): Query<RankingQuery>,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    let ranks = parse_ranks(&q.ranks)?;
    let operation = Operation::EventRanking {
        event_id: id,
        ranks,
    };
    Ok(Json(queries.call(operation).await?))
}
async fn event_deck(
    State(queries): State<Arc<QueryService>>,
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
    let operation = Operation::EventDeck {
        event_id: id,
        player_id: player,
    };
    Ok(Json(queries.call(operation).await?))
}
async fn public_ranking(
    queries: &QueryService,
    id: i64,
    operation: Operation,
) -> Result<Json<Value>, ApiError> {
    if id <= 0 {
        return Err(AppError::InvalidRequest.into());
    }
    Ok(Json(queries.call(operation).await?))
}
async fn music_ranking(
    State(queries): State<Arc<QueryService>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    public_ranking(&queries, id, Operation::MusicRanking { music_id: id }).await
}
async fn challenge_ranking(
    State(queries): State<Arc<QueryService>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let operation = Operation::ChallengeRanking {
        challenge_music_id: id,
    };
    public_ranking(&queries, id, operation).await
}
