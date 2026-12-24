//! Files that only their owner can access.
use std::fs::OpenOptions;

/// Options that create a file only its owner can access (mode 0600 on Unix).
pub(crate) fn private_options() -> OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}
