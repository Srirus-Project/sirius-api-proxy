//! The `logging` section of a service.
use crate::sink::{Format, Output};
use serde::Deserialize;
use std::{io, path::Path};

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Off,
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}
impl Level {
    pub(crate) fn accepts(self, level: &tracing::Level) -> bool {
        match self {
            Self::Off => false,
            Self::Error => *level == tracing::Level::ERROR,
            Self::Warn => *level <= tracing::Level::WARN,
            Self::Info => *level <= tracing::Level::INFO,
            Self::Debug => *level <= tracing::Level::DEBUG,
            Self::Trace => true,
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub level: Level,
    pub format: Format,
    pub output: Output,
    pub queue_capacity: usize,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            level: Level::Info,
            format: Format::Text,
            output: Output::Stderr {},
            queue_capacity: 4096,
        }
    }
}
pub(crate) fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid application log configuration",
    )
}
impl Config {
    pub fn validate(&self) -> io::Result<()> {
        self.output
            .validate(self.queue_capacity)
            .map_err(|_| invalid())
    }
    /// CLI bootstrap reads only the root logging section; the command validates the full config.
    pub fn from_file(path: Option<&Path>) -> io::Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let value: yaml_serde::Value =
            yaml_serde::from_str(&std::fs::read_to_string(path).map_err(|_| invalid())?)
                .map_err(|_| invalid())?;
        let config = match value.get("logging") {
            Some(value) if !value.is_null() => {
                yaml_serde::from_value(value.clone()).map_err(|_| invalid())?
            }
            _ => Self::default(),
        };
        config.validate()?;
        Ok(config)
    }
}
