//! Reads from a Git repository.

pub(crate) fn git_output(repository: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(repository)
        .args(args)
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap())
}

/// The raw message of `commit` (after its headers) and its parsed content trailer values.
pub(crate) fn master_git_message(repository: &std::path::Path, commit: &str) -> (String, String) {
    let raw = git_output(repository, &["cat-file", "commit", commit]).unwrap();
    let message = raw.split_once("\n\n").unwrap().1.to_owned();
    let trailer = git_output(
        repository,
        &[
            "log",
            "-1",
            "--format=%(trailers:key=Sirius-Content-SHA256,valueonly)",
            commit,
        ],
    )
    .unwrap();
    (message, trailer.trim().to_owned())
}
