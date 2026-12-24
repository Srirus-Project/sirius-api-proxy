//! The bytes that nodes of different releases exchange: peer requests, replies and hints.

use super::{rejects_unknown_fields, round_trip, samples};
use crate::master_sync::UpdateHint;
use sirius_internal::peer::{Failure, Operation, Outcome, Reply, Request};
use std::collections::BTreeSet;

const REQUESTS: &str = "peer/requests.jsonl";
const REPLIES: &str = "peer/replies.jsonl";
const UPDATE_HINTS: &str = "peer/update-hints.jsonl";

/// Without a wildcard: a new operation does not compile until it is named here, and then the
/// test asks for its sample.
fn operation_name(operation: &Operation) -> &'static str {
    match operation {
        Operation::Version {} => "version",
        Operation::Servers {} => "servers",
        Operation::Announcements { .. } => "announcements",
        Operation::Announcement { .. } => "announcement",
        Operation::Profile { .. } => "profile",
        Operation::EventRanking { .. } => "event_ranking",
        Operation::EventDeck { .. } => "event_deck",
        Operation::MusicRanking { .. } => "music_ranking",
        Operation::ChallengeRanking { .. } => "challenge_ranking",
    }
}
/// The same for failures and the successful outcome.
fn outcome_name(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Success { .. } => "success",
        Outcome::Failure { kind } => match kind {
            Failure::IdentityMismatch {} => "identity_mismatch",
            Failure::UnsupportedOperation {} => "unsupported_operation",
            Failure::AccountUnavailable {} => "account_unavailable",
            Failure::UnavailableBeforeDispatch {} => "unavailable_before_dispatch",
            Failure::Timeout {} => "timeout",
            Failure::Transport {} => "transport",
            Failure::Protocol {} => "protocol",
            Failure::Game { .. } => "game",
            Failure::NotFound {} => "not_found",
        },
    }
}

#[test]
fn peer_request_samples_cover_every_operation_and_keep_their_bytes() {
    let mut operations = BTreeSet::new();
    for sample in samples(REQUESTS) {
        let request: Request = round_trip(&sample);
        assert_eq!(request.identity.contract_version, 1);
        let name = operation_name(&request.operation);
        assert!(sample.contains(&format!(r#""operation":{{"type":"{name}""#)));
        assert!(request.operation.rpc().is_ok());
        operations.insert(name);
    }
    assert_eq!(operations.len(), 9, "{operations:?}");
}

#[test]
fn peer_reply_samples_cover_every_outcome_and_keep_their_bytes() {
    let mut outcomes = BTreeSet::new();
    let (mut observed, mut quiet, mut maintenance) = (false, false, false);
    for sample in samples(REPLIES) {
        let reply: Reply = round_trip(&sample);
        let name = outcome_name(&reply.outcome);
        assert!(sample.contains(&match reply.outcome {
            Outcome::Success { .. } => r#""outcome":{"status":"success","data":{"#.to_owned(),
            Outcome::Failure { .. } =>
                format!(r#""outcome":{{"status":"failure","kind":{{"type":"{name}""#),
        }));
        outcomes.insert(name);
        observed |= reply.observation.observed_at.is_some();
        quiet |= reply.observation.observed_at.is_none();
        maintenance |= reply.observation.maintenance;
    }
    assert_eq!(outcomes.len(), 10, "{outcomes:?}");
    // The observation is sampled empty, filled and during maintenance.
    assert!(observed && quiet && maintenance);
}

#[test]
fn update_hint_samples_keep_their_bytes() {
    for sample in samples(UPDATE_HINTS) {
        round_trip::<UpdateHint>(&sample);
        rejects_unknown_fields::<UpdateHint>(&sample, None);
    }
}

/// Both sides reject what they do not know, so a new field needs a new `contract_version` or an
/// upgrade order; it can never be added silently.
#[test]
fn peer_samples_with_an_unknown_field_are_rejected() {
    for sample in samples(REQUESTS) {
        rejects_unknown_fields::<Request>(&sample, None);
    }
    for sample in samples(REPLIES) {
        rejects_unknown_fields::<Reply>(&sample, Some("/outcome/data"));
    }
}
/// Entity tags, status documents and the values in peer replies depend on this order. The
/// feature `preserve_order` of serde_json, which any dependency can switch on, would change it.
#[test]
fn json_objects_are_written_in_key_order() {
    let value: serde_json::Value = serde_json::from_str(r#"{"b":1,"a":{"d":2,"c":3}}"#).unwrap();
    assert_eq!(value.to_string(), r#"{"a":{"c":3,"d":2},"b":1}"#);
}
