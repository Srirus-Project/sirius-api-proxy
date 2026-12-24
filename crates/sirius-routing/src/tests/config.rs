//! The section of a region profile.

use super::peer;
use crate::{fixtures::FakeExecutor, Config, QueryService, Settings};
use serde_json::json;
use sirius_core::{error::AppError, region::Region};
use sirius_testkit::env::TempEnv;
use std::sync::Arc;

fn policy() -> Config {
    Config {
        targets: vec![
            peer("first", "https://first.example.invalid".into(), 10),
            peer("second", "https://second.example.invalid".into(), 10),
        ],
        ..Default::default()
    }
}
/// The text of the refusal, which names neither the destination nor the credential.
fn refusal(change: fn(&mut Config), region: Region) -> &'static str {
    let mut policy = policy();
    change(&mut policy);
    match policy.validate(region) {
        Err(AppError::Config(text)) => text,
        Err(other) => panic!("{other}"),
        Ok(()) => "accepted",
    }
}

#[test]
fn a_section_only_has_known_keys_with_defaults() {
    let target = json!({"name": "a", "origin": "https://a.example.invalid", "token_env": "A"});
    let policy: Config = serde_json::from_value(json!({"targets": [target]})).unwrap();
    assert_eq!(policy.local_priority, Some(0));
    assert_eq!(policy.targets[0].priority, 10);
    assert!(!policy.targets[0].allow_http && !policy.targets[0].regional_paths);
    policy.validate(Region::Jp).unwrap();
    let alone: Config = serde_json::from_value(json!({"local_priority": null})).unwrap();
    assert!(alone.local_priority.is_none() && alone.validate(Region::Jp).is_err());
    let mut unknown = target;
    unknown["token"] = "a".into();
    for section in [json!({"targets": [unknown]}), json!({"retries": 1})] {
        assert!(serde_json::from_value::<Config>(section).is_err());
    }
}

#[test]
fn bounds_names_and_destinations_are_checked() {
    let accepted: &[fn(&mut Config)] = &[
        |_| {},
        |c| c.targets.clear(),
        |c| (c.timeout_ms, c.cooldown_ms) = (100, 300_000),
        |c| (c.max_inflight, c.failure_threshold) = (4096, 100),
        // One host may serve a region on both kinds of path.
        |c| {
            c.targets[1].origin = c.targets[0].origin.clone();
            c.targets[1].regional_paths = true;
        },
    ];
    let bounds: &[fn(&mut Config)] = &[
        |c| c.targets = vec![c.targets[0].clone(); 17],
        |c| c.timeout_ms = 99,
        |c| c.timeout_ms = 300_001,
        |c| c.max_inflight = 0,
        |c| c.max_inflight = 4097,
        |c| c.failure_threshold = 0,
        |c| c.failure_threshold = 101,
        |c| c.cooldown_ms = 99,
        |c| c.cooldown_ms = 300_001,
    ];
    let names: &[fn(&mut Config)] = &[
        |c| c.targets[0].name.clear(),
        |c| c.targets[0].name = "n".repeat(65),
        |c| c.targets[0].name = "local".into(),
        |c| c.targets[0].name = "a b".into(),
        |c| c.targets[1].name = c.targets[0].name.clone(),
        |c| c.targets[0].token_env.clear(),
        |c| c.targets[0].token_env = "T".repeat(257),
        |c| c.targets[0].token_env = "A-B".into(),
    ];
    let destinations: &[fn(&mut Config)] = &[
        |c| c.targets[0].origin = "https://a.example.invalid/path".into(),
        |c| {
            c.targets[0].origin = "http://a.example.invalid".into();
            c.targets[0].allow_http = false;
        },
    ];
    let transport: &[fn(&mut Config)] = &[|c| c.transport.request_timeout_ms = 0];
    let duplicates: &[fn(&mut Config)] =
        &[|c| c.targets[1].origin = c.targets[0].origin.clone() + "/"];
    for (changes, text) in [
        (accepted, "accepted"),
        (bounds, "invalid node routing bounds"),
        (transport, "invalid peer transport policy"),
        (
            names,
            "invalid or duplicate node name or credential reference",
        ),
        (destinations, "invalid peer destination"),
        (duplicates, "duplicate peer destination"),
    ] {
        for (n, change) in changes.iter().enumerate() {
            assert_eq!(refusal(*change, Region::Jp), text, "{n}");
        }
    }
    // Reserved: no other node can answer for it.
    assert_eq!(refusal(|_| {}, Region::Cn), "invalid peer destination");
}

#[test]
fn tokens_are_read_in_the_order_of_the_targets_and_must_fit_them() {
    let variables = ["one", "two"].map(|token| TempEnv::new("SIRIUS_ROUTING_TOKEN", token));
    let mut policy = policy();
    for (target, variable) in policy.targets.iter_mut().zip(&variables) {
        target.token_env = variable.name().into();
    }
    assert_eq!(policy.tokens().unwrap(), ["one", "two"]);
    variables[1].set("");
    assert!(policy.tokens().is_err());
    for (count, accepted) in [(1, false), (2, true), (3, false)] {
        let settings = Settings {
            region: Region::Jp,
            policy: policy.clone(),
            tokens: vec!["token".into(); count],
        };
        let local = FakeExecutor::new(Err(AppError::NodeUnavailable));
        let queries = QueryService::new(Arc::new(local), Some(settings));
        assert_eq!(queries.is_ok(), accepted, "{count}");
    }
}
