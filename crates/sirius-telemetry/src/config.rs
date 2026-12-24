//! The `logging` section of a service.
use crate::sink::{Format, Output};
use serde::Deserialize;
use std::io;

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
    #[serde(deserialize_with = "crate::sink::output")]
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
    /// The settings of this section that [`Self::validate`] refuses, each with the reason. The
    /// program has a type for these pairs, which this crate does not know.
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        let faults = self.output.faults(self.queue_capacity).into_iter();
        faults
            .map(|fault| (fault.setting(), fault.to_string()))
            .collect()
    }
}
