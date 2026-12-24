//! Layout, branch and time budget of a publication.
use crate::{error::Error, layout::Layout};
use sirius_core::problems::Problems;
use std::{ffi::OsStr, time::Duration};
use tokio::time::Instant;

pub const DEFAULT_BRANCH: &str = "master-data";
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const TIMEOUT_SECONDS: std::ops::RangeInclusive<u64> = 10..=600;
const BRANCH_RULE: &str =
    "must be a plain branch name: at most 128 letters, digits, dots, underscores, hyphens and slashes";

/// Publication layout, target branch (`refs/heads/<branch>` locally and remotely) and time
/// budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub layout: Layout,
    pub branch: String,
    /// Budget in seconds for all Git commands of one publication or adoption attempt after
    /// local preparation (10..=600).
    pub timeout_seconds: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            layout: Layout::Native,
            branch: DEFAULT_BRANCH.into(),
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        }
    }
}
impl Options {
    pub fn validate(&self) -> Result<(), Error> {
        if !valid_branch(&self.branch) {
            Err(Error::LayoutConfig)
        } else if !TIMEOUT_SECONDS.contains(&self.timeout_seconds) {
            Err(Error::TimeoutConfig)
        } else {
            Ok(())
        }
    }
    /// Reports what [`Self::validate`] refuses.
    pub fn check(&self, problems: &mut Problems) {
        problems.unless(valid_branch(&self.branch), "branch", BRANCH_RULE);
        problems.range("timeout_seconds", self.timeout_seconds, TIMEOUT_SECONDS);
    }
    /// Apply an explicit override such as `SIRIUS_MASTER_GIT_TIMEOUT_SECONDS`: `None` keeps
    /// the current budget; otherwise 1-3 ASCII digits without sign, padding or unit, in
    /// 10..=600. A rejected value leaves the budget unchanged and is never echoed.
    pub fn apply_timeout_override(&mut self, value: Option<&OsStr>) -> Result<(), Error> {
        let Some(value) = value else {
            return Ok(());
        };
        let seconds = value
            .to_str()
            .filter(|v| {
                (1..=3).contains(&v.len())
                    && !v.starts_with('0')
                    && v.bytes().all(|b| b.is_ascii_digit())
            })
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|s| TIMEOUT_SECONDS.contains(s))
            .ok_or(Error::TimeoutConfig)?;
        self.timeout_seconds = seconds;
        Ok(())
    }
    /// The end of the budget when it starts now.
    pub(crate) fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(self.timeout_seconds)
    }
    pub(crate) fn reference(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }
}
/// A conservative subset of Git branch names: slash-separated components of ASCII letters,
/// digits, `.`, `_` and `-`, none empty, starting with `.`/`-` or ending with `.`/`.lock`.
fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 128
        && branch != "HEAD"
        && branch.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with(['.', '-'])
                && !part.ends_with('.')
                && !part.ends_with(".lock")
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}
