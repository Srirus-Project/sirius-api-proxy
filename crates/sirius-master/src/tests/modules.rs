//! The direction of the references between the modules of this crate.

use std::{collections::BTreeSet, fs, path::Path};

/// Lowest first: a module may only name modules before it. What two modules need of each other
/// belongs into one below both.
const ORDER: [&str; 17] = [
    "error",
    "limits",
    "files",
    "json_shape",
    "manifest",
    "rijndael",
    "decoder",
    "snapshot",
    "chain",
    "tables",
    "store",
    "published",
    "import",
    "history",
    "retention",
    "bundle",
    "admission",
];
/// The root of the crate and what only tests compile.
const OUTSIDE: [&str; 3] = ["lib", "fixtures", "tests"];

/// Whether `text` contains a path through `module`.
fn names(text: &str, module: &str) -> bool {
    text.match_indices(&format!("{module}::")).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

#[test]
fn store_modules_only_name_modules_below_them() {
    assert!(names("use crate::{\n    store::X,\n};", "store"));
    assert!(!names("use crate::restore::X;", "store"));

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = fs::read_dir(&source).unwrap().map(|e| e.unwrap().path());
    let files: BTreeSet<_> = files
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_owned())
        .collect();
    let listed = ORDER.iter().chain(&OUTSIDE).map(|name| name.to_string());
    assert_eq!(files, listed.collect());

    for (place, module) in ORDER.iter().enumerate() {
        let text = fs::read_to_string(source.join(module).with_extension("rs")).unwrap();
        for above in &ORDER[place + 1..] {
            assert!(!names(&text, above), "{module} names {above}");
        }
    }
}
