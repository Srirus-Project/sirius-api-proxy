//! Old path of the Git publication, which lives in `sirius-master-git`.

pub use sirius_master_git::{
    adopt_with_options, commit_with_options, publish_with_options, CommitPolicy, Error, Identity,
    Layout, Options, Receipt, Remote, Signing, SigningFormat, DEFAULT_BRANCH,
    DEFAULT_TIMEOUT_SECONDS,
};
#[cfg(test)]
pub(crate) use sirius_master_git::{commit, version_document};
