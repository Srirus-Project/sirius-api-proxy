//! Git commands on the bare repository of a state directory.
use crate::{error::Error, options::Options, policy::CommitPolicy, process, state::StateDirectory};
use std::{ffi::OsString, path::Path};
use tokio::time::Instant;

/// For everything but the metadata of a publication.
const OUTPUT_LIMIT: usize = 1024 * 1024;

/// The repository during one publication or adoption: all commands share one deadline, and the lock
/// of the state directory is held until this value is dropped.
pub(crate) struct Repository {
    state: StateDirectory,
    reference: String,
    policy: CommitPolicy,
    deadline: Instant,
}
impl Repository {
    /// Starts the time budget of `options`, creates the bare repository if needed and points its
    /// HEAD at the published branch.
    pub(crate) async fn open(
        state: StateDirectory,
        options: &Options,
        policy: CommitPolicy,
    ) -> Result<Self, Error> {
        let repository = Self {
            state,
            reference: options.reference(),
            policy,
            deadline: options.deadline(),
        };
        let init = vec![
            "init".into(),
            "--bare".into(),
            "--quiet".into(),
            "--object-format=sha1".into(),
            repository.state.repository().into_os_string(),
        ];
        repository.git(init).await?;
        let head = vec![
            "symbolic-ref".into(),
            "HEAD".into(),
            repository.reference().into(),
        ];
        repository.git(head).await?;
        Ok(repository)
    }
    /// `refs/heads/<branch>`, here and on the remote.
    pub(crate) fn reference(&self) -> &str {
        &self.reference
    }
    /// The commit of the local branch.
    pub(crate) async fn head(&self) -> Result<Option<String>, Error> {
        let refs = self
            .git(vec![
                "for-each-ref".into(),
                "--format=%(objectname)".into(),
                self.reference().into(),
            ])
            .await?;
        if refs.is_empty() {
            Ok(None)
        } else {
            Ok(Some(oid(refs)?))
        }
    }
    /// Compare-and-swap the local branch; a missing branch is expected as the zero oid.
    pub(crate) async fn advance(&self, new: &str, old: Option<&str>) -> Result<(), Error> {
        let old = old.map_or_else(|| "0".repeat(40), str::to_owned);
        self.git(vec![
            "update-ref".into(),
            self.reference().into(),
            new.into(),
            old.into(),
        ])
        .await?;
        Ok(())
    }
    /// The object that `name` stands for.
    pub(crate) async fn resolve(&self, name: &str) -> Result<String, Error> {
        oid(self.git(vec!["rev-parse".into(), name.into()]).await?)
    }
    /// Whether `newer` contains `older`; a failure counts as a no.
    pub(crate) async fn is_ancestor(&self, older: &str, newer: &str) -> bool {
        self.git(vec![
            "merge-base".into(),
            "--is-ancestor".into(),
            older.into(),
            newer.into(),
        ])
        .await
        .is_ok()
    }
    /// The content of the blob `id`, up to `limit` bytes.
    pub(crate) async fn blob(&self, id: &str, limit: usize) -> Result<Vec<u8>, Error> {
        let args = vec!["cat-file".into(), "blob".into(), id.into()];
        self.run(args, &[], limit).await
    }
    pub(crate) async fn git(&self, args: Vec<OsString>) -> Result<Vec<u8>, Error> {
        self.git_with_input(args, &[]).await
    }
    pub(crate) async fn git_with_input(
        &self,
        args: Vec<OsString>,
        input: &[u8],
    ) -> Result<Vec<u8>, Error> {
        self.run(args, input, OUTPUT_LIMIT).await
    }
    async fn run(
        &self,
        args: Vec<OsString>,
        input: &[u8],
        output_limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(Error::Git)?;
        let mut all = vec![
            OsString::from("--no-replace-objects"),
            OsString::from("--git-dir"),
            self.state.repository().into_os_string(),
            // Nothing may repack the repository behind the deadline and the state lock. Since Git
            // 2.54 `gc.auto` alone no longer stops the maintenance that follows a fetch.
            "-c".into(),
            "gc.auto=0".into(),
            "-c".into(),
            "maintenance.auto=false".into(),
            "-c".into(),
            "commit.gpgsign=false".into(),
            "-c".into(),
            "user.name=Sirius Master Publisher".into(),
            "-c".into(),
            "user.email=sirius-master@localhost".into(),
        ];
        all.extend(self.policy.arguments());
        all.extend(args);
        process::run(
            Path::new("git"),
            self.state.path(),
            &all,
            remaining,
            output_limit,
            input,
        )
        .await
        .map_err(|_| Error::Git)
    }
}
pub(crate) fn is_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
/// The object id that Git printed.
pub(crate) fn oid(output: Vec<u8>) -> Result<String, Error> {
    let value = String::from_utf8(output)
        .map_err(|_| Error::Git)?
        .trim()
        .to_owned();
    if !is_oid(&value) {
        return Err(Error::Git);
    }
    Ok(value)
}
