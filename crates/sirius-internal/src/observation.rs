//! What a node last saw of its game server.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub observed_at: Option<DateTime<Utc>>,
    pub grpc_status: Option<u16>,
    pub application_code: Option<String>,
    pub server_time: Option<String>,
    pub maintenance: bool,
    pub master_version: Option<String>,
    pub resource_version: Option<String>,
}
