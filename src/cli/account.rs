//! `global-account`: one-shot operations on the accounts of HK, EN and KR. Neither prints tokens or
//! retries.
use super::{print, Outcome};
use crate::{
    assembly,
    config::{self, DeploymentConfig, Profile},
};
use sirius_core::region::Region;
use sirius_global_sdk::{BootstrapOptions, OriginPolicy, DEFAULT_SDK_ORIGIN};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
};

const USAGE: &str = "usage: sirius-api-proxy global-account bootstrap --device DEVICE_FILE --identity IDENTITY_FILE --client-version VERSION [--sdk-origin ORIGIN] [--sdk-app-key-env NAME] [--create-sdk-guest]\n       sirius-api-proxy global-account verify --account NAME [--region hk|en|kr] [--show-player-id]";

pub async fn run(args: &[&str]) -> Outcome {
    let [command, options @ ..] = args else {
        return Err(USAGE.into());
    };
    let options = Options::parse(options)?;
    match *command {
        "bootstrap" => bootstrap(&options).await,
        "verify" => verify(&options).await,
        _ => Err(USAGE.into()),
    }
}

/// Creates an SDK guest identity, and only with `--create-sdk-guest`.
async fn bootstrap(options: &Options<'_>) -> Outcome {
    if options.any(&["--show-player-id", "--account", "--region"]) {
        return Err(USAGE.into());
    }
    let options = BootstrapOptions {
        device_file: options.required("--device")?.into(),
        identity_file: options.required("--identity")?.into(),
        sdk_origin: options
            .value("--sdk-origin")
            .unwrap_or(DEFAULT_SDK_ORIGIN)
            .into(),
        app_key_env: options
            .value("--sdk-app-key-env")
            .unwrap_or("SIRIUS_GLOBAL_SDK_APP_KEY")
            .into(),
        client_version: options.required("--client-version")?.into(),
        create_sdk_guest: options.any(&["--create-sdk-guest"]),
    };
    print(&sirius_global_sdk::bootstrap(&options, OriginPolicy::Official).await?)
}

/// SDK `cache.login` and PlayerLogin, once, for an account of the configuration of the service.
async fn verify(options: &Options<'_>) -> Outcome {
    if options.any(&[
        "--create-sdk-guest",
        "--device",
        "--identity",
        "--sdk-origin",
        "--sdk-app-key-env",
        "--client-version",
    ]) {
        return Err(USAGE.into());
    }
    let account = options.required("--account")?;
    let deployment = config::read_for_command()?;
    let region = region(&deployment, options.value("--region"))?;
    let (client, _hub) = assembly::for_command(&region)?;
    let summary = client
        .verify_global_account(account, options.any(&["--show-player-id"]))
        .await?;
    print(&summary)
}
/// The region that `name` selects. Only a configuration with one region needs no name.
fn region<'a>(
    deployment: &'a DeploymentConfig,
    name: Option<&str>,
) -> Result<Profile<'a>, Box<dyn Error>> {
    match (deployment, name) {
        (DeploymentConfig::Single(config), None) => Ok(Profile::alone(config)),
        (DeploymentConfig::Single(config), Some(name))
            if Region::from_config_name(name) == Some(config.region) =>
        {
            Ok(Profile::alone(config))
        }
        (DeploymentConfig::Single(_), Some(_)) => {
            Err("--region does not match the configuration".into())
        }
        (DeploymentConfig::Multi(_), Some(name)) => {
            let region = Region::from_config_name(name).ok_or("--region must be hk, en or kr")?;
            let mut configured = deployment.regions().into_iter();
            let found = configured.find(|profile| profile.config.region == region);
            Ok(found.ok_or("the region is not configured")?)
        }
        (DeploymentConfig::Multi(_), None) => {
            Err("--region is required for a multi-region configuration".into())
        }
    }
}

/// What follows the command, in any order, each at most once.
struct Options<'a> {
    values: BTreeMap<&'a str, &'a str>,
    flags: BTreeSet<&'a str>,
}
impl<'a> Options<'a> {
    fn parse(args: &[&'a str]) -> Result<Self, &'static str> {
        let mut values = BTreeMap::new();
        let mut flags = BTreeSet::new();
        let mut rest = args.iter().copied();
        while let Some(option) = rest.next() {
            let repeated = match option {
                "--create-sdk-guest" | "--show-player-id" => !flags.insert(option),
                "--device" | "--identity" | "--sdk-origin" | "--sdk-app-key-env" | "--account"
                | "--region" | "--client-version" => {
                    values.insert(option, rest.next().ok_or(USAGE)?).is_some()
                }
                _ => return Err(USAGE),
            };
            if repeated {
                return Err(USAGE);
            }
        }
        Ok(Self { values, flags })
    }
    fn value(&self, option: &str) -> Option<&'a str> {
        self.values.get(option).copied()
    }
    fn required(&self, option: &str) -> Result<&'a str, &'static str> {
        self.value(option).ok_or(USAGE)
    }
    fn any(&self, options: &[&str]) -> bool {
        options
            .iter()
            .any(|o| self.flags.contains(o) || self.values.contains_key(o))
    }
}
