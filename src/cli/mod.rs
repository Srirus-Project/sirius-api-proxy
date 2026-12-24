//! The commands of the program, one module for each group. `main.rs` chooses the function; it checks
//! its arguments, does the work and prints its result, if it has one, as a line of JSON on stdout.

pub mod account;
pub mod database;
pub mod dispatch;
pub mod git;
pub mod master;
pub mod registry;
pub mod serve;
mod service;
#[cfg(test)]
mod tests;

use crate::config::{config_path, read_logging};
use serde::Serialize;
use sirius_core::{error::with_causes, problems::ConfigProblems};
use sirius_telemetry::Config as Logging;
use std::error::Error;

/// How a command ends. The program prints the text of an error on stderr, see [`describe`].
pub type Outcome = Result<(), Box<dyn Error>>;

/// For arguments that belong to no command, and for `master-import`.
pub const USAGE: &str = "usage: sirius-api-proxy [master-update | master-sync | master-import ENCRYPTED_DIRECTORY OUTPUT_DIRECTORY [--resource-version VERSION] [--region jp|hk|en|kr] | asset-dispatch-status STATE_DIRECTORY | asset-dispatch-adopt STATE_DIRECTORY DISPATCH_KEY JOB_UUID]";

/// The log of a command. The service, `master-update` and `master-sync` take the `logging` section of
/// their configuration, every other command the defaults. `registry-serve` has a file of its own.
pub fn logging(args: &[&str]) -> Result<Logging, Box<dyn Error>> {
    match args {
        [] | ["master-update"] | ["master-sync"] => Ok(read_logging(&config_path())?),
        _ => Ok(Logging::default()),
    }
}

/// What an operator reads about a failure: its text with that of its causes. Settings that cannot be
/// used have a line each.
pub fn describe(error: &(dyn Error + 'static)) -> String {
    with_causes(error)
}
/// The same for the application log, while it is open. An event is cut after 1024 bytes, so every
/// setting has one of its own.
pub fn log_failure(error: &(dyn Error + 'static)) {
    let mut cause = Some(error);
    let mut settings = None;
    while let (Some(error), None) = (cause, settings) {
        settings = error.downcast_ref::<ConfigProblems>();
        cause = error.source();
    }
    for problem in settings.into_iter().flat_map(ConfigProblems::iter) {
        tracing::error!(
            error_code = "invalid_configuration",
            setting = problem.path(),
            "{}",
            problem.message()
        );
    }
    tracing::error!(
        error_code = "operation_failed",
        "Sirius API Proxy stopped with an error"
    );
}

pub fn version() -> Outcome {
    println!("sirius-api-proxy {}", crate::config::VERSION);
    Ok(())
}

fn print(result: &impl Serialize) -> Outcome {
    println!("{}", serde_json::to_string(result)?);
    Ok(())
}
