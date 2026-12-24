//! Bounded execution of the Git program. No error carries arguments or output.
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

use std::{ffi::OsString, path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// The longest time that one command may be given.
const MAX_TIME: Duration = Duration::from_secs(600);
const MAX_INPUT: usize = 4 * 1024 * 1024;
const OUTPUT_LIMIT: std::ops::RangeInclusive<usize> = 1024..=16 * 1024 * 1024;
/// How long a killed process is waited for.
const REAP_TIME: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("invalid Git execution policy")]
    Config,
    #[cfg(not(any(unix, windows)))]
    #[error("Git publication process containment is unavailable on this platform")]
    Unsupported,
    #[error("Git process could not be started")]
    Spawn,
    #[error("Git process I/O failed")]
    Io,
    #[error("Git process output exceeded the configured limit")]
    OutputLimit,
    #[error("Git command timed out")]
    Timeout,
    #[error("Git command failed")]
    Failed,
}

/// Runs `executable` with `input` as its standard input and answers its standard output.
///
/// Output limits apply separately to stdout/stderr. Stderr is discarded even on success.
/// Dropping the future cancels the process tree (Unix process group, Windows Job Object).
/// Arguments are passed directly, never through a shell; no raw argv/output is logged.
pub(crate) async fn run(
    executable: &Path,
    directory: &Path,
    args: &[OsString],
    timeout: Duration,
    output_limit: usize,
    input: &[u8],
) -> Result<Vec<u8>, Error> {
    if input.len() > MAX_INPUT
        || timeout.is_zero()
        || timeout > MAX_TIME
        || !OUTPUT_LIMIT.contains(&output_limit)
    {
        return Err(Error::Config);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (executable, directory, args);
        Err(Error::Unsupported)
    }
    #[cfg(any(unix, windows))]
    {
        let mut command = tokio::process::Command::new(executable);
        isolate(&mut command);
        command
            .current_dir(directory)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        platform::prepare(&mut command);
        let mut child = command.spawn().map_err(|_| Error::Spawn)?;
        let tree = match platform::Tree::contain(&child) {
            Ok(tree) => tree,
            Err(error) => {
                reap(&mut child).await;
                return Err(error);
            }
        };
        let mut stdin = child.stdin.take().ok_or(Error::Io)?;
        let stdout = child.stdout.take().ok_or(Error::Io)?;
        let stderr = child.stderr.take().ok_or(Error::Io)?;
        let operation = async {
            let (stdout, _, status, _) = tokio::try_join!(
                read(stdout, output_limit),
                read(stderr, output_limit),
                async { child.wait().await.map_err(|_| Error::Io) },
                async {
                    stdin.write_all(input).await.map_err(|_| Error::Io)?;
                    drop(stdin);
                    Ok(())
                },
            )?;
            if !status.success() {
                return Err(Error::Failed);
            }
            Ok(stdout)
        };
        let result = tokio::time::timeout(timeout, operation)
            .await
            .map_err(|_| Error::Timeout)
            .and_then(|v| v);
        if result.is_ok() {
            tree.release();
        } else {
            // This kills helper descendants too, including a helper still holding a pipe.
            drop(tree);
            reap(&mut child).await;
        }
        result
    }
}

/// Takes everything out of the environment of `command` that could change what Git does.
fn isolate(command: &mut tokio::process::Command) {
    // Do not inherit repository redirects, injected Git config or trace destinations.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    // Explicit Git policy controls routing; ambient bypass lists must not bypass it.
    for name in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ] {
        command.env_remove(name);
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1");
}

async fn read(stream: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    stream
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Error::Io)?;
    if bytes.len() > limit {
        Err(Error::OutputLimit)
    } else {
        Ok(bytes)
    }
}

/// Kills `child` if it still runs and waits for a moment, so that it does not stay as a zombie.
async fn reap(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_TIME, child.wait()).await;
}
