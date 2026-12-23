use std::sync::atomic::{AtomicBool, Ordering};

pub use sirius_core::region::*;

static DEPRECATED_ALIAS_WARNED: AtomicBool = AtomicBool::new(false);
/// Emit the deprecation warning at most once per process, after logging is initialized.
/// Returns whether this call logged it.
pub fn warn_deprecated_alias() -> bool {
    if !deprecated_alias_used() || DEPRECATED_ALIAS_WARNED.swap(true, Ordering::Relaxed) {
        return false;
    }
    tracing::warn!(
        error_code = "deprecated_region_alias",
        region = "hk",
        "configuration uses the deprecated alias of the Traditional Chinese region; configure hk instead"
    );
    true
}
