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

use serde::Serialize;
use sirius_telemetry::Config as Logging;

/// How a command ends. The program prints an error in its debug form on stderr.
pub type Outcome = Result<(), Box<dyn std::error::Error>>;

/// For arguments that belong to no command, and for `master-import`.
pub const USAGE: &str = "usage: sirius-api-proxy [master-update | master-sync | master-import ENCRYPTED_DIRECTORY OUTPUT_DIRECTORY [--resource-version VERSION] [--region jp|hk|en|kr] | asset-dispatch-status STATE_DIRECTORY | asset-dispatch-adopt STATE_DIRECTORY DISPATCH_KEY JOB_UUID]";

/// The log of a command. The service, `master-update` and `master-sync` take the `logging` section of
/// their configuration, every other command the defaults. `registry-serve` has a file of its own.
pub fn logging(args: &[&str]) -> std::io::Result<Logging> {
    let configured = matches!(args, [] | ["master-update"] | ["master-sync"]);
    let path = configured.then(crate::config::config_path);
    Logging::from_file(path.as_deref())
}

pub fn version() -> Outcome {
    println!("sirius-api-proxy {}", crate::config::VERSION);
    Ok(())
}

fn print(result: &impl Serialize) -> Outcome {
    println!("{}", serde_json::to_string(result)?);
    Ok(())
}
