//! What an operator reads when the environment or the protocol of a service does not fit its
//! configuration.

use crate::{
    assembly::{for_command, prepare_registry},
    config::{
        fixtures::{regional_config, registry_owner_config},
        Config, DeploymentConfig, MultiConfig, Profile,
    },
};
use sirius_core::region::Region;
use sirius_testkit::{capture::logged, env::TempEnv, protocol::copy_protocol_bundle};
use std::path::Path;

const HEADING: &str = "invalid configuration:";

fn several(regions: Vec<Config>) -> DeploymentConfig {
    let regions = regions.into_iter();
    DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: regions.map(|c| (c.region.name().into(), c)).collect(),
    }))
}
fn refusal(deployment: &DeploymentConfig) -> String {
    deployment.prepare().err().unwrap().to_string()
}

#[tokio::test]
async fn every_reason_against_a_variable_names_it_with_its_setting() {
    for (content, reason) in [
        (None, "is not set"),
        (Some(""), "is empty"),
        (
            Some("one-s3cret\nanother"),
            "cannot be used in an HTTP header",
        ),
        (Some("  "), "must not hold spaces alone"),
    ] {
        let variable = TempEnv::new("SIRIUS_DIAGNOSTICS", "").keep();
        match content {
            Some(content) => std::env::set_var(&variable, content),
            None => std::env::remove_var(&variable),
        }
        let mut hk = regional_config(Region::Hk);
        hk.api_token_env = variable.clone();
        let api = refusal(&several(vec![regional_config(Region::Jp), hk]));
        let said = format!("environment variable {variable} {reason}");
        assert_eq!(api, format!("{HEADING} regions.hk.api_token_env: {said}"));
        // The registry has one rule for every token, which spaces break as well.
        let reason = match content {
            Some("  ") => "must hold 1 to 4096 visible ASCII characters without spaces",
            _ => reason,
        };
        let mut config = registry_owner_config("http://127.0.0.1:9".into(), "master".into());
        config.owner.as_mut().unwrap().internal_token_env = variable.clone();
        let registry = prepare_registry(&config).err().unwrap().to_string();
        let said = format!("environment variable {variable} {reason}");
        let setting = "owner.internal_token_env";
        assert_eq!(registry, format!("{HEADING} {setting}: {said}"));
    }
}

#[tokio::test]
async fn everything_that_is_wrong_with_the_environment_is_told_at_once() {
    let mut jp = regional_config(Region::Jp);
    let mut hk = regional_config(Region::Hk);
    jp.api_token_env = "SIRIUS_DIAGNOSTICS_UNSET_ONE".into();
    hk.peer_token_env = Some("SIRIUS_DIAGNOSTICS_UNSET_TWO".into());
    // Somebody has pasted the token itself. A name would not have such a form.
    hk.internal_token_env = "0123456789abcdef0123456789abcdef".into();
    let shared = std::env::var(&jp.internal_token_env).unwrap();
    std::env::set_var(&hk.api_token_env, &shared);
    let refused = refusal(&several(vec![jp, hk]));
    let expected = "invalid configuration:
regions.hk.internal_token_env: the environment variable is not set; what the setting names is not \
shown because it does not look like the name of a variable
regions.hk.peer_token_env: environment variable SIRIUS_DIAGNOSTICS_UNSET_TWO is not set
regions.jp.api_token_env: environment variable SIRIUS_DIAGNOSTICS_UNSET_ONE is not set
regions.jp.internal_token_env: must not hold the same credential as regions.hk.api_token_env";
    assert_eq!(refused, expected);
    assert!(!refused.contains(&shared));
}

/// The region works without them until something needs the CDN, and it always has.
#[tokio::test]
async fn an_unset_variable_for_the_cdn_only_warns() {
    let config = regional_config(Region::En);
    let deployment = DeploymentConfig::Single(Box::new(config));
    let (prepared, lines) = logged(async { deployment.prepare().is_ok() }).await;
    assert!(prepared);
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in [
        "WARN",
        "credential_unavailable",
        "cdn_credential_env",
        "UNSET_FIXTURE_CDN is not set",
    ] {
        assert!(lines[0].contains(part), "{part} is missing: {}", lines[0]);
    }
}

#[tokio::test]
async fn a_broken_bundle_is_told_with_its_region_its_file_and_the_reason() {
    let bundle = copy_protocol_bundle();
    let mut hk = regional_config(Region::Hk);
    hk.protocol_directory = Some(bundle.path().into());
    let regions = || vec![regional_config(Region::Jp), hk.clone()];
    let start = "invalid configuration: regions.hk.protocol_directory: ";
    // The bundle is that of JP.
    assert_eq!(
        refusal(&several(regions())),
        format!("{start}the bundle belongs to the family jp, not to global")
    );
    std::fs::write(bundle.path().join("bundle.json"), "{").unwrap();
    let refused = refusal(&several(regions()));
    let manifest = format!("{start}bundle.json is not valid: ");
    assert!(refused.starts_with(&manifest), "{refused}");
    std::fs::remove_file(bundle.path().join("bundle.json")).unwrap();
    let refused = refusal(&several(regions()));
    let missing = format!("{start}bundle.json cannot be read: ");
    assert!(refused.starts_with(&missing), "{refused}");
    // A command says the same.
    let refused = for_command(&Profile::alone(&hk)).err().unwrap().to_string();
    assert!(
        refused.starts_with(&missing.replace("regions.hk.", "")),
        "{refused}"
    );
}

#[tokio::test]
async fn the_default_bundle_is_that_of_the_region_and_a_replaced_one_is_told() {
    let replaced = |line: &String| line.contains("protocol_directory_replaced");
    for region in [Region::Jp, Region::Hk, Region::En, Region::Kr] {
        let mut config = regional_config(region);
        assert_eq!(config.protocol_directory, None);
        let default = config.protocol_path();
        assert_eq!(default.ends_with("sirius/1.0.4"), region == Region::Jp);
        let prepare = |config: &Config| {
            let deployment = DeploymentConfig::Single(Box::new(config.clone()));
            logged(async move { deployment.prepare().map(drop).unwrap() })
        };
        assert!(!prepare(&config).await.1.iter().any(replaced));
        // Naming its own bundle is nothing to tell either.
        config.protocol_directory = Some(default.clone());
        assert!(!prepare(&config).await.1.iter().any(replaced));
        config.protocol_directory = Some(sirius_game::DEFAULT_PROTOCOL_DIRECTORY.into());
        assert_eq!(
            config.protocol_path(),
            default,
            "the bundle of JP is of no use"
        );
        let told = prepare(&config).await.1;
        let told: Vec<_> = told.iter().filter(|line| replaced(line)).collect();
        assert_eq!(told.len(), usize::from(region != Region::Jp));
        for line in told {
            assert!(line.contains(region.name()) && line.contains("WARN"));
            assert!(Path::new(&default).is_relative() && line.contains(default.to_str().unwrap()));
        }
    }
}
