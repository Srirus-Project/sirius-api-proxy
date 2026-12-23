//! Copies of the shipped protocol bundle.

use crate::tests::support::copy_tree;

pub(crate) fn copy_protocol_bundle() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    copy_tree(
        &crate::config::default_protocol_directory().join("proto"),
        &temp.path().join("proto"),
    );
    std::fs::copy(
        crate::config::default_protocol_directory().join("bundle.json"),
        temp.path().join("bundle.json"),
    )
    .unwrap();
    temp
}
