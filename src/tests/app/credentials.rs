//! Which credentials may be the same.

#[cfg(unix)]
use crate::{
    config::credentials,
    deployment::DeploymentConfig,
    region::Region,
    tests::support::{publication_hub, regional_config, registry_fixture},
};

#[cfg(unix)]
#[test]
fn master_git_worker_rejects_credential_scope_reuse_and_invalid_configuration() {
    use base64::Engine;
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(Region::Jp);
    let name = format!("SIRIUS_GIT_WORKER_{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source);
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: crate::master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(crate::master_git::Remote {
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
        assert!(credentials::git(&[&cfg]).is_err());
    }
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    assert!(credentials::git(&[&cfg]).is_ok());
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
    assert!(credentials::git(&[&cfg, &other]).is_err());
    other.master_git = None;
    std::env::set_var(&name, "Authorization: Bearer internal-en");
    assert!(credentials::git(&[&cfg, &other]).is_err());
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
            crate::master_git_worker::Worker::new(cfg.git_settings().unwrap(), hub.clone()).is_ok(),
            valid,
            "{timeout}"
        );
    }
    cfg.master_git.as_mut().unwrap().timeout_seconds = 120;
    cfg.master_directory = None;
    assert!(cfg.validate().is_err());
    std::env::remove_var(name);
}
