//! Validation and preparation of whole deployments.

use crate::{
    assembly::fixtures::separate,
    config::{
        fixtures::{
            listener_tls_config, master_database_config, master_sync_config, notification_policy,
            regional_config, routing_target,
        },
        DeploymentConfig, MultiConfig,
    },
};
use hyper::Request;
use serde_json::json;
use sirius_core::{
    region::{Platform, Region},
    scope::Scope,
};
use sirius_game::GameClient;
use sirius_internal::executor::LocalExecutor;
use sirius_testkit::{
    env::TempEnv,
    http::body,
    peer::{peer_request, peer_send},
};
use std::collections::BTreeMap;
use tower::ServiceExt;

#[test]
fn deployment_rejects_ambiguous_region_and_token_scope() {
    let mut m = MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: BTreeMap::new(),
    };
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.insert("en".into(), regional_config(Region::Jp));
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.clear();
    m.regions.insert("cn".into(), regional_config(Region::Cn));
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.clear();
    let jp = regional_config(Region::Jp);
    let en = regional_config(Region::En);
    // Even across regions, an external bearer cannot gain internal privileges.
    std::env::set_var(&en.internal_token_env, "public-jp");
    m.regions.insert("jp".into(), jp);
    m.regions.insert("en".into(), en);
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .prepare()
        .is_err());
    m.regions.get_mut("jp").unwrap().access_log = Some(Default::default());
    assert!(DeploymentConfig::Multi(Box::new(m.clone()))
        .validate()
        .is_err());
    m.regions.get_mut("jp").unwrap().access_log = None;
    m.regions.get_mut("jp").unwrap().listen = Some(m.listen);
    assert!(DeploymentConfig::Multi(Box::new(m)).validate().is_err());
    assert!(DeploymentConfig::parse(
        "listen: 127.0.0.1:9999\nregions: {}\nendpoint: https://example.com"
    )
    .is_err());
    let single =
        DeploymentConfig::parse(include_str!("../../../sirius-api-config.example.yaml")).unwrap();
    assert_eq!(single.single().unwrap().config.region, Region::Jp);
}

#[test]
fn deployment_tls_is_top_level_and_invalid_material_fails_preparation() {
    let root = tempfile::tempdir().unwrap();
    let tls = listener_tls_config(root.path());
    let mut region = regional_config(Region::Jp);
    region.tls = Some(tls.clone());
    let mut deployment = MultiConfig {
        logging: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        regions: BTreeMap::from([("jp".into(), region)]),
    };
    assert!(DeploymentConfig::Multi(Box::new(deployment.clone()))
        .validate()
        .is_err());
    deployment.regions.get_mut("jp").unwrap().tls = None;
    deployment.tls = Some(tls.clone());
    assert!(DeploymentConfig::Multi(Box::new(deployment.clone()))
        .prepare()
        .unwrap()
        .tls
        .is_some());
    std::fs::remove_file(tls.private_key_file).unwrap();
    assert!(DeploymentConfig::Multi(Box::new(deployment))
        .prepare()
        .is_err());
}

#[tokio::test]
async fn peer_deployment_is_opt_in_and_has_independent_region_credentials() {
    let mut cfg = regional_config(Region::Jp);
    let absent = DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap()
        .router;
    let request = peer_request(
        GameClient::new(cfg.game_settings())
            .unwrap()
            .identity()
            .unwrap(),
        json!({"type":"version"}),
    );
    assert_eq!(
        peer_send(absent, "peer", request.clone()).await.status(),
        404
    );
    let name = format!("SIRIUS_TEST_PEER_{}", uuid::Uuid::new_v4().simple());
    cfg.peer_token_env = Some(name.clone());
    for token in ["public-jp", "internal-jp", "fixture-cdn-secret", " "] {
        std::env::set_var(&name, token);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    std::env::set_var(&name, "dedicated-peer");
    let app = DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap()
        .router;
    assert_eq!(peer_send(app, "internal-jp", request).await.status(), 401);
    let mut hk = regional_config(Region::Hk);
    hk.peer_token_env = Some(name);
    let multi = MultiConfig {
        logging: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        regions: BTreeMap::from([("jp".into(), cfg), ("hk".into(), hk)]),
    };
    assert!(DeploymentConfig::Multi(Box::new(multi)).prepare().is_err());
}

#[tokio::test]
async fn node_routing_configuration_and_admin_scope_are_enforced_at_deployment() {
    let mut cfg = regional_config(Region::Jp);
    let target = routing_target("remote", "https://node.example.invalid".into(), 10);
    let token_env = target.token_env.clone();
    cfg.node_routing = Some(sirius_routing::Config {
        targets: vec![target],
        ..Default::default()
    });
    for bad in ["public-jp", "internal-jp", "fixture-cdn-secret"] {
        std::env::set_var(&token_env, bad);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    std::env::set_var(&token_env, "node-secret");
    let app = DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap()
        .router;
    for (token, status) in [("public-jp", 401), ("internal-jp", 200)] {
        let response = app
            .clone()
            .oneshot(
                Request::get("/internal/v1/nodes")
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            let value = body(response).await;
            assert_eq!(value["targets"][0]["name"], "local");
            assert!(!value.to_string().contains("node-secret"));
            assert!(!value.to_string().contains("example.invalid"));
        }
    }
    let mut hk = regional_config(Region::Hk);
    hk.node_routing = cfg.node_routing.clone();
    let deployment = MultiConfig {
        logging: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        regions: BTreeMap::from([("jp".into(), cfg.clone()), ("hk".into(), hk)]),
    };
    assert!(DeploymentConfig::Multi(Box::new(deployment))
        .prepare()
        .is_err());
    let mut routing = cfg.node_routing.take().unwrap();
    routing.targets.push(routing.targets[0].clone());
    assert!(routing.validate(Region::Jp).is_err());
    routing.targets.clear();
    routing.local_priority = None;
    assert!(routing.validate(Region::Jp).is_err());
}

#[tokio::test]
async fn master_sync_configuration_enforces_scope_policy_and_worker_assembly() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(dir.path().join("consumer"));
    cfg.master_sync =
        master_sync_config("https://owner.example.invalid".into(), dir.path().into()).master_sync;
    let base = cfg.master_sync.clone().unwrap();
    for origin in [
        "http://owner.example.invalid",
        "https://user:pass@owner.example.invalid",
        "https://owner.example.invalid/path",
        "https://owner.example.invalid/?secret=1",
        "https://owner.example.invalid/#fragment",
    ] {
        let mut policy = base.clone();
        policy.allow_http = false;
        policy.origin = origin.into();
        assert!(policy.validate().is_err());
    }
    for (interval, total, request) in [
        (59, 600, 60000),
        (86401, 600, 60000),
        (60, 0, 60000),
        (60, 3601, 60000),
        (60, 600, 99),
        (60, 600, 300001),
    ] {
        let mut policy = base.clone();
        policy.interval_seconds = interval;
        policy.timeout_seconds = total;
        policy.request_timeout_ms = request;
        assert!(policy.validate().is_err());
    }
    let mut missing = cfg.clone();
    missing.master_directory = None;
    assert!(missing.validate().is_err());
    // CN is reserved; Global sync is covered by global_master_pipeline_* tests.
    let mut wrong = cfg.clone();
    wrong.region = Region::Cn;
    assert!(wrong.validate().is_err());
    for token in ["internal-jp", "fixture-cdn-secret"] {
        std::env::set_var(&base.token_env, token);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    std::env::set_var(&base.token_env, "public-jp");
    let prepared = DeploymentConfig::Single(Box::new(cfg)).prepare().unwrap();
    assert_eq!(prepared.workers.syncers.len(), 1);
    assert!(prepared.workers.updaters.is_empty());
    assert!(!dir.path().join("consumer/CURRENT").exists());
}

#[test]
fn master_notification_configuration_and_deployment_separate_credentials() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(root.path().join("master"));
    cfg.master_notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let base = cfg.master_notify.clone().unwrap();
    for interval in [0, 9, 3601] {
        let mut bad = cfg.clone();
        bad.master_notify.as_mut().unwrap().interval_seconds = interval;
        assert!(bad.validate().is_err());
    }
    for count in [0, 17] {
        let mut bad = cfg.clone();
        bad.master_notify.as_mut().unwrap().targets = vec![base.targets[0].clone(); count];
        assert!(bad.validate().is_err());
    }
    let mut bad = cfg.clone();
    bad.master_directory = None;
    assert!(bad.validate().is_err());
    let mut bad = cfg.clone();
    bad.master_notify
        .as_mut()
        .unwrap()
        .targets
        .push(base.targets[0].clone());
    assert!(bad.validate().is_err());
    let mut bad = cfg.clone();
    bad.region = Region::Cn;
    assert!(bad.validate().is_err());
    let mut scope = Scope {
        region: Region::Hk,
        environment: "release".into(),
        platform: Platform::Android,
    };
    assert!(base.validate_policy(&scope).is_ok());
    scope.region = Region::Cn;
    assert!(base.validate_policy(&scope).is_err());
    for value in ["public-jp", "internal-jp", "fixture-cdn-secret"] {
        std::env::set_var(&base.targets[0].token_env, value);
        assert!(DeploymentConfig::Single(Box::new(cfg.clone()))
            .prepare()
            .is_err());
    }
    // Another profile's credentials are protected, even if unrelated to JP Master.
    let other = regional_config(Region::Hk);
    std::env::set_var(&base.targets[0].token_env, "internal-hk");
    assert!(separate(&[&cfg, &other]).is_err());
    std::env::set_var(&base.targets[0].token_env, "consumer-admin");
    let prepared = DeploymentConfig::Single(Box::new(cfg)).prepare().unwrap();
    assert_eq!(prepared.workers.notifiers.len(), 1);
    assert!(!root.path().join("master/CURRENT").exists());
}

#[test]
fn master_database_worker_config_and_credentials_are_scoped() {
    use sirius_master_pipeline::database_stage::Config as Policy;
    let mut cfg = regional_config(Region::Jp);
    let root = tempfile::tempdir().unwrap();
    cfg.master_directory = Some(root.path().into());
    let mut connection = master_database_config();
    connection.password_env = format!("SIRIUS_DB_SCOPE_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&connection.password_env, "separate-database-password");
    cfg.master_database = Some(Policy {
        connection: connection.clone(),
        interval_seconds: 10,
    });
    cfg.validate().unwrap();
    assert!(separate(&[&cfg]).is_ok());
    for interval in [0, 9, 86401] {
        let mut invalid = cfg.clone();
        invalid.master_database.as_mut().unwrap().interval_seconds = interval;
        assert!(invalid.validate().is_err());
    }
    let mut missing = cfg.clone();
    missing.master_directory = None;
    assert!(missing.validate().is_err());
    // Database publication is scope-keyed and region-agnostic; CN stays reserved.
    let mut global = cfg.clone();
    global.region = Region::En;
    assert!(global
        .master_database
        .as_ref()
        .unwrap()
        .validate(global.region, global.master_directory.as_deref())
        .is_ok());
    global.region = Region::Cn;
    assert!(global
        .master_database
        .as_ref()
        .unwrap()
        .validate(global.region, global.master_directory.as_deref())
        .is_err());
    let other = regional_config(Region::En);
    for name in [
        &cfg.api_token_env,
        &cfg.internal_token_env,
        &other.api_token_env,
    ] {
        std::env::set_var(&connection.password_env, std::env::var(name).unwrap());
        assert!(separate(&[&cfg, &other]).is_err());
    }
    std::env::set_var(&connection.password_env, "separate-database-password");
    let mut proxy = cfg.clone();
    let proxy_env = format!("SIRIUS_DB_PROXY_{}", uuid::Uuid::new_v4().simple());
    use base64::Engine;
    std::env::set_var(
        &proxy_env,
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:separate-database-password")
        ),
    );
    proxy.upstream.proxy_authorization_env = Some(proxy_env);
    assert!(separate(&[&cfg, &proxy]).is_err());
    let prepared = DeploymentConfig::Single(Box::new(cfg)).prepare().unwrap();
    assert_eq!(prepared.workers.database_publishers.len(), 1);
}

/// Git reads them only when it pushes, long after the start.
#[test]
fn a_deployment_is_refused_early_for_a_variable_of_its_git_remote() {
    let root = tempfile::tempdir().unwrap();
    let variable = TempEnv::new(
        "SIRIUS_GIT_EARLY",
        "Authorization: Bearer early-git-fixture",
    );
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(root.path().join("master"));
    let git = json!({
        "state_directory": root.path().join("git"),
        "remote": {
            "url": "https://git.example.invalid/master.git",
            "authorization_env": variable.name(),
        },
    });
    cfg.master_git = Some(serde_json::from_value(git).unwrap());
    let deployment = DeploymentConfig::Single(Box::new(cfg));
    let refusal = || deployment.prepare().err().map(|e| e.to_string());
    assert_eq!(refusal(), None);
    let name = variable.name().to_owned();
    let early = |reason| {
        let setting = "invalid configuration: master_git.remote.authorization_env";
        Some(format!("{setting}: environment variable {name} {reason}"))
    };
    let header = "must hold a whole header: Authorization: Basic or Bearer and one word";
    variable.set("not a header");
    assert_eq!(refusal(), early(header));
    drop(variable);
    assert_eq!(refusal(), early("is not set"));
    // The text alone is still a valid configuration.
    deployment.validate().unwrap();
}

#[test]
fn multi_region_master_publishers_validate_with_distinct_state() {
    let source = include_str!("../../../docs/examples/master-publisher.yaml");
    for (name, value) in [
        ("SIRIUS_JP_API_TOKEN", "publisher-public-jp"),
        ("SIRIUS_JP_INTERNAL_TOKEN", "publisher-internal-jp"),
        ("SIRIUS_HK_API_TOKEN", "publisher-public-hk"),
        ("SIRIUS_HK_INTERNAL_TOKEN", "publisher-internal-hk"),
        ("SIRIUS_EN_API_TOKEN", "publisher-public-en"),
        ("SIRIUS_EN_INTERNAL_TOKEN", "publisher-internal-en"),
        ("SIRIUS_KR_API_TOKEN", "publisher-public-kr"),
        ("SIRIUS_KR_INTERNAL_TOKEN", "publisher-internal-kr"),
        ("SIRIUS_JP_CDN_USERNAME", "publisher-cdn-user"),
        ("SIRIUS_JP_CDN_CREDENTIAL", "publisher-cdn-secret"),
        (
            "SIRIUS_MASTER_KEY_HEX",
            &(0..32).map(|i| format!("{i:02x}")).collect::<String>(),
        ),
        (
            "SIRIUS_MASTER_IV_HEX",
            &(32..64).map(|i| format!("{i:02x}")).collect::<String>(),
        ),
        (
            "SIRIUS_MASTER_GIT_JP_AUTHORIZATION",
            "Authorization: Bearer git-jp",
        ),
        (
            "SIRIUS_MASTER_GIT_HK_AUTHORIZATION",
            "Authorization: Bearer git-hk",
        ),
        (
            "SIRIUS_MASTER_GIT_EN_AUTHORIZATION",
            "Authorization: Bearer git-en",
        ),
        (
            "SIRIUS_MASTER_GIT_KR_AUTHORIZATION",
            "Authorization: Bearer git-kr",
        ),
    ] {
        std::env::set_var(name, value);
    }
    let deployment = DeploymentConfig::parse(source).unwrap();
    let DeploymentConfig::Multi(multi) = &deployment else {
        panic!("publisher example must be multi-region");
    };
    for (name, c) in &multi.regions {
        let update = c.master_update.as_ref().unwrap();
        let git = c.master_git.as_ref().unwrap();
        assert_eq!(git.layout, sirius_master_git::Layout::IndentedRoot);
        assert_eq!(git.branch, "main");
        let repository = name.as_str();
        assert_eq!(
            git.remote.as_ref().unwrap().url,
            format!("https://github.com/Srirus-Project/sirius-{repository}-master.git")
        );
        assert_eq!(
            update.cdn_authorization == sirius_net::authorization::CdnAuthorization::Basic,
            name == "jp"
        );
    }
    let prepared = deployment.prepare().unwrap();
    assert_eq!(prepared.workers.updaters.len(), 4);
    assert_eq!(prepared.workers.git_publishers.len(), 4);
    // Shared directories, remotes or Git credentials across regions are rejected.
    let mutate = |edit: &dyn Fn(&mut MultiConfig)| {
        let mut changed = multi.as_ref().clone();
        edit(&mut changed);
        DeploymentConfig::Multi(Box::new(changed))
    };
    let shared_directory = mutate(&|m| {
        let jp = m.regions["jp"].master_directory.clone();
        m.regions.get_mut("kr").unwrap().master_directory = jp;
    });
    assert!(shared_directory.validate().is_err());
    let shared_state = mutate(&|m| {
        let state = m.regions["en"]
            .master_git
            .as_ref()
            .unwrap()
            .state_directory
            .clone();
        m.regions
            .get_mut("hk")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .state_directory = state;
    });
    assert!(shared_state.validate().is_err());
    let state_is_snapshot = mutate(&|m| {
        let directory = m.regions["en"].master_directory.clone().unwrap();
        m.regions
            .get_mut("kr")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .state_directory = directory;
    });
    assert!(state_is_snapshot.validate().is_err());
    // Regions share one SDK session per identity, so one SDK state directory.
    let sdk_state = |hk: &str, en: &str| {
        let (hk, en) = (hk.to_owned(), en.to_owned());
        mutate(&move |m| {
            for (region, directory) in [("hk", &hk), ("en", &en)] {
                m.regions.get_mut(region).unwrap().global_login = Some(sirius_game::LoginConfig {
                    state_directory: Some(directory.into()),
                    ..Default::default()
                });
            }
        })
    };
    assert!(sdk_state("/data/sdk", "/data/sdk").validate().is_ok());
    assert!(sdk_state("/data/sdk", "/data/other").validate().is_err());
    let shared_remote = mutate(&|m| {
        let remote = m.regions["jp"].master_git.as_ref().unwrap().remote.clone();
        m.regions
            .get_mut("en")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .remote = remote;
    });
    assert!(shared_remote.validate().is_err());
    let shared_token = mutate(&|m| {
        m.regions
            .get_mut("kr")
            .unwrap()
            .master_git
            .as_mut()
            .unwrap()
            .remote
            .as_mut()
            .unwrap()
            .authorization_env = Some("SIRIUS_MASTER_GIT_EN_AUTHORIZATION".into());
    });
    shared_token.validate().unwrap();
    assert!(shared_token.prepare().is_err());
    let anonymous_jp = mutate(&|m| {
        let jp = m.regions.get_mut("jp").unwrap();
        let update = jp.master_update.as_mut().unwrap();
        update.cdn_authorization = sirius_net::authorization::CdnAuthorization::None;
        update.username_env = None;
        jp.cdn_credential_env.clear();
    });
    assert!(anonymous_jp.validate().is_err());
}
