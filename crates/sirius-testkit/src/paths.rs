//! Places in the repository. The tests of a crate run in the directory of that crate, so a path
//! relative to the working directory only works in the root package.

use std::path::{Path, PathBuf};

/// The directory of the root package.
pub fn workspace_root() -> &'static Path {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.ancestors().nth(2).unwrap()
}

/// The bundle that a region of the protocol family (`jp` or `global`) uses without configuration.
pub fn protocol_directory(family: &str) -> PathBuf {
    let bundle = match family {
        "jp" => "protocol/sirius/1.0.4",
        "global" => "protocol/global/1.0.3",
        _ => panic!("no protocol bundle for the family {family:?}"),
    };
    workspace_root().join(bundle)
}

#[test]
fn paths_do_not_depend_on_the_working_directory() {
    assert!(workspace_root().is_absolute());
    assert!(workspace_root().join("crates/sirius-testkit").is_dir());
    for family in ["jp", "global"] {
        let bundle = protocol_directory(family).join("bundle.json");
        let bundle: serde_json::Value =
            serde_json::from_slice(&std::fs::read(bundle).unwrap()).unwrap();
        // The bundles of JP were there before the key.
        assert_eq!(bundle["family"].as_str().unwrap_or("jp"), family);
    }
}
