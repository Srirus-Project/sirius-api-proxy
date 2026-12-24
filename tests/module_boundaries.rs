//! Rules about the code that no manifest can state. `tests/workspace_boundaries.rs` has those about
//! the dependencies between the crates.
use sirius_core::{
    family::Family,
    region::{is_deprecated_alias, Region},
    rpc,
};
use sirius_testkit::{
    paths::workspace_root,
    sources::{sources, Part, Source, Word},
};
use std::{collections::BTreeSet, fs, path::Path};

/// The modules of the root package, lowest first. A module only names those before it.
const ORDER: [&str; 5] = ["config", "adapters", "assembly", "cli", "main"];

/// Names that would bring a decision into the root package that belongs to a crate. SQL needs no
/// entry, because the package cannot link a database client.
const NOT_IN_ROOT: [(&str, &str); 3] = [("Family", FAMILY), ("family", FAMILY), ("rpc", CALL)];
const FAMILY: &str = "what differs between protocol families is decided in the crates";
const CALL: &str = "the calls to the game are in sirius-game";

/// Where the name of a region or a family may be written out. Everywhere else the types of
/// sirius-core decide, because a comparison of texts forgets a region without a word.
const NAMES_WRITTEN_OUT: [(&str, &str); 4] = [
    (
        "crates/sirius-core/src/family.rs",
        "the names of the families",
    ),
    (
        "crates/sirius-core/src/region.rs",
        "the names of the regions",
    ),
    (
        "crates/sirius-game/src/snapshot.rs",
        "the layout of a catalog in the snapshot document",
    ),
    (
        "crates/sirius-game/src/accounts/credentials.rs",
        "a part of the hashed cache key of an account",
    ),
];
/// The old name of a region.
const ALIAS: &str = "tw";

/// Lines of a file without its tests.
const LIMIT: usize = 500;
/// Longer files, each with the reason why it is not split.
const LONGER: [(&str, &str); 0] = [];

fn problem(source: &Source, word: &Word, why: &str) -> String {
    format!("{}:{}: {} - {why}", source.path, word.line, word.text)
}
fn none(problems: Vec<String>) {
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
/// The files of an exception list that need none.
fn unneeded<const N: usize>(list: [(&'static str, &str); N], used: &[String]) -> Vec<&'static str> {
    let paths = list.into_iter().map(|(path, _)| path);
    paths
        .filter(|path| !used.iter().any(|used| used == path))
        .collect()
}

/// `config` for `src/config/region.rs`, nothing for `src/lib.rs` and for the other packages.
fn root_module(path: &str) -> Option<&str> {
    let module = path.strip_prefix("src/")?.split(['/', '.']).next()?;
    (module != "lib").then_some(module)
}
/// What a file of the root package names although it may not.
fn beyond_the_root(source: &Source) -> Vec<String> {
    let Some(module) = root_module(&source.path) else {
        return Vec::new();
    };
    let level = ORDER.iter().position(|name| *name == module);
    let level = level.unwrap_or_else(|| panic!("{} has no place in ORDER", source.path));
    let mut problems = Vec::new();
    for (at, word) in source.words.iter().enumerate() {
        if let Some((_, why)) = NOT_IN_ROOT.iter().find(|(name, _)| word.text == *name) {
            problems.push(problem(source, word, why));
        }
        if word.string().is_some_and(names_a_call) {
            problems.push(problem(source, word, CALL));
        }
        // `crate::assembly::x`, `crate::{assembly, x}` and `super::super::assembly` alike.
        let next = source.words.get(at + 1).map(|next| &*next.text);
        let before = at.checked_sub(1).map(|before| &*source.words[before].text);
        let in_path = next == Some("::") || matches!(before, Some("::" | "{" | ","));
        if in_path && ORDER[level + 1..].contains(&&*word.text) {
            let why = format!("{module} is below it");
            problems.push(problem(source, word, &why));
        }
    }
    problems
}
fn names_a_call(text: &str) -> bool {
    let calls = [Family::Jp, Family::Global].map(rpc::contract_for_family);
    calls.concat().iter().any(|call| text.contains(call))
}

/// A `use` that makes the content of another crate reachable through this one.
fn passed_on(source: &Source) -> Vec<String> {
    let public = |before: &[Word]| {
        let mut words = before.iter().rev().map(|word| &*word.text);
        match words.next() {
            Some("pub") => true,
            Some(")") => words.skip_while(|word| *word != "(").nth(1) == Some("pub"),
            _ => false,
        }
    };
    let words = source.words.iter().enumerate();
    let uses = words.filter(|(at, word)| word.text == "use" && public(&source.words[..*at]));
    let first = uses.filter_map(|(at, _)| {
        let mut path = source.words[at + 1..].iter();
        path.find(|word| !matches!(&*word.text, "::" | "{"))
    });
    first
        .filter(|word| word.text.starts_with("sirius_"))
        .map(|word| problem(source, word, "name the crate itself where it is used"))
        .collect()
}

fn names_written_out(source: &Source) -> Vec<String> {
    let is_name = |text: &str| {
        let mut regions = Region::ALL.into_iter();
        text == ALIAS
            || regions.any(|region| [region.name(), region.family().name()].contains(&text))
    };
    let words = source.words.iter();
    let names = words.filter(|word| word.string().is_some_and(is_name));
    names
        .map(|word| problem(source, word, "ask Region or Family"))
        .collect()
}

#[test]
fn the_root_package_only_puts_crates_together() {
    let sources = sources(Part::Program);
    none(sources.iter().flat_map(beyond_the_root).collect());
    let modules = sources.iter().filter_map(|s| root_module(&s.path));
    assert_eq!(BTreeSet::from_iter(modules), BTreeSet::from(ORDER));
}

#[test]
fn no_crate_passes_on_another_one() {
    let sources = sources(Part::Program);
    none(sources.iter().flat_map(passed_on).collect());
}

#[test]
fn regions_and_families_are_not_told_apart_by_their_text() {
    assert!(is_deprecated_alias(ALIAS));
    let sources = sources(Part::Program);
    let found = sources
        .iter()
        .map(|s| (s.path.clone(), names_written_out(s)));
    let (written_out, others): (Vec<_>, Vec<_>) = found
        .filter(|(_, names)| !names.is_empty())
        .partition(|(path, _)| NAMES_WRITTEN_OUT.iter().any(|(allowed, _)| path == allowed));
    none(others.into_iter().flat_map(|(_, names)| names).collect());
    let written_out: Vec<_> = written_out.into_iter().map(|(path, _)| path).collect();
    assert_eq!(unneeded(NAMES_WRITTEN_OUT, &written_out), [""; 0]);
}

#[test]
fn a_file_of_the_program_stays_short() {
    let sources = sources(Part::Program).into_iter();
    let long = sources.filter(|source| source.lines > LIMIT);
    let (excused, others): (Vec<_>, Vec<_>) = long
        .map(|source| (source.path, source.lines))
        .partition(|(path, _)| LONGER.iter().any(|(allowed, _)| path == allowed));
    let others = others.into_iter();
    none(
        others
            .map(|(path, lines)| format!("{path}: {lines} lines"))
            .collect(),
    );
    let excused: Vec<_> = excused.into_iter().map(|(path, _)| path).collect();
    assert_eq!(unneeded(LONGER, &excused), [""; 0]);
}

/// A file that no `mod` names is neither built nor checked, and an empty one says nothing.
#[test]
fn every_source_file_is_compiled() {
    let sources = sources(Part::Everything);
    let empty = sources.iter().filter(|source| source.words.is_empty());
    none(
        empty
            .map(|source| format!("{}: empty", source.path))
            .collect(),
    );

    let mut files = BTreeSet::new();
    for krate in fs::read_dir(workspace_root().join("crates")).unwrap() {
        let source = krate.unwrap().path().join("src");
        if source.is_dir() {
            rust_files(&source, &mut files);
        }
    }
    rust_files(&workspace_root().join("src"), &mut files);
    let compiled = BTreeSet::from_iter(sources.into_iter().map(|source| source.path));
    let unknown = files.difference(&compiled);
    none(
        unknown
            .map(|path| format!("{path}: not compiled"))
            .collect(),
    );
}
fn rust_files(directory: &Path, files: &mut BTreeSet<String>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let path = path.strip_prefix(workspace_root()).unwrap();
            files.insert(path.to_str().unwrap().replace('\\', "/"));
        }
    }
}

/// The checks above must notice what they are there for.
#[test]
fn a_broken_rule_is_reported_with_file_and_line() {
    type Rule = fn(&Source) -> Vec<String>;
    let (root, passed, names): (Rule, Rule, Rule) = (beyond_the_root, passed_on, names_written_out);
    let config = "src/config/region.rs";
    let core = "crates/sirius-core/src/scope.rs";
    for (rule, path, code, expected) in [
        (root, config, "use crate::assembly::WorkerSet;", true),
        (root, config, "use crate::{assembly, config::Config};", true),
        (root, config, "use super::super::cli;", true),
        (root, "src/cli/serve.rs", "use crate::assembly;", false),
        (root, config, "let assembly = 1;", false),
        (root, config, "let x = region.family() == other;", true),
        (root, config, "use sirius_core::rpc;", true),
        (
            root,
            config,
            "f(\"/app.player.PlayerService/Whoami\");",
            true,
        ),
        (root, config, "// the family of assembly::x", false),
        (root, core, "use crate::{assembly, family::Family};", false),
        (passed, core, "pub use sirius_net::proxy;", true),
        (
            passed,
            core,
            "pub(crate) use ::sirius_net::{proxy, token};",
            true,
        ),
        (
            passed,
            core,
            "pub(in crate::a) use sirius_net::proxy;",
            true,
        ),
        (passed, core, "use sirius_net::proxy;", false),
        (passed, core, "pub use proxy::Proxy;", false),
        (
            passed,
            core,
            "#[cfg(test)] pub use sirius_net::proxy;",
            false,
        ),
        (names, core, "if name == \"hk\" {}", true),
        (
            names,
            core,
            "match family { \"global\" => 1, _ => 2 }",
            true,
        ),
        (names, core, "matches!(name, \"tw\")", true),
        (names, core, "let names = \"hk, en\";", false),
        (
            names,
            core,
            "#[cfg(test)] mod tests { const X: &str = \"hk\"; }",
            false,
        ),
    ] {
        let found = rule(&Source::of_program(
            path,
            &format!("// a comment\n{code}\n"),
        ));
        assert_eq!(found.len(), usize::from(expected), "{code}: {found:?}");
        let place = format!("{path}:2: ");
        assert!(
            found.iter().all(|line| line.starts_with(&place)),
            "{found:?}"
        );
    }
    let long = "f();\n".repeat(LIMIT);
    let long = format!("{long}#[cfg(test)]\nmod tests {{\n}}\n");
    assert_eq!(Source::of_program(core, &long).lines, LIMIT);
}
