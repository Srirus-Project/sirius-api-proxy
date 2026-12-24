//! What the sections of the workers have in common.
use sirius_core::problems::Problems;
use std::path::Path;

pub(crate) const NO_MASTER: &str = "is only for regions with a Master";

/// `directory` is the setting `master_directory` of the region.
pub(crate) fn needs_directory(problems: &mut Problems, directory: Option<&Path>) {
    problems.unless(
        directory.is_some_and(|p| !p.as_os_str().is_empty()),
        "",
        "needs the master_directory of the region",
    );
}
