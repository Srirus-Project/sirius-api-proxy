//! Bounded execution of the Git program.

use crate::process::{self, Error};
use std::{ffi::OsString, path::Path, time::Duration};

/// Without input.
async fn run(
    executable: &Path,
    directory: &Path,
    args: &[OsString],
    timeout: Duration,
    output_limit: usize,
) -> Result<Vec<u8>, Error> {
    process::run(executable, directory, args, timeout, output_limit, &[]).await
}

#[cfg(unix)]
#[tokio::test]
async fn git_execution_runs_real_git_and_bounds_output_without_error_leaks() {
    let directory = tempfile::tempdir().unwrap();
    let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
    run(
        Path::new("git"),
        directory.path(),
        &args(&["init", "--quiet"]),
        Duration::from_secs(5),
        4096,
    )
    .await
    .unwrap();
    let head = run(
        Path::new("git"),
        directory.path(),
        &args(&["symbolic-ref", "HEAD"]),
        Duration::from_secs(5),
        4096,
    )
    .await
    .unwrap();
    assert!(head.starts_with(b"refs/heads/"));
    let error = run(
        Path::new("/bin/sh"),
        directory.path(),
        &args(&["-c", "printf fixture-private-value >&2; exit 1"]),
        Duration::from_secs(2),
        1024,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Failed));
    assert!(!format!("{error:?} {error}").contains("fixture-private-value"));
    // Drain stdout and stderr concurrently; neither pipe may deadlock before the limit.
    for script in [
        "while :; do printf 'abcdefghijklmnopqrstuvwxyz'; done",
        "while :; do printf 'abcdefghijklmnopqrstuvwxyz' >&2; done",
    ] {
        assert!(matches!(
            run(
                Path::new("/bin/sh"),
                directory.path(),
                &args(&["-c", script]),
                Duration::from_secs(2),
                1024
            )
            .await,
            Err(Error::OutputLimit)
        ));
    }
    assert!(matches!(
        run(
            Path::new("git"),
            directory.path(),
            &[],
            Duration::ZERO,
            1024
        )
        .await,
        Err(Error::Config)
    ));
    assert!(matches!(
        run(
            Path::new("missing-git-fixture"),
            directory.path(),
            &[],
            Duration::from_secs(2),
            1024
        )
        .await,
        Err(Error::Spawn)
    ));
}

/// Windows counterpart of the Unix process-group tests. Scripts live in batch files
/// because cmd.exe does not understand the `\"` quoting Rust uses for arguments.
/// A helper started with `start /B` stays in the Job Object and must die with it.
#[cfg(windows)]
#[tokio::test]
async fn git_execution_on_windows_bounds_output_and_contains_helpers() {
    let root = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        std::fs::write(root.path().join(name), format!("@echo off\r\n{body}\r\n")).unwrap();
        vec![
            OsString::from("/D"),
            OsString::from("/C"),
            OsString::from(name),
        ]
    };
    run(
        Path::new("git"),
        root.path(),
        &[OsString::from("init"), OsString::from("--quiet")],
        Duration::from_secs(10),
        4096,
    )
    .await
    .unwrap();
    let error = run(
        Path::new("cmd.exe"),
        root.path(),
        &script("fail.cmd", "echo fixture-private-value 1>&2\r\nexit /b 1"),
        Duration::from_secs(5),
        1024,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Failed));
    assert!(!format!("{error:?} {error}").contains("fixture-private-value"));
    for (name, body) in [
        (
            "stdout.cmd",
            ":loop\r\necho abcdefghijklmnopqrstuvwxyz\r\ngoto loop",
        ),
        (
            "stderr.cmd",
            ":loop\r\necho abcdefghijklmnopqrstuvwxyz 1>&2\r\ngoto loop",
        ),
    ] {
        assert!(matches!(
            run(
                Path::new("cmd.exe"),
                root.path(),
                &script(name, body),
                Duration::from_secs(5),
                1024
            )
            .await,
            Err(Error::OutputLimit)
        ));
    }
    // The helper writes `finished` after ~2 s unless the whole tree is terminated.
    script(
        "helper.cmd",
        "ping -n 3 127.0.0.1 >NUL\r\necho survived> finished",
    );
    let parent = script(
        "parent.cmd",
        "start \"\" /B cmd.exe /D /C helper.cmd\r\necho ready> ready\r\nping -n 30 127.0.0.1 >NUL",
    );
    let start = std::time::Instant::now();
    assert!(matches!(
        run(
            Path::new("cmd.exe"),
            root.path(),
            &parent,
            Duration::from_secs(1),
            1024
        )
        .await,
        Err(Error::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(root.path().join("ready").exists());
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!root.path().join("finished").exists());
    std::fs::remove_file(root.path().join("ready")).unwrap();
    let path = root.path().to_owned();
    let owned = parent.clone();
    let task = tokio::spawn(async move {
        run(
            Path::new("cmd.exe"),
            &path,
            &owned,
            Duration::from_secs(60),
            1024,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !root.path().join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!root.path().join("finished").exists());
    // Positive control: the same helper completes when its parent outlives it,
    // proving the negative checks above observed containment, not a broken script.
    let control = script(
        "control.cmd",
        "start \"\" /B cmd.exe /D /C helper.cmd\r\nping -n 6 127.0.0.1 >NUL",
    );
    run(
        Path::new("cmd.exe"),
        root.path(),
        &control,
        Duration::from_secs(30),
        1024,
    )
    .await
    .unwrap();
    assert!(std::fs::read_to_string(root.path().join("finished"))
        .unwrap()
        .starts_with("survived"));
}

#[cfg(unix)]
#[tokio::test]
async fn git_execution_timeout_and_future_cancellation_kill_helpers() {
    let root = tempfile::tempdir().unwrap();
    let script = "(sleep 1; printf survived > finished) & printf ready > ready; wait";
    let args: Vec<OsString> = ["-c", script].into_iter().map(OsString::from).collect();
    let start = std::time::Instant::now();
    assert!(matches!(
        run(
            Path::new("/bin/sh"),
            root.path(),
            &args,
            Duration::from_millis(100),
            1024
        )
        .await,
        Err(Error::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_secs(3));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!root.path().join("finished").exists());
    std::fs::remove_file(root.path().join("ready")).unwrap();
    let path = root.path().to_owned();
    let owned_args = args.clone();
    let task = tokio::spawn(async move {
        run(
            Path::new("/bin/sh"),
            &path,
            &owned_args,
            Duration::from_secs(10),
            1024,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !root.path().join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!root.path().join("finished").exists());
    // Positive control proves the child would otherwise perform the delayed write.
    run(
        Path::new("/bin/sh"),
        root.path(),
        &args,
        Duration::from_secs(5),
        1024,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("finished")).unwrap(),
        b"survived"
    );
}
