//! Chooses the command. Everything that a command does is in `sirius_api_proxy::cli`.
use sirius_api_proxy::cli::{self, account, database, dispatch, git, master, registry, serve};
use std::process::ExitCode;

/// The allocator of musl has one lock for all threads, which limits the requests a second.
/// docs/MEASUREMENTS.md has the numbers and the settings of the image.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[tokio::main]
async fn main() -> ExitCode {
    sirius_http::health::mark_started();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // The log is complete before the last word on stderr.
    match logged(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {}", cli::describe(&*error));
            ExitCode::FAILURE
        }
    }
}

async fn logged(args: &[&str]) -> cli::Outcome {
    // The log of the registry is in the file that this command names.
    if let ["registry-serve", rest @ ..] = args {
        return registry::serve(rest).await;
    }
    let _logging = cli::logging(args)?.init()?;
    let result = run(args).await;
    if let Err(error) = &result {
        cli::log_failure(&**error);
    }
    result
}

async fn run(args: &[&str]) -> cli::Outcome {
    match args {
        [] => serve::run().await,
        ["--version"] => cli::version(),
        ["master-update"] => master::update().await,
        ["master-sync"] => master::sync().await,
        ["master-import", rest @ ..] => master::import(rest),
        ["master-git-commit", rest @ ..] => git::commit(rest).await,
        ["master-git-push", rest @ ..] => git::push(rest).await,
        ["master-git-adopt", rest @ ..] => git::adopt(rest).await,
        ["master-db-import", rest @ ..] => database::import(rest).await,
        ["master-db-migrate", rest @ ..] => database::migrate(rest).await,
        ["asset-dispatch-status", rest @ ..] => dispatch::status(rest),
        ["asset-dispatch-adopt", rest @ ..] => dispatch::adopt(rest),
        ["asset-dispatch-archive", rest @ ..] => dispatch::archive(rest),
        ["asset-dispatch-entry", rest @ ..] => dispatch::entry(rest),
        ["global-account", rest @ ..] => account::run(rest).await,
        _ => Err(cli::USAGE.into()),
    }
}
