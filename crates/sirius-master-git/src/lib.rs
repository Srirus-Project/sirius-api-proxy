//! Publishes Master snapshots to Git: commits of the current snapshot in a managed state directory,
//! their signatures, pushes to a remote, and the adoption of a remote branch as local state.
//!
//! [`commit_with_options`], [`publish_with_options`] and [`adopt_with_options`] are the entry points.
//! Below them are, from top to bottom: `transfer` with the network commands, `repository` with every
//! other Git command, `staging` with the files of a publication, `state` with the owned directory,
//! the settings `remote`, `options` and `policy`, the formats in `layout`, and `process`, which runs
//! the installed `git` in a process group or Job Object of its own. A module only uses modules below
//! it. Nothing here logs, and no error carries arguments, output, paths or URLs.

mod adopt;
mod commit;
mod error;
mod layout;
mod options;
mod policy;
mod process;
mod remote;
mod repository;
#[cfg(any(test, feature = "test-support"))]
mod shorthand;
mod staging;
mod state;
#[cfg(test)]
mod tests;
mod transfer;

pub use adopt::{adopt_with_options, Adoption};
pub use commit::{commit_with_options, publish_with_options, Receipt};
pub use error::Error;
pub use layout::Layout;
pub use options::{Options, DEFAULT_BRANCH, DEFAULT_TIMEOUT_SECONDS};
pub use policy::{CommitPolicy, Identity, Signing, SigningFormat};
pub use remote::Remote;
/// For tests that publish with the defaults or compare the published files.
#[cfg(any(test, feature = "test-support"))]
pub use {
    layout::version_document,
    shorthand::{adopt, commit, commit_with_policy, publish},
};
