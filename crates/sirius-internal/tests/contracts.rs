//! The bytes that services of different releases exchange: peer requests, replies, hints and the
//! resource snapshot of the asset updater. Every one of them rejects unknown fields.

use sirius_core::region::Region;
use sirius_internal::{
    hint::UpdateHint,
    peer::{Failure, Operation, Outcome, Reply, Request},
    snapshot::ResourceSnapshot,
};
use sirius_testkit::contracts::{rejects_unknown_fields, round_trip, samples};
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

/// The updater compares `client_version` and `protocol_version` with its own configuration, so
/// their names and places are pinned like every other field.
#[test]
fn resource_snapshot_samples_keep_their_bytes() {
    let jp = ResourceSnapshot {
        schema_version: 2,
        region: Region::Jp,
        environment: "release".into(),
        platform: "iOS",
        client_version: "1.0.3".into(),
        protocol_version: "1.0.4".into(),
        master_version: Some("1.3.0/0123456789abcdef0123456789abcdef".into()),
        resource_version: "1.3.1".into(),
        platform_hash: "0123456789abcdef0123456789abcdef".into(),
        effective_cdn_root: "https://cdn.example".into(),
        credential_ref: "CDN_PASSWORD".into(),
        observed_at: "2026-01-02T03:04:05.123456Z".parse().unwrap(),
        source: "remote",
        catalog_layout: None,
        catalog_url: None,
        bundle_base_url: None,
        cdn_authorization: None,
    };
    let jp_without_master = ResourceSnapshot {
        platform: "Android",
        master_version: None,
        observed_at: "2026-01-02T03:04:05Z".parse().unwrap(),
        ..jp.clone()
    };
    let root = "https://cdn.example/prod/en_a";
    let global = |region, platform, credential: &str, authorization| ResourceSnapshot {
        schema_version: 3,
        region,
        environment: "production".into(),
        platform,
        client_version: "1.0.1".into(),
        protocol_version: "1.0.3".into(),
        master_version: Some("1.0.0.100".into()),
        resource_version: "1.0.0.104".into(),
        effective_cdn_root: root.into(),
        credential_ref: credential.into(),
        catalog_layout: Some("global"),
        catalog_url: Some(format!("{root}/asset/{platform}/catalog_1.0.0.104.bin")),
        bundle_base_url: Some(format!("{root}/asset/{platform}")),
        cdn_authorization: Some(authorization),
        ..jp.clone()
    };
    let snapshots = [
        jp.clone(),
        jp_without_master,
        global(Region::En, "Android", "", "none"),
        global(Region::Hk, "iOS", "CDN_PASSWORD", "basic"),
    ];
    let samples = samples("resource-snapshots.jsonl");
    assert_eq!(samples.len(), snapshots.len());
    for (sample, snapshot) in samples.iter().zip(snapshots) {
        assert_eq!(&serde_json::to_string(&snapshot).unwrap(), sample);
    }
}
