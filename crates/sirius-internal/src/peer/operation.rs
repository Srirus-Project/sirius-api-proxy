//! The game reads that a node executes for its peers.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc};

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Version {},
    Servers {},
    Announcements { tab: i32 },
    Announcement { id: i64 },
    Profile { profile_id: i64 },
    EventRanking { event_id: i64, ranks: Vec<i32> },
    EventDeck { event_id: i64, player_id: String },
    MusicRanking { music_id: i64 },
    ChallengeRanking { challenge_music_id: i64 },
}
impl Operation {
    /// The RPC that answers the operation.
    pub fn route(&self) -> &'static str {
        match self {
            Self::Version {} => rpc::VERSION,
            Self::Servers {} => rpc::SERVER_LIST,
            Self::Announcements { .. } => rpc::ANNOUNCEMENTS,
            Self::Announcement { .. } => rpc::ANNOUNCEMENT,
            Self::Profile { .. } => rpc::PROFILE,
            Self::EventRanking { .. } => rpc::EVENT_RANKING,
            Self::EventDeck { .. } => rpc::EVENT_DECK,
            Self::MusicRanking { .. } => rpc::MUSIC_RANKING,
            Self::ChallengeRanking { .. } => rpc::CHALLENGE_RANKING,
        }
    }
    /// That RPC with its input. Parameters outside the contract are refused.
    pub fn rpc(&self) -> Result<(&'static str, Value), AppError> {
        let id = |v: i64| {
            if v > 0 {
                Ok(v.to_string())
            } else {
                Err(AppError::InvalidRequest)
            }
        };
        let input = match self {
            Self::Version {} | Self::Servers {} => json!({}),
            Self::Announcements { tab } if (0..=2).contains(tab) => json!({"selectedTab":tab}),
            Self::Announcements { .. } => return Err(AppError::InvalidRequest),
            Self::Announcement { id: value } => json!({"id":id(*value)?}),
            Self::Profile { profile_id } => json!({"playerProfileId":id(*profile_id)?}),
            Self::EventRanking { event_id, ranks } => {
                let unique = ranks.iter().collect::<std::collections::BTreeSet<_>>();
                if ranks.is_empty()
                    || ranks.len() > 100
                    || unique.len() != ranks.len()
                    || ranks.iter().any(|v| *v <= 0)
                {
                    return Err(AppError::InvalidRequest);
                }
                json!({"eventId":id(*event_id)?,"ranks":ranks})
            }
            Self::EventDeck {
                event_id,
                player_id,
            } => {
                if player_id.is_empty()
                    || player_id.len() > 128
                    || !player_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    return Err(AppError::InvalidRequest);
                }
                json!({"eventId":id(*event_id)?,"playerId":player_id})
            }
            Self::MusicRanking { music_id } => json!({"musicId":id(*music_id)?}),
            Self::ChallengeRanking { challenge_music_id } => {
                json!({"challengeMusicId":id(*challenge_music_id)?})
            }
        };
        Ok((self.route(), input))
    }
}
