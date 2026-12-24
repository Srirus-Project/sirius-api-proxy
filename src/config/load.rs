//! Where the configuration of the service is, and how its text becomes a [`DeploymentConfig`].
use super::{warn_deprecated_alias, DeploymentConfig};
use std::{error::Error, path::PathBuf};

/// The file with the configuration of the service. Its commands read the same one.
pub(crate) fn config_path() -> PathBuf {
    std::env::var("SIRIUS_CONFIG_PATH")
        .unwrap_or_else(|_| "sirius-api-config.yaml".into())
        .into()
}

/// The configuration of the service, as far as it can be judged before anything is built.
pub(crate) fn read() -> Result<DeploymentConfig, Box<dyn Error>> {
    let deployment = DeploymentConfig::parse(&std::fs::read_to_string(config_path())?)?;
    deployment.check_environment()?;
    warn_deprecated_alias();
    Ok(deployment)
}

impl DeploymentConfig {
    /// Judges the text alone. See [`Self::check_environment`].
    pub fn parse(text: &str) -> Result<Self, Box<dyn Error>> {
        // Select explicitly so a malformed multi-region file never falls back to JP.
        let value: yaml_serde::Value = yaml_serde::from_str(text)?;
        let config = if value.get("regions").is_some() {
            Self::Multi(yaml_serde::from_value(value)?)
        } else {
            Self::Single(yaml_serde::from_value(value)?)
        };
        config.validate()?;
        Ok(config)
    }
}
