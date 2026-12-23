//! Files and environment variables.

use serde_json::Value;
use std::path::Path;

pub(crate) fn copy_tree(source: &std::path::Path, target: &std::path::Path) {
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

pub(crate) fn edit_version_proto(bundle: &std::path::Path, old: &str, new: &str) {
    let file = bundle.join("proto/app/masterdata/masterdata_service.proto");
    let source = std::fs::read_to_string(&file).unwrap();
    assert!(source.contains(old));
    std::fs::write(file, source.replace(old, new)).unwrap();
}

/// Remove the leading `# ` from every commented block that starts with `header`.
/// Checked-in examples are CRLF on Windows checkouts; compare them with LF expectations.
pub(crate) fn lf(source: &str) -> String {
    source.replace("\r\n", "\n")
}

pub(crate) fn master_key_env() -> (String, String) {
    let name = format!("SIRIUS_GLOBAL_MASTER_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(
        format!("{name}_KEY"),
        (0..32).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    std::env::set_var(
        format!("{name}_IV"),
        (32..64).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    (format!("{name}_KEY"), format!("{name}_IV"))
}

pub(crate) fn write_private(path: &Path, value: &Value) {
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
