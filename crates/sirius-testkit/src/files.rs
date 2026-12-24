//! Files.

use serde_json::Value;
use std::path::Path;

pub fn copy_tree(source: &Path, target: &Path) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
}

/// Checked-in examples are CRLF on Windows checkouts; compare them with LF expectations.
pub fn lf(source: &str) -> String {
    source.replace("\r\n", "\n")
}

/// Writes `value` to a file that only its owner may read.
pub fn write_private(path: &Path, value: &Value) {
    write_private_bytes(path, &serde_json::to_vec(value).unwrap());
}

pub(crate) fn write_private_bytes(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
