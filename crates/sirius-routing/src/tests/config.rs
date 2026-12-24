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
/// The settings that are refused. The text names neither the destination nor the credential.
fn refusal(change: fn(&mut Config), region: Region) -> Vec<String> {
    let mut policy = policy();
    change(&mut policy);
    match policy.validate(region) {
        Err(AppError::Settings(problems)) => {
            let text = problems.to_string();
            assert!(!text.contains("example.invalid") && !text.contains("A-B"));
            problems.iter().map(|p| p.path().to_owned()).collect()
        }
        Err(other) => panic!("{other}"),
        Ok(()) => Vec::new(),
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
    for (n, change) in accepted.iter().enumerate() {
        assert_eq!(refusal(*change, Region::Jp), [""; 0], "{n}");
    }
    type Change = fn(&mut Config);
    let refused: &[(&str, Change)] = &[
        ("timeout_ms", |c| c.timeout_ms = 99),
        ("timeout_ms", |c| c.timeout_ms = 300_001),
        ("max_inflight", |c| c.max_inflight = 0),
        ("max_inflight", |c| c.max_inflight = 4097),
        ("failure_threshold", |c| c.failure_threshold = 0),
        ("failure_threshold", |c| c.failure_threshold = 101),
        ("cooldown_ms", |c| c.cooldown_ms = 99),
        ("cooldown_ms", |c| c.cooldown_ms = 300_001),
        ("targets[0].name", |c| c.targets[0].name.clear()),
        ("targets[0].name", |c| c.targets[0].name = "n".repeat(65)),
        ("targets[0].name", |c| c.targets[0].name = "local".into()),
        ("targets[0].name", |c| c.targets[0].name = "a b".into()),
        ("targets[1].name", |c| {
            c.targets[1].name = c.targets[0].name.clone()
        }),
        ("targets[0].token_env", |c| c.targets[0].token_env.clear()),
        ("targets[0].token_env", |c| {
            c.targets[0].token_env = "T".repeat(257)
        }),
        ("targets[0].token_env", |c| {
            c.targets[0].token_env = "A-B".into()
        }),
        ("targets[0].origin", |c| {
            c.targets[0].origin = "https://a.example.invalid/path".into()
        }),
        ("targets[0].origin", |c| {
            c.targets[0].origin = "http://a.example.invalid".into();
            c.targets[0].allow_http = false;
        }),
        ("targets[1].origin", |c| {
            c.targets[1].origin = c.targets[0].origin.clone() + "/"
        }),
    ];
    for (n, (path, change)) in refused.iter().enumerate() {
        assert_eq!(refusal(*change, Region::Jp), [*path], "{n}");
    }
    // A connection cannot take longer than the request that waits for it.
    let transport = refusal(|c| c.transport.request_timeout_ms = 0, Region::Jp);
    assert_eq!(
        transport,
        [
            "transport.request_timeout_ms",
            "transport.connect_timeout_ms"
        ]
    );
    let many = refusal(|c| c.targets = vec![c.targets[0].clone(); 17], Region::Jp);
    assert_eq!(many[0], "targets");
    // Reserved: no other node can answer for it.
    let reserved = refusal(|_| {}, Region::Cn);
    assert_eq!(reserved, ["targets[0].origin", "targets[1].origin"]);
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
