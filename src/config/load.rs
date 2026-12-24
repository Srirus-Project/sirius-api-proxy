//! Where the configuration files are, and how a text becomes a configuration.
use super::{
    warn_deprecated_alias,
    yaml::{self, Fault},
    DeploymentConfig,
};
use serde::{de::DeserializeOwned, Deserialize};
use sirius_core::problems::{collect, ConfigProblems, Problems};
use sirius_master_db::Import;
use std::{
    error::Error,
    fmt,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
use yaml_serde::Value;

/// Of the files beside the one of the service: those are written by hand and short.
const SHORT: u64 = 65_536;

/// The file with the configuration of the service. Its commands read the same one.
pub(crate) fn config_path() -> PathBuf {
    std::env::var("SIRIUS_CONFIG_PATH")
        .unwrap_or_else(|_| "sirius-api-config.yaml".into())
        .into()
}

/// The configuration of the service, judged by its text alone.
pub(crate) fn read() -> Result<DeploymentConfig, LoadError> {
    let path = config_path();
    let text = std::fs::read_to_string(&path).map_err(Refusal::Unreadable);
    let deployment = text.and_then(|text| DeploymentConfig::parse(&text));
    let deployment = deployment.map_err(|refusal| refusal.of(&path))?;
    warn_deprecated_alias();
    Ok(deployment)
}
/// The same for a command, together with the variables that Git reads itself.
pub(crate) fn read_for_command() -> Result<DeploymentConfig, LoadError> {
    let deployment = read()?;
    let usable = deployment.check_environment();
    usable.map_err(|problems| Refusal::Settings(problems).of(&config_path()))?;
    Ok(deployment)
}
/// The section `logging` in the file of the service. The rest is left to [`read`], which can already
/// write to the log.
pub(crate) fn read_logging(path: &Path) -> Result<sirius_telemetry::Config, LoadError> {
    let text = std::fs::read_to_string(path).map_err(Refusal::Unreadable);
    let logging = text.and_then(|text| logging(&text));
    logging.map_err(|refusal| refusal.of(path))
}
/// The configuration of a standalone registry, judged by its text alone.
pub(crate) fn read_registry(path: &Path) -> Result<sirius_registry::Config, LoadError> {
    read_short(path, sirius_registry::Config::check)
}
/// What the commands for a database work with, together with its password.
pub(crate) fn read_import(path: &Path) -> Result<Import, LoadError> {
    let import = read_short(path, |import: &Import, problems| {
        problems.within("database", |problems| {
            import.database.check(problems);
            import.database.check_environment(problems);
        });
    });
    warn_deprecated_alias();
    import
}
/// A file of one command, whose content `check` judges.
fn read_short<T: DeserializeOwned>(
    path: &Path,
    check: impl FnOnce(&T, &mut Problems),
) -> Result<T, LoadError> {
    let content = short(path).and_then(|content| {
        collect(|problems| check(&content, problems)).map_err(Refusal::Settings)?;
        Ok(content)
    });
    content.map_err(|refusal| refusal.of(path))
}

impl DeploymentConfig {
    /// Judges the text alone. See [`Self::check_environment`].
    pub(crate) fn parse(text: &str) -> Result<Self, Refusal> {
        let value: Value = yaml_serde::from_str(text).map_err(Refusal::syntax)?;
        // Select explicitly so a malformed multi-region file never falls back to JP.
        let config = if value.get("regions").is_some() {
            Self::Multi(typed(value, text)?)
        } else {
            Self::Single(typed(value, text)?)
        };
        config.validate().map_err(Refusal::Settings)?;
        Ok(config)
    }
}
fn logging(text: &str) -> Result<sirius_telemetry::Config, Refusal> {
    #[derive(Deserialize)]
    struct Root {
        #[allow(dead_code)]
        logging: Option<sirius_telemetry::Config>,
    }
    let value: Value = yaml_serde::from_str(text).map_err(Refusal::syntax)?;
    let config: sirius_telemetry::Config = match value.get("logging") {
        Some(section) if !section.is_null() => yaml_serde::from_value(section.clone())
            .map_err(|error| Refusal::section::<Root>(error, text))?,
        _ => Default::default(),
    };
    let judged = collect(|problems| super::validate::check_logging(problems, &config));
    judged.map_err(Refusal::Settings)?;
    Ok(config)
}
fn short<T: DeserializeOwned>(path: &Path) -> Result<T, Refusal> {
    let mut bytes = Vec::new();
    let file = File::open(path).map_err(Refusal::Unreadable)?;
    let read = file.take(SHORT + 1).read_to_end(&mut bytes);
    read.map_err(Refusal::Unreadable)?;
    if bytes.len() as u64 > SHORT {
        return Err(Refusal::TooLong);
    }
    yaml_serde::from_slice(&bytes).map_err(|error| {
        // Both kinds of mistakes come from the same call. What is no YAML is none without a type too.
        match yaml_serde::from_slice::<Value>(&bytes) {
            Err(error) => Refusal::syntax(error),
            Ok(_) => Refusal::Section(yaml::section(&error)),
        }
    })
}
/// `value` as the type of its configuration; `text` is where it comes from.
fn typed<T: DeserializeOwned>(value: Value, text: &str) -> Result<T, Refusal> {
    yaml_serde::from_value(value).map_err(|error| Refusal::section::<T>(error, text))
}

/// Why a text is no configuration.
#[derive(Debug)]
pub(crate) enum Refusal {
    Unreadable(io::Error),
    TooLong,
    Syntax(Fault),
    Section(Fault),
    Settings(ConfigProblems),
}
impl Refusal {
    fn syntax(error: yaml_serde::Error) -> Self {
        Self::Syntax(yaml::syntax(&error))
    }
    /// `error` decides, but a value has no lines. `text` is read again as the same type, only for the
    /// place of the mistake: that reading is more lenient and may find none.
    fn section<T: DeserializeOwned>(error: yaml_serde::Error, text: &str) -> Self {
        let located = yaml_serde::from_str::<T>(text).err();
        Self::Section(yaml::section(&located.unwrap_or(error)))
    }
    fn of(self, file: &Path) -> LoadError {
        LoadError {
            file: file.into(),
            refusal: self,
        }
    }
}
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(cause) => write!(f, "the file cannot be read: {cause}"),
            Self::TooLong => write!(f, "the file is longer than {SHORT} bytes"),
            Self::Syntax(fault) => write!(f, "the file is not valid YAML: {fault}"),
            Self::Section(fault) => fault.fmt(f),
            Self::Settings(problems) => problems.fmt(f),
        }
    }
}
/// A configuration file that cannot be used, with its path as the operator gave it.
#[derive(Debug)]
pub(crate) struct LoadError {
    file: PathBuf,
    refusal: Refusal,
}
impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = self.file.display();
        match &self.refusal {
            Refusal::Settings(problems) => {
                write!(
                    f,
                    "invalid configuration {file}:{}",
                    problems.under_heading()
                )
            }
            refusal => write!(f, "invalid configuration {file}: {refusal}"),
        }
    }
}
impl Error for LoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.refusal {
            Refusal::Settings(problems) => Some(problems),
            _ => None,
        }
    }
}
