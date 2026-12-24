//! The direction of the dependencies between the crates of this workspace.
//!
//! Cargo refuses cycles, but not an edge that merely should not exist. The table below is the only
//! list of allowed edges, and it has no others. A new edge needs a new entry here, with the reason in
//! the commit. Rules about the code are in `tests/module_boundaries.rs`.
use std::{collections::BTreeSet, fs, path::Path, process::Command};
use toml_edit::{Document, Item, TableLike};

struct Crate {
    /// Package name without `sirius-`.
    name: &'static str,
    /// A crate may only use crates of a lower layer.
    layer: u8,
    uses: &'static [&'static str],
}
const fn row(layer: u8, name: &'static str, uses: &'static [&'static str]) -> Crate {
    Crate { name, layer, uses }
}
const CRATES: &[Crate] = &[
    row(0, "core", &[]),
    row(0, "telemetry", &[]),
    row(1, "net", &["core"]),
    row(1, "postgres", &[]),
    row(1, "protocol", &["core"]),
    row(1, "cache", &["core"]),
    row(1, "global-sdk", &["core"]),
    row(1, "master", &["core"]),
    row(1, "http", &["core", "telemetry"]),
    row(2, "internal", &["core", "net"]),
    row(2, "client-auth", &["core", "postgres"]),
    row(2, "master-git", &["core", "master"]),
    row(2, "master-db", &["core", "postgres", "master"]),
    row(
        3,
        "game",
        &["core", "protocol", "net", "cache", "global-sdk", "internal"],
    ),
    row(3, "routing", &["core", "internal"]),
    row(3, "dispatch", &["core", "net", "internal"]),
    row(
        3,
        "master-pipeline",
        &[
            "core",
            "net",
            "internal",
            "master",
            "master-git",
            "master-db",
        ],
    ),
    row(3, "master-http", &["core", "master", "master-db"]),
    row(
        4,
        "registry",
        &[
            "core",
            "telemetry",
            "http",
            "internal",
            "master",
            "master-db",
            "master-pipeline",
            "master-http",
        ],
    ),
    row(
        4,
        "api",
        &[
            "core",
            "protocol",
            "http",
            "internal",
            "game",
            "routing",
            "client-auth",
            "dispatch",
            "master",
            "master-db",
            "master-pipeline",
            "master-http",
        ],
    ),
    row(
        5,
        ROOT,
        &[
            "core",
            "telemetry",
            "cache",
            "global-sdk",
            "master",
            "http",
            "internal",
            "client-auth",
            "master-git",
            "master-db",
            "game",
            "routing",
            "dispatch",
            "master-pipeline",
            "registry",
            "api",
        ],
    ),
    // Fakes and fixtures. No other row names it: only dev-dependencies may.
    row(0, TESTKIT, &[]),
];
const ROOT: &str = "api-proxy";
const TESTKIT: &str = "testkit";

/// External crates that stand for a responsibility, and the only packages whose program may use them.
const CONFINED: &[(&str, &[&str])] = &[
    ("axum", &["http", "master-http", "registry", "api", ROOT]),
    ("metrics-exporter-prometheus", &["telemetry"]),
    ("redis", &["cache"]),
    (
        "reqwest",
        &[
            "net",
            "global-sdk",
            "internal",
            "game",
            "dispatch",
            "master-pipeline",
        ],
    ),
    ("sha2", &["core"]),
    ("sqlx", &["postgres", "client-auth", "master-db"]),
];
/// `core` is below everything, so what it links is linked everywhere.
const NOT_IN_CORE: &[&str] = &["hyper", "tracing"];

const FEATURE: &str = "test-support";

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}
fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}
fn directory(name: &str) -> String {
    match name {
        ROOT => ".".into(),
        _ => format!("crates/sirius-{name}"),
    }
}
fn manifest(name: &str) -> String {
    match name {
        ROOT => "Cargo.toml".into(),
        _ => format!("{}/Cargo.toml", directory(name)),
    }
}

/// One entry of a dependency table, with its line.
struct Dependency<'a> {
    name: &'a str,
    line: usize,
    /// `[dependencies]` and `[build-dependencies]`; everything else is only for tests.
    normal: bool,
    item: &'a Item,
}
impl Dependency<'_> {
    fn inherited(&self) -> bool {
        self.field("workspace").and_then(Item::as_bool) == Some(true)
    }
    fn field(&self, name: &str) -> Option<&Item> {
        self.item.as_table_like()?.get(name)
    }
    fn test_support(&self) -> bool {
        let features = self.field("features").and_then(Item::as_array);
        features.is_some_and(|list| list.iter().any(|name| name.as_str() == Some(FEATURE)))
    }
}
/// Every dependency of a manifest, including those of single platforms.
fn dependencies<'a>(document: &'a Document<&str>) -> Vec<Dependency<'a>> {
    let platforms = document.get("target").and_then(Item::as_table_like);
    let platforms = platforms.into_iter().flat_map(TableLike::iter);
    let sections = platforms.filter_map(|(_, platform)| platform.as_table_like());
    let mut found = Vec::new();
    for section in std::iter::once(document.as_table() as &dyn TableLike).chain(sections) {
        for (kind, normal) in [
            ("dependencies", true),
            ("build-dependencies", true),
            ("dev-dependencies", false),
        ] {
            let Some(table) = section.get(kind).and_then(Item::as_table_like) else {
                continue;
            };
            for (name, item) in table.iter() {
                let key = table.key(name).and_then(|key| key.span()).unwrap();
                found.push(Dependency {
                    name,
                    line: document.raw()[..key.start].matches('\n').count() + 1,
                    normal,
                    item,
                });
            }
        }
    }
    found
}

/// What the manifest of `krate` declares against the rules, one line for each problem.
fn problems(krate: &Crate, text: &str) -> Vec<String> {
    let document = Document::parse(text).unwrap();
    let path = manifest(krate.name);
    let mut problems = Vec::new();
    for dependency in dependencies(&document) {
        let mut problem = |what: &str| {
            problems.push(format!(
                "{path}:{}: {} {what}",
                dependency.line, dependency.name
            ));
        };
        if !dependency.inherited() {
            problem("must be inherited from [workspace.dependencies]");
        }
        if dependency.normal && dependency.test_support() {
            problem("enables test-support outside of [dev-dependencies]");
        }
        if let Some(name) = dependency.name.strip_prefix("sirius-") {
            // The tests of the root package may use every crate.
            let for_tests = !dependency.normal && (name == TESTKIT || krate.name == ROOT);
            if !krate.uses.contains(&name) && !for_tests {
                problem("is not an allowed edge, see tests/workspace_boundaries.rs");
            }
        } else if dependency.normal && krate.name != TESTKIT {
            let confined = CONFINED.iter().find(|(name, _)| *name == dependency.name);
            if confined.is_some_and(|(_, crates)| !crates.contains(&krate.name)) {
                problem("is reserved for others, see tests/workspace_boundaries.rs");
            }
            if krate.name == "core" && NOT_IN_CORE.contains(&dependency.name) {
                problem("must stay out of sirius-core");
            }
        }
    }
    problems
}

#[test]
fn every_crate_depends_only_on_the_crates_below_it() {
    let problems: Vec<_> = CRATES
        .iter()
        .flat_map(|krate| problems(krate, &read(&manifest(krate.name))))
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    for krate in CRATES {
        let text = read(&manifest(krate.name));
        let document = Document::parse(text.as_str()).unwrap();
        let declared = dependencies(&document).into_iter().filter(|it| it.normal);
        let declared: Vec<_> = declared
            .filter_map(|dependency| dependency.name.strip_prefix("sirius-"))
            .collect();
        for used in krate.uses {
            assert!(
                declared.contains(used),
                "{} -> {used} is allowed, but nothing needs it",
                krate.name
            );
            let used = CRATES.iter().find(|other| other.name == *used);
            let used = used.unwrap_or_else(|| panic!("{} uses an unknown crate", krate.name));
            assert!(
                used.layer < krate.layer && used.name != TESTKIT,
                "{} -> {} does not point to a lower layer",
                krate.name,
                used.name
            );
        }
    }
}

/// The check above must notice what it is there for.
#[test]
fn a_forbidden_dependency_is_reported_with_file_and_line() {
    let krate = |name| CRATES.iter().find(|krate| krate.name == name).unwrap();
    let cases = [
        // An edge that Cargo accepts, because it closes no cycle.
        ("net", "dependencies", "sirius-cache.workspace = true", true),
        (
            "net",
            "build-dependencies",
            "sirius-cache.workspace = true",
            true,
        ),
        (
            "net",
            "dev-dependencies",
            "sirius-cache.workspace = true",
            true,
        ),
        (
            "net",
            "target.'cfg(unix)'.dependencies",
            "sirius-cache.workspace = true",
            true,
        ),
        ("net", "dependencies", "sirius-core.workspace = true", false),
        (
            "net",
            "dependencies",
            "sirius-testkit.workspace = true",
            true,
        ),
        (
            "net",
            "dev-dependencies",
            "sirius-testkit.workspace = true",
            false,
        ),
        (
            "registry",
            "dependencies",
            "sirius-game.workspace = true",
            true,
        ),
        (
            ROOT,
            "dependencies",
            "sirius-testkit.workspace = true",
            true,
        ),
        ("dispatch", "dependencies", "axum.workspace = true", true),
        (ROOT, "dependencies", "axum.workspace = true", false),
        (ROOT, "dependencies", "sqlx.workspace = true", true),
        (ROOT, "dev-dependencies", "reqwest.workspace = true", false),
        ("game", "dependencies", "sha2.workspace = true", true),
        (
            "dispatch",
            "dev-dependencies",
            "axum.workspace = true",
            false,
        ),
        (
            "client-auth",
            "dependencies",
            "redis.workspace = true",
            true,
        ),
        ("core", "dependencies", "tracing.workspace = true", true),
        ("net", "dependencies", "url = \"2\"", true),
        ("net", "dependencies", "url = { version = \"2\" }", true),
        (
            "net",
            "dependencies",
            "sirius-core = { workspace = true, features = [\"test-support\"] }",
            true,
        ),
        (
            "net",
            "dev-dependencies",
            "sirius-core = { workspace = true, features = [\"test-support\"] }",
            false,
        ),
    ];
    for (name, table, entry, refused) in cases {
        let found = problems(krate(name), &format!("# a comment\n[{table}]\n{entry}\n"));
        assert_eq!(
            found.len(),
            usize::from(refused),
            "{name} {table} {entry}: {found:?}"
        );
        let place = format!("{}:3: ", manifest(name));
        assert!(
            found.iter().all(|problem| problem.starts_with(&place)),
            "{found:?}"
        );
    }
}

/// A crate that is missing in one of the lists would silently lose its tests, its place in the
/// image or its rules.
#[test]
fn every_crate_is_a_member_with_the_shape_of_an_internal_crate() {
    let text = read("Cargo.toml");
    let workspace = Document::parse(text.as_str()).unwrap();
    let list = |key: &str| -> Vec<String> {
        let paths = workspace["workspace"][key].as_array().unwrap().iter();
        paths
            .map(|path| path.as_str().unwrap().to_owned())
            .collect()
    };
    let set = |paths: Vec<String>| {
        let count = paths.len();
        let paths = BTreeSet::from_iter(paths);
        assert_eq!(paths.len(), count, "a path is listed twice");
        paths
    };
    let all = set(CRATES.iter().map(|krate| directory(krate.name)).collect());
    let mut members = list("members");
    members.push(directory(ROOT));
    assert_eq!(set(members), all, "members of Cargo.toml");
    assert_eq!(
        set(list("default-members")),
        all,
        "default-members of Cargo.toml"
    );
    let found = fs::read_dir(root().join("crates"))
        .unwrap()
        .map(|entry| entry.unwrap());
    let found = found.filter(|entry| entry.path().join("Cargo.toml").exists());
    let mut found: Vec<_> = found
        .map(|entry| format!("crates/{}", entry.file_name().into_string().unwrap()))
        .collect();
    found.push(directory(ROOT));
    assert_eq!(set(found), all, "directories in crates/");

    // The release scripts, the Dockerfile and the version check of a tag read these two as text.
    assert_eq!(
        workspace["package"]["name"].as_str(),
        Some("sirius-api-proxy")
    );
    let version = workspace["package"]["version"].as_str().unwrap();
    assert!(text
        .lines()
        .any(|line| line == format!("version = \"{version}\"")));
    for krate in CRATES.iter().filter(|krate| krate.name != ROOT) {
        let path = manifest(krate.name);
        let text = read(&path);
        let document = Document::parse(text.as_str()).unwrap();
        let package = &document["package"];
        assert_eq!(
            package["name"].as_str(),
            Some(&*format!("sirius-{}", krate.name)),
            "{path}"
        );
        // Must differ from the 0.0.1 that cargo-chef gives the empty stand-ins in the image build.
        assert_eq!(package["version"].as_str(), Some("0.0.0"), "{path}");
        assert_eq!(package["publish"].as_bool(), Some(false), "{path}");
        let default = document
            .get("features")
            .and_then(|features| features.get("default"));
        assert!(
            default.is_none(),
            "{path}: features of internal crates are chosen by their users"
        );
    }
    // An alias here would hide a crate from the table.
    let shared = workspace["workspace"]["dependencies"]
        .as_table_like()
        .unwrap();
    for (name, item) in shared.iter() {
        let path = item.get("path").and_then(Item::as_str);
        let expected = name.strip_prefix("sirius-").map(directory);
        assert_eq!(
            path,
            expected.as_deref(),
            "{name} in [workspace.dependencies]"
        );
        assert!(
            item.get("package").is_none(),
            "{name} in [workspace.dependencies]"
        );
    }
}

/// Cargo warns about a dependency that a crate does not use, but not about a version here that no crate
/// inherits.
#[test]
fn every_shared_dependency_has_a_user() {
    let mut used = BTreeSet::new();
    for krate in CRATES {
        let text = read(&manifest(krate.name));
        let document = Document::parse(text.as_str()).unwrap();
        let names = dependencies(&document).into_iter().map(|it| it.name);
        used.extend(names.map(str::to_owned));
    }
    let text = read("Cargo.toml");
    let workspace = Document::parse(text.as_str()).unwrap();
    let shared = workspace["workspace"]["dependencies"].as_table_like();
    let names = shared.unwrap().iter().map(|(name, _)| name);
    let unused: Vec<_> = names.filter(|name| !used.contains(*name)).collect();
    assert!(unused.is_empty(), "[workspace.dependencies]: {unused:?}");
}

/// `cargo tree` of the program for this platform, one package or feature on each line.
fn tree(edges: &str) -> String {
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "tree",
            "--locked",
            "--offline",
            "--package",
            "sirius-api-proxy",
        ])
        .args(["--prefix", "none", "--edges", edges])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn the_released_program_contains_nothing_that_is_only_for_tests() {
    let released = tree("features,normal,build");
    assert!(released.contains("sirius-core v0.0.0"), "{released}");
    let forbidden = |tree: &str| -> Vec<String> {
        let lines = tree.lines();
        lines
            .filter(|line| line.contains(FEATURE) || line.contains("sirius-testkit"))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(forbidden(&released), Vec::<String>::new());
    // The same search finds both where they belong.
    let tested = forbidden(&tree("features,normal,build,dev"));
    assert!(
        tested.iter().any(|line| line.contains(FEATURE)),
        "{tested:?}"
    );
    assert!(
        tested.iter().any(|line| line.contains("sirius-testkit")),
        "{tested:?}"
    );
}

/// Entity tags, status documents and the values in peer replies depend on this order. The
/// feature `preserve_order` of serde_json, which any dependency can switch on, would change it.
#[test]
fn json_objects_are_written_in_key_order() {
    let value: serde_json::Value = serde_json::from_str(r#"{"b":1,"a":{"d":2,"c":3}}"#).unwrap();
    assert_eq!(value.to_string(), r#"{"a":{"c":3,"d":2},"b":1}"#);
}
