//! The request and the reply of a query.
use super::{Failure, Operation};
use crate::observation::Observation;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sirius_core::region::{Platform, Region};

/// The only version of the messages so far. Nodes refuse every other one.
pub const CONTRACT_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub contract_version: u32,
    pub region: Region,
    pub environment: String,
    pub platform: Platform,
    pub client_version: String,
    pub protocol_sha256: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub request_id: String,
    pub identity: Identity,
    pub operation: Operation,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub request_id: String,
    pub identity: Identity,
    pub outcome: Outcome,
    pub observation: Observation,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Success { data: Value },
    Failure { kind: Failure },
}
