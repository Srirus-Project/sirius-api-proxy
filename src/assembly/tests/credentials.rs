//! What the rules about credentials refuse when a service is prepared.

#[cfg(unix)]
use crate::{
    assembly::fixtures::separate,
    config::{
        fixtures::{publication_hub, regional_config},
        DeploymentConfig,
    },
};
use crate::{
    assembly::{prepare_registry, prepare_registry_behind},
    config::fixtures::{master_database_config, notification_policy, registry_owner_config},
};
#[cfg(unix)]
use sirius_core::region::Region;
use sirius_http::metrics;
use sirius_master::{admission::Gate, fixtures::registry_fixture};
#[cfg(unix)]
use sirius_master_pipeline::git_stage;
use sirius_master_pipeline::notify;
use sirius_testkit::env::TempEnv;

#[cfg(unix)]
#[test]
fn master_git_worker_rejects_credential_scope_reuse_and_invalid_configuration() {
    use base64::Engine;
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(Region::Jp);
    let name = format!("SIRIUS_GIT_WORKER_{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source);
    cfg.master_git = Some(git_stage::Config {
        layout: Default::default(),
        branch: sirius_master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(sirius_master_git::Remote {
            proxy_url_env: None,
            url: "https://git.example/repo.git".into(),
            authorization_env: Some(name.clone()),
            allow_file: false,
            allow_http: false,
        }),
    });
    for value in [
        "Authorization: Bearer public-jp".to_owned(),
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:internal-jp")
        ),
        "Authorization: Basic malformed".to_owned(),
    ] {
        std::env::set_var(&name, value);
        assert!(separate(&[&cfg]).is_err());
    }
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    assert!(separate(&[&cfg]).is_ok());
    assert!(cfg.validate().is_ok());
    let mut other = regional_config(Region::En);
    let other_name = format!("SIRIUS_GIT_OTHER_{}", uuid::Uuid::new_v4().simple());
    other.master_git = cfg.master_git.clone();
    other
        .master_git
        .as_mut()
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .authorization_env = Some(other_name.clone());
    std::env::set_var(
        &other_name,
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:independent-git-fixture")
        ),
    );
    assert!(separate(&[&cfg, &other]).is_err());
    other.master_git = None;
    std::env::set_var(&name, "Authorization: Bearer internal-en");
    assert!(separate(&[&cfg, &other]).is_err());
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    std::env::remove_var(other_name);
    cfg.master_git.as_mut().unwrap().interval_seconds = 86401;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 9;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 10;
    let hub = publication_hub(&cfg);
    for (timeout, valid) in [(9, false), (10, true), (600, true), (601, false)] {
        cfg.master_git.as_mut().unwrap().timeout_seconds = timeout;
        assert_eq!(cfg.validate().is_ok(), valid, "{timeout}");
        let deployment = DeploymentConfig::Single(Box::new(cfg.clone()));
        assert_eq!(deployment.prepare().is_ok(), valid, "{timeout}");
        assert_eq!(
            git_stage::Worker::new(cfg.git_settings().unwrap(), hub.clone()).is_ok(),
            valid,
            "{timeout}"
        );
    }
    cfg.master_git.as_mut().unwrap().timeout_seconds = 120;
    cfg.master_directory = None;
    assert!(cfg.validate().is_err());
    std::env::remove_var(name);
}

#[tokio::test]
async fn a_registry_shares_a_credential_only_between_its_consumers() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = registry_owner_config("http://127.0.0.1:9".into(), root.path().into());
    let mut connection = master_database_config();
    connection.password_env = TempEnv::new("SIRIUS_REGISTRY_DATABASE", "").keep();
    let mut consumers = notification_policy("http://127.0.0.1:9".into());
    let mut second = notification_policy("http://127.0.0.1:10".into()).targets;
    second[0].name = "second".into();
    consumers.targets.append(&mut second);
    let owner = cfg.owner.as_mut().unwrap();
    owner.staging_directory = Some(root.path().join("staging"));
    let metrics = TempEnv::new("SIRIUS_REGISTRY_METRICS", "").keep();
    let notify = TempEnv::new("SIRIUS_REGISTRY_NOTIFY", "").keep();
    owner.internal_token_envs.master_notify = Some(notify.clone());
    let variables = [
        cfg.token_env.clone(),
        owner.internal_token_env.clone(),
        owner.source.as_ref().unwrap().token_env.clone(),
        connection.password_env.clone(),
        consumers.targets[0].token_env.clone(),
        consumers.targets[1].token_env.clone(),
        metrics.clone(),
        notify,
    ];
    let settings = [
        "token_env",
        "owner.internal_token_env",
        "owner.source.token_env",
        "backend.connection.password_env",
        "notify.targets[0].token_env",
        "notify.targets[1].token_env",
        "metrics.token_env",
        "owner.internal_token_envs.master_notify",
    ];
    cfg.backend = sirius_registry::Backend::Postgres { connection };
    cfg.notify = Some(consumers);
    cfg.metrics = Some(metrics::Config { token_env: metrics });
    let prepare = |cfg| prepare_registry_behind(cfg, Gate::tables(), |_| Ok(()));
    for (i, name) in variables.iter().enumerate() {
        std::env::set_var(name, format!("secret-{i}"));
    }
    prepare(&cfg).map(|_| ()).unwrap();
    for (i, own) in variables.iter().enumerate() {
        for other in 0..i {
            std::env::set_var(own, format!("secret-{other}"));
            let refused = prepare(&cfg).err().map(|error| error.to_string());
            if (other, i) == (4, 5) {
                assert_eq!(refused, None);
                continue;
            }
            let refused = refused.unwrap();
            let both = [settings[i], settings[other]];
            assert!(both.iter().all(|s| refused.contains(s)), "{refused}");
            assert!(refused.contains("must not hold the same credential as"));
        }
        std::env::set_var(own, format!("secret-{i}"));
    }
}

/// The database of the test above is not what makes the difference.
#[tokio::test]
async fn a_registry_of_files_keeps_the_token_of_its_owner_apart() {
    let root = tempfile::tempdir().unwrap();
    let cfg = registry_owner_config("http://127.0.0.1:9".into(), root.path().into());
    assert!(prepare_registry(&cfg).is_ok());
    let admin = &cfg.owner.as_ref().unwrap().internal_token_env;
    std::env::set_var(admin, "registry-read");
    assert!(prepare_registry(&cfg).is_err());
}

#[test]
fn registry_notification_credentials_are_separate_and_policy_is_bounded() {
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("https://owner.example.invalid".into(), source);
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(
        "https://consumer.example.invalid".into(),
    ));
    assert!(prepare_registry(&cfg).unwrap().notifier.is_some());
    let target_env = cfg.notify.as_ref().unwrap().targets[0].token_env.clone();
    for reused in ["registry-read", "registry-admin"] {
        std::env::set_var(&target_env, reused);
        assert!(prepare_registry(&cfg).is_err(), "{reused} must be rejected");
    }
    let mut with_source = registry_owner_config(
        "https://owner.example.invalid".into(),
        std::path::PathBuf::from("unused"),
    );
    with_source.notify = cfg.notify.clone();
    std::env::set_var(&target_env, "owner-read");
    assert!(prepare_registry(&with_source).is_err());
    std::env::set_var(&target_env, "consumer-admin");
    for change in [
        |p: &mut notify::Config| p.interval_seconds = 9,
        |p: &mut notify::Config| p.request_timeout_ms = 30_001,
        |p: &mut notify::Config| p.targets.clear(),
        |p: &mut notify::Config| p.targets[0].origin = "ftp://consumer.example.invalid".into(),
        |p: &mut notify::Config| {
            let copy = p.targets[0].clone();
            p.targets.push(copy)
        },
    ] {
        let mut bad = cfg.clone();
        change(bad.notify.as_mut().unwrap());
        assert!(prepare_registry(&bad).is_err());
    }
    let parsed: Result<sirius_registry::Config, _> = yaml_serde::from_str(
        "listen: 127.0.0.1:0\ntoken_env: X\nscope: {region: jp, environment: production, platform: Android}\nbackend: {kind: files, directory: m}\nnotify: {targets: [], unknown: 1}\n",
    );
    assert!(parsed.is_err());
}
