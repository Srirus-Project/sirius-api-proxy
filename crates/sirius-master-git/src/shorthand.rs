//! The entry points with default settings, for tests.
use crate::{
    adopt_with_options, commit_with_options, publish_with_options, Adoption, CommitPolicy, Error,
    Options, Receipt, Remote,
};
use sirius_core::scope::Scope;
use std::path::Path;

pub async fn commit(source: &Path, destination: &Path, scope: Scope) -> Result<Receipt, Error> {
    commit_with_policy(source, destination, scope, &CommitPolicy::default()).await
}
pub(crate) async fn commit_with_policy(
    source: &Path,
    destination: &Path,
    scope: Scope,
    policy: &CommitPolicy,
) -> Result<Receipt, Error> {
    commit_with_options(source, destination, scope, policy, &Options::default()).await
}
pub async fn publish(
    source: &Path,
    destination: &Path,
    scope: Scope,
    remote: &Remote,
) -> Result<Receipt, Error> {
    let (policy, options) = (CommitPolicy::default(), Options::default());
    publish_with_options(source, destination, scope, remote, &policy, &options).await
}
pub async fn adopt(destination: &Path, scope: Scope, remote: &Remote) -> Result<Adoption, Error> {
    adopt_with_options(destination, scope, remote, &Options::default()).await
}
