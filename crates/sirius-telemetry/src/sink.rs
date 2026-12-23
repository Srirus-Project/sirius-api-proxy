//! Where a log is written: standard output, standard error or a file with rotation, always behind a
//! bounded queue. The application log and the access log share it, each with its own configuration.
use serde::Deserialize;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};
use tracing_appender::{
    non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard},
    rolling,
};

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Json,
    Text,
}
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rotation {
    Never,
    Hourly,
    #[default]
    Daily,
}
#[derive(Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Output {
    Stdout {},
    Stderr {},
    File {
        path: PathBuf,
        #[serde(default)]
        rotation: Rotation,
        #[serde(default = "max_files")]
        max_files: usize,
    },
}
impl Default for Output {
    fn default() -> Self {
        Self::Stdout {}
    }
}
fn max_files() -> usize {
    7
}

/// Why an output cannot be used. It names no path, and each log reports it as an error of its own
/// configuration section.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("the queue of a log holds 1 to 65536 records")]
    QueueCapacity,
    #[error("the path of a log ends in a file name")]
    FileName,
    #[error("a log keeps 1 to 3650 files")]
    MaxFiles,
    #[error("the log file cannot be opened")]
    Open,
}

impl Output {
    /// Checks the output and the number of records that may wait for it, without opening anything.
    pub fn validate(&self, queue_capacity: usize) -> Result<(), Error> {
        if !(1..=65536).contains(&queue_capacity) {
            return Err(Error::QueueCapacity);
        }
        if let Self::File {
            path, max_files, ..
        } = self
        {
            file_name(path)?;
            if !(1..=3650).contains(max_files) {
                return Err(Error::MaxFiles);
            }
        }
        Ok(())
    }
    /// Checks and opens the output. A full queue drops records and counts them instead of blocking
    /// the writer; dropping the guard writes what is still queued.
    pub fn open(&self, queue_capacity: usize) -> Result<(NonBlocking, WorkerGuard), Error> {
        self.validate(queue_capacity)?;
        Ok(NonBlockingBuilder::default()
            .buffered_lines_limit(queue_capacity)
            .lossy(true)
            .finish(self.writer()?))
    }
    fn writer(&self) -> Result<Box<dyn Write + Send>, Error> {
        Ok(match self {
            Self::Stdout {} => Box::new(io::stdout()) as Box<dyn Write + Send>,
            Self::Stderr {} => Box::new(io::stderr()),
            Self::File {
                path,
                rotation,
                max_files,
            } => {
                let directory = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let rotation = match rotation {
                    Rotation::Never => rolling::Rotation::NEVER,
                    Rotation::Hourly => rolling::Rotation::HOURLY,
                    Rotation::Daily => rolling::Rotation::DAILY,
                };
                Box::new(
                    rolling::Builder::new()
                        .rotation(rotation)
                        .filename_prefix(file_name(path)?)
                        .max_log_files(*max_files)
                        .build(directory)
                        .map_err(|_| Error::Open)?,
                )
            }
        })
    }
}
fn file_name(path: &Path) -> Result<&str, Error> {
    path.file_name()
        .and_then(|p| p.to_str())
        .ok_or(Error::FileName)
}
