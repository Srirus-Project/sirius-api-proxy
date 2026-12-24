//! The one warning that a configuration still uses the old name of a region.
use sirius_core::region::{deprecated_alias_used, Region};
use std::sync::atomic::{AtomicBool, Ordering};

static WARNED: AtomicBool = AtomicBool::new(false);

/// Emit the deprecation warning at most once per process, after logging is initialized.
/// Returns whether this call logged it.
pub(crate) fn warn_deprecated_alias() -> bool {
    if !deprecated_alias_used() || WARNED.swap(true, Ordering::Relaxed) {
        return false;
    }
    tracing::warn!(
        error_code = "deprecated_region_alias",
        region = Region::Hk.name(),
        "configuration uses the deprecated alias of the Traditional Chinese region; configure hk instead"
    );
    true
}
