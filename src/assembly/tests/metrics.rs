//! When a service collects metrics, and when it refuses to start instead.

use crate::{
    assembly::{prepare_registry, prepare_registry_behind},
    config::{
        fixtures::{regional_config, registry_owner_config},
        Config, DeploymentConfig, MultiConfig, VERSION,
    },
};
use sirius_core::region::Region;
use sirius_http::metrics;
use sirius_master::admission::Gate;
use sirius_testkit::{
    env::TempEnv,
    http::{get_json, negotiated},
    paths::workspace_root,
};
use std::{collections::BTreeMap, fs};

fn with_token(token: &str) -> metrics::Config {
    let token_env = TempEnv::new("SIRIUS_TEST_METRICS", token).keep();
    metrics::Config { token_env }
}
fn single(metrics: Option<metrics::Config>) -> DeploymentConfig {
    let config = Config {
        metrics,
        ..regional_config(Region::Jp)
    };
    DeploymentConfig::Single(Box::new(config))
}

/// The only test here that installs a recorder, because the process has one at most.
#[tokio::test]
async fn a_process_collects_the_metrics_of_one_service() {
    let prepared = single(Some(with_token("metrics"))).prepare().unwrap();
    let refused = get_json(&prepared.router, "/api/v1/announcements", "other").await;
    assert_eq!(refused.0, 401);
    let headers = [("authorization", "Bearer metrics")];
    let (status, _, text) = negotiated(&prepared.router, "GET", "/metrics", &headers).await;
    let text = String::from_utf8(text).unwrap();
    assert_eq!(status, 200);
    for series in [
        "# HELP sirius_bearer_checks_total Checks of a bearer token by their result.",
        // From an event, and from a look at the region for this scrape.
        r#"sirius_bearer_checks_total{route="/api/v1/announcements",result="unauthorized"} 1"#,
        r#"sirius_upstream_path_state{region="jp",path="game"} 0"#,
    ] {
        assert!(text.contains(&format!("{series}\n")), "{series} in {text}");
    }
    let documented = fs::read_to_string(workspace_root().join("docs/METRICS.md")).unwrap();
    for metric in text.lines().filter_map(|line| line.strip_prefix("# TYPE ")) {
        let (name, kind) = metric.split_once(' ').unwrap();
        // A histogram without buckets.
        assert_ne!(kind, "summary", "{name}");
        assert!(documented.contains(&format!("\n| `{name}` | ")), "{name}");
    }
    let build =
        format!("sirius_build_info{{service=\"sirius-api-proxy\",version=\"{VERSION}\"}} 1\n");
    assert!(text.contains(&build), "{text}");

    let twice = "invalid configuration: the metrics of this process are collected already";
    let other = single(Some(with_token("other"))).prepare();
    assert_eq!(other.err().unwrap().to_string(), twice);
    let mut registry = registry_owner_config("http://127.0.0.1:9".into(), "master".into());
    registry.metrics = Some(with_token("registry-metrics"));
    let refused = prepare_registry(&registry).err().unwrap();
    assert_eq!(refused.to_string(), twice);

    // Without the section there is nothing to install, however many services there are.
    registry.metrics = None;
    for app in [
        single(None).prepare().unwrap().router,
        prepare_registry(&registry).unwrap().router,
    ] {
        assert_eq!(get_json(&app, "/metrics", "metrics").await.0, 404);
        assert_eq!(get_json(&app, "/health", "").await.0, 200);
    }
}

#[tokio::test]
async fn a_registry_shows_its_own_name() {
    let mut config = registry_owner_config("http://127.0.0.1:9".into(), "master".into());
    config.metrics = Some(with_token("registry-metrics"));
    let prepared = prepare_registry_behind(&config, Gate::tables(), |_| Ok(())).unwrap();
    let headers = [("authorization", "Bearer registry-metrics")];
    let (status, _, text) = negotiated(&prepared.router, "GET", "/metrics", &headers).await;
    let build = format!(
        "sirius_build_info{{service=\"sirius-master-registry\",version=\"{VERSION}\"}} 1\n"
    );
    assert_eq!(status, 200);
    assert!(String::from_utf8(text).unwrap().contains(&build));
}

#[test]
fn a_service_whose_metrics_token_is_used_elsewhere_does_not_start() {
    let refused = |metrics| {
        let deployment = single(Some(metrics));
        let install = |_| panic!("collected before the tokens were compared");
        deployment.prepare_with(install).err().unwrap().to_string()
    };
    for (token, setting) in [
        ("public-jp", "api_token_env"),
        ("internal-jp", "internal_token_env"),
        ("fixture-cdn-secret", "cdn_credential_env"),
    ] {
        let start = "invalid configuration: metrics.token_env";
        assert_eq!(
            refused(with_token(token)),
            format!("{start}: must not hold the same credential as {setting}")
        );
    }
    for token in ["", "two words"] {
        refused(with_token(token));
    }
    let unnamed = metrics::Config {
        token_env: String::new(),
    };
    assert_eq!(
        refused(unnamed),
        "invalid configuration: metrics.token_env: must name an environment variable"
    );
}

/// The process has one address and one recorder, so the regions have nothing to choose.
#[test]
fn metrics_belong_to_the_deployment_and_not_to_a_region() {
    let deployment = |root, region| {
        let region = Config {
            metrics: region,
            ..regional_config(Region::Jp)
        };
        let deployment = MultiConfig {
            logging: None,
            tls: None,
            access_log: None,
            http_compression: None,
            metrics: root,
            region_health: None,
            listen: "127.0.0.1:0".parse().unwrap(),
            internal_listen: None,
            regions: BTreeMap::from([("jp".into(), region)]),
        };
        DeploymentConfig::Multi(Box::new(deployment)).validate()
    };
    let section = || Some(with_token("metrics"));
    deployment(section(), None).unwrap();
    let refused = deployment(None, section()).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "regions.jp.metrics: belongs at the root of the file"
    );
}
