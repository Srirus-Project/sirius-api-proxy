//! Upstream policy defaults and bounds, and the default bundles.

use crate::{protocol_directory, tests::support::config, DEFAULT_PROTOCOL_DIRECTORY};
use sirius_core::region::Region;
use sirius_testkit::{
    contracts::vector,
    paths::{self, workspace_root},
};
use std::{path::Path, time::Duration};

#[test]
fn upstream_policy_defaults_and_bounds_are_validated() {
    let c = config();
    assert!(c.upstream.validate().is_ok());
    assert_eq!(c.upstream.anonymous_attempts, 1);
    for field in [
        "timeout_ms",
        "max_response_bytes",
        "max_inflight",
        "anonymous_attempts",
        "retry_delay_ms",
        "anonymous_max_inflight",
        "http2_keepalive_timeout_ms",
    ] {
        let input = format!("{field}: 0");
        let policy: crate::UpstreamConfig = yaml_serde::from_str(&input).unwrap();
        assert!(policy.validate().is_err(), "{field}");
    }
    assert!(yaml_serde::from_str::<crate::UpstreamConfig>("ignored_option: true").is_err());
    assert_eq!(c.upstream.anonymous_max_inflight, None);
    assert!(!c.upstream.coalesce_public_reads);
    assert_eq!(c.upstream.anonymous_slots(), 4);
    let parse = |input: &str| yaml_serde::from_str::<crate::UpstreamConfig>(input).unwrap();
    for rejected in [
        "anonymous_max_inflight: 65",
        "anonymous_max_inflight: 65\nmax_inflight: 128",
        "anonymous_max_inflight: 3\nmax_inflight: 2",
    ] {
        assert!(parse(rejected).validate().is_err(), "{rejected}");
    }
    // Omitted, the slot count follows a smaller max_inflight instead of failing validation.
    let small = parse("max_inflight: 1");
    assert!(small.validate().is_ok());
    assert_eq!(small.anonymous_slots(), 1);
    let serialized = parse("anonymous_max_inflight: 1\ncoalesce_public_reads: true");
    assert!(serialized.validate().is_ok());
    assert_eq!(serialized.anonymous_slots(), 1);
    assert!(serialized.coalesce_public_reads);
    assert_eq!(parse("anonymous_max_inflight: 64").anonymous_slots(), 64);
    // HTTP/2 keepalive: derived from timeout_ms, off below a 1 s acknowledgement unless set.
    let seconds = |a: u64, b: u64| Some((Duration::from_secs(a), Duration::from_secs(b)));
    assert_eq!(c.upstream.http2_keepalive(), seconds(10, 5));
    assert_eq!(c.upstream.http2_keepalive_interval_ms, None);
    assert_eq!(c.upstream.http2_keepalive_timeout_ms, None);
    let tight = parse("timeout_ms: 3000");
    assert!(tight.validate().is_ok());
    assert_eq!(tight.http2_keepalive(), None);
    assert_eq!(parse("timeout_ms: 8000").http2_keepalive(), seconds(4, 2));
    assert_eq!(
        parse("timeout_ms: 300000").http2_keepalive(),
        seconds(10, 5)
    );
    for rejected in [
        "http2_keepalive_interval_ms: 999",
        "http2_keepalive_interval_ms: 300001",
        "http2_keepalive_timeout_ms: 999",
        "http2_keepalive_timeout_ms: 60001",
        "http2_keepalive_interval_ms: 10000\ntimeout_ms: 12000",
        "http2_keepalive_timeout_ms: 1000\ntimeout_ms: 2000",
        "http2_keepalive_interval_ms: 0\nhttp2_keepalive_timeout_ms: 2000",
        "http2_keepalive_interval_ms: 300000\ntimeout_ms: 300000",
    ] {
        assert!(parse(rejected).validate().is_err(), "{rejected}");
    }
    for (accepted, expected) in [
        ("http2_keepalive_interval_ms: 0", None),
        ("http2_keepalive_interval_ms: 0\ntimeout_ms: 100", None),
        (
            "http2_keepalive_interval_ms: 5000\nhttp2_keepalive_timeout_ms: 2000",
            seconds(5, 2),
        ),
        (
            "http2_keepalive_interval_ms: 1000\nhttp2_keepalive_timeout_ms: 1000\ntimeout_ms: 2001",
            seconds(1, 1),
        ),
    ] {
        let policy = parse(accepted);
        assert!(policy.validate().is_ok(), "{accepted}");
        assert_eq!(policy.http2_keepalive(), expected, "{accepted}");
    }
}

#[test]
fn upstream_version_max_age_is_bounded() {
    let parse = |input: &str| yaml_serde::from_str::<crate::UpstreamConfig>(input);
    assert_eq!(config().upstream.version_max_age_seconds, 600);
    for (input, valid) in [
        ("version_max_age_seconds: 59", false),
        ("version_max_age_seconds: 86401", false),
        ("version_max_age_seconds: 60", true),
        ("version_max_age_seconds: 86400", true),
    ] {
        assert_eq!(parse(input).unwrap().validate().is_ok(), valid, "{input}");
    }
    assert!(parse("version_max_age: 600").is_err());
    // A 1.2.x block without the key keeps the default.
    let old = parse("timeout_ms: 20000\nanonymous_attempts: 1").unwrap();
    assert!(old.validate().is_ok());
    assert_eq!(old.version_max_age_seconds, 600);
}

/// The testkit cannot ask this crate for the defaults, so it repeats them.
#[test]
fn testkit_finds_the_default_protocol_bundles() {
    for (family, region) in [("jp", Region::Jp), ("global", Region::Hk)] {
        let default = protocol_directory(region, Path::new(DEFAULT_PROTOCOL_DIRECTORY));
        assert_eq!(
            paths::protocol_directory(family),
            workspace_root().join(default)
        );
    }
}

/// Peers compare this fingerprint before a call, and the native codecs are selected by it.
#[test]
fn default_bundle_fingerprints_match_the_independent_vectors() {
    let bundles = vector("protocol_bundles");
    let defaults = [Region::Jp, Region::En]
        .map(|region| protocol_directory(region, Path::new(DEFAULT_PROTOCOL_DIRECTORY)));
    assert_eq!(bundles.as_array().unwrap().len(), defaults.len());
    for (bundle, default) in bundles.as_array().unwrap().iter().zip(defaults) {
        assert_eq!(default, Path::new(bundle["directory"].as_str().unwrap()));
        let status = sirius_protocol::ProtocolBundle::load(&workspace_root().join(default))
            .unwrap()
            .status;
        assert_eq!(status.family.name(), bundle["family"].as_str().unwrap());
        assert_eq!(status.version, bundle["version"].as_str().unwrap());
        assert_eq!(status.sha256, bundle["sha256"].as_str().unwrap());
        assert_eq!(
            sirius_protocol::native_fingerprint(status.family),
            bundle["sha256"].as_str()
        );
    }
}
