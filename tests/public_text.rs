//! What this public repository may say: nothing about private machines, and no path that is gone.
//!
//! The files come from the directories and not from Git, because the copies in a build container
//! and in a source archive have no `.git`. A bare host name looks like any other word, so no test
//! can find one.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::{Ipv4Addr, Ipv6Addr},
    path::Path,
};
use toml_edit::Document;

/// It has to name what it looks for.
const THIS_FILE: &str = "tests/public_text.rs";
/// Addresses of nobody's network for the tests of trusted proxies, because the addresses that are
/// reserved for examples are in no private range.
const EXAMPLES: &[&str] = &["10.0.0.0", "10.0.0.2", "fd00::", "fd00::1"];
/// The directories whose paths the documents name from the root of the repository.
const ROOTS: &[&str] = &[
    ".github/",
    "crates/",
    "docs/",
    "protocol/",
    "scripts/",
    "src/",
    "tests/",
];

/// The text of every file by its path from the root of the repository, always with `/`.
fn files() -> BTreeMap<String, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ignored = fs::read_to_string(root.join(".gitignore")).unwrap();
    let ignored: Vec<_> = ignored
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let mut files = BTreeMap::new();
    collect(root, "", &ignored, &mut files);
    // Whoever searches nothing finds nothing.
    for known in [
        ".github/workflows/ci.yml",
        "AGENTS.md",
        "Dockerfile",
        "crates/sirius-core/src/lib.rs",
        "docs/ARCHITECTURE.md",
        "sirius-api-config.example.yaml",
        "src/main.rs",
        THIS_FILE,
    ] {
        assert!(files.contains_key(known), "{known} was not searched");
    }
    files
}
fn collect(directory: &Path, prefix: &str, ignored: &[&str], files: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let path = format!("{prefix}{}", entry.file_name().into_string().unwrap());
        let kind = entry.file_type().unwrap();
        // In a linked worktree `.git` is a file.
        if path == ".git"
            || ignored
                .iter()
                .any(|rule| ignores(rule, &path, kind.is_dir()))
        {
            continue;
        }
        if kind.is_dir() {
            collect(&entry.path(), &format!("{path}/"), ignored, files);
        } else if kind.is_file() {
            let text = String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).into_owned();
            files.insert(path, text);
        }
    }
}
/// The part of the rules of `.gitignore` that the one of this repository uses.
fn ignores(rule: &str, path: &str, is_directory: bool) -> bool {
    assert!(!rule.starts_with('!'), "{rule} is not understood here");
    let (rule, fits) = match rule.strip_suffix('/') {
        Some(rule) => (rule, is_directory),
        None => (rule, true),
    };
    let name = path.rsplit('/').next().unwrap();
    fits && match rule.strip_prefix('/') {
        Some(rule) => same_path(rule, path),
        None => same_name(rule, name),
    }
}
/// `*` stands for any part of a name, but never for a `/`.
fn same_path(pattern: &str, path: &str) -> bool {
    let (mut patterns, mut names) = (pattern.split('/'), path.split('/'));
    loop {
        match (patterns.next(), names.next()) {
            (None, None) => return true,
            (Some(pattern), Some(name)) if same_name(pattern, name) => {}
            _ => return false,
        }
    }
}
fn same_name(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    name.strip_prefix(start).is_some_and(|name| {
        let mut ends = name.char_indices().map(|(end, _)| end).chain([name.len()]);
        ends.any(|end| same_name(rest, &name[end..]))
    })
}

/// What `line` says about a private network or somebody's computer.
fn private(line: &str) -> Vec<&str> {
    let v4 = line
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .map(|word| word.trim_matches('.'))
        .filter(|word| {
            word.parse::<Ipv4Addr>().is_ok_and(|address| {
                let [first, second, ..] = address.octets();
                // Tailscale gives addresses from 100.64.0.0/10.
                address.is_private() || (first == 100 && (64..128).contains(&second))
            })
        });
    let v6 = line
        .split(|c: char| !c.is_ascii_hexdigit() && c != ':')
        // The colon of the sentence may stand next to the address.
        .flat_map(|word| BTreeSet::from([word, word.trim_matches(':')]))
        .filter(|word| {
            word.parse::<Ipv6Addr>()
                .is_ok_and(|address| address.segments()[0] & 0xfe00 == 0xfc00)
        });
    let addresses = v4.chain(v6).filter(|word| !EXAMPLES.contains(word));
    let names = [".ts.net", "/Users/", "/home/", "/root/", "\\Users\\"];
    let names = names.into_iter().filter(|name| line.contains(name));
    addresses.chain(names).collect()
}

#[test]
fn no_file_names_a_private_address_or_a_home_directory() {
    let mut problems = Vec::new();
    for (path, text) in files() {
        if path == THIS_FILE {
            continue;
        }
        for (number, line) in text.lines().enumerate() {
            for found in private(line) {
                problems.push(format!("{path}:{}: {found}", number + 1));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The check above must notice what it is there for, and nothing else.
#[test]
fn private_addresses_and_home_directories_are_told_from_public_text() {
    for line in [
        "ssh 10.1.2.3",
        "origin: http://172.16.0.9:9999/",
        "172.31.255.254",
        "at 192.168.1.10.",
        "\"100.64.0.1\"",
        "::ffff:100.127.255.254",
        "http://[fd7a:115c:a1e0::5]:9999",
        "address:fd00::2: refused",
        "https://node.tail0000.ts.net/",
        "/Users/somebody/project",
        "cd /home/somebody",
        "/root/.ssh/id_ed25519",
        r"C:\Users\somebody",
        r#""C:\\Users\\somebody""#,
    ] {
        assert_eq!(private(line).len(), 1, "{line}: {:?}", private(line));
    }
    for line in [
        "9.255.255.255, 11.0.0.0, 172.15.0.1, 172.32.0.1, 192.167.0.1, 192.169.0.1",
        "100.63.255.255, 100.128.0.0, 127.0.0.1, 0.0.0.0, 192.0.2.10, 203.0.113.7",
        "trusted_proxies: [10.0.0.0/8, fd00::/8], from 10.0.0.2 or fd00::1",
        "client 1.3.0.300, model 1.10.0.0.1, version 10.0.22621.1",
        "2001:db8::1, ::1, fe80::1, std::fd::fc, 10:20:30",
        "/api/users/1, docs/homepage.md, tests.network, chroot/bin",
    ] {
        assert_eq!(private(line), Vec::<&str>::new(), "{line}");
    }
}

/// The repository paths in a line of a document. A path of another repository has its name and
/// revision before it, `Name@revision:src/main.rs`, and is left out, like a part of a URL.
fn named_paths(line: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut previous = None;
    for (start, character) in line.char_indices() {
        let inside = previous.is_some_and(|c: char| c.is_alphanumeric() || "_-./@:".contains(c));
        previous = Some(character);
        let rest = &line[start..];
        if inside || !ROOTS.iter().any(|root| rest.starts_with(root)) {
            continue;
        }
        let mut braces = 0;
        let end = rest.find(|c: char| {
            match c {
                '{' => braces += 1,
                '}' => braces -= 1,
                _ => {}
            }
            let part = c.is_ascii_alphanumeric() || "_-./*<>{}".contains(c);
            !part && !(c == ',' && braces > 0)
        });
        let path = &rest[..end.unwrap_or(rest.len())];
        paths.extend(alternatives(path.trim_end_matches('.')));
    }
    paths
}
/// `{a,b}` stands for each of its parts, and `<name>` for any name.
fn alternatives(path: &str) -> Vec<String> {
    if let Some((start, rest)) = path.split_once('{') {
        let (parts, end) = rest.split_once('}').unwrap_or((rest, ""));
        let parts = parts.split(',');
        return parts
            .flat_map(|part| alternatives(&format!("{start}{part}{end}")))
            .collect();
    }
    match path.split_once('<') {
        Some((start, rest)) => {
            let end = rest.split_once('>').map_or("", |(_, end)| end);
            alternatives(&format!("{start}*{end}"))
        }
        None => vec![path.into()],
    }
}
/// The targets of the Markdown links in a line that lead to a file, from the root of the
/// repository.
fn linked_paths(document: &str, line: &str) -> Vec<String> {
    let targets = line.split("](").skip(1);
    let targets = targets.map(|rest| rest.split([')', '#', ' ']).next().unwrap());
    targets
        .filter(|target| !target.is_empty() && !target.contains(':'))
        .map(|target| {
            let mut path: Vec<_> = document.split('/').collect();
            path.pop();
            for part in target.split('/') {
                match part {
                    "." => {}
                    ".." => assert!(path.pop().is_some(), "{document}: {target}"),
                    part => path.push(part),
                }
            }
            path.join("/")
        })
        .collect()
}

#[test]
fn every_path_in_a_document_exists() {
    let files = files();
    let mut existing = BTreeSet::new();
    for path in files.keys() {
        existing.insert(path.as_str());
        // Every directory above it, with and without the `/` at the end.
        for (slash, _) in path.match_indices('/') {
            existing.extend([&path[..slash], &path[..=slash]]);
        }
    }
    let mut checked = 0;
    let mut problems = Vec::new();
    for (document, text) in files.iter().filter(|(path, _)| path.ends_with(".md")) {
        for (number, line) in text.lines().enumerate() {
            // The notes of a released version describe the files of that version.
            let version = line.strip_prefix("## ").and_then(|v| v.chars().next());
            if document == "CHANGELOG.md" && version.is_some_and(|c| c.is_ascii_digit()) {
                break;
            }
            for path in [named_paths(line), linked_paths(document, line)].concat() {
                checked += 1;
                let exists = match path.contains('*') {
                    true => existing.iter().any(|found| same_path(&path, found)),
                    false => existing.contains(path.as_str()),
                };
                if !exists {
                    problems.push(format!("{document}:{}: {path}", number + 1));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(checked > 300, "only {checked} paths were found");
}

#[test]
fn paths_are_found_in_the_text_of_a_document() {
    for (line, expected) in [
        ("See `src/main.rs`.", &["src/main.rs"][..]),
        (
            "In crates/sirius-core/src/lib.rs, tests/ and docs.",
            &["crates/sirius-core/src/lib.rs", "tests/"],
        ),
        ("Read docs/REGIONS.md.", &["docs/REGIONS.md"]),
        (
            "`docs/examples/{en,hk}.yaml`, `scripts/a.py`",
            &[
                "docs/examples/en.yaml",
                "docs/examples/hk.yaml",
                "scripts/a.py",
            ],
        ),
        ("`src/<area>/*.rs`", &["src/*/*.rs"]),
        ("`src/main.rs:12-30`", &["src/main.rs"]),
        ("`Name@revision:src/main.rs`, `:12-30`", &[]),
        ("https://example.invalid/tree/main/docs/README.md", &[]),
        ("`./src/main.rs`, `/work/src/main.rs`, `mysrc/main.rs`", &[]),
    ] {
        assert_eq!(named_paths(line), expected, "{line}");
    }
    let line = "[a](REGIONS.md#hk), [b](../README.md), [c](#here), [d](https://example.invalid/x)";
    assert_eq!(
        linked_paths("docs/ACCOUNTS.md", line),
        ["docs/REGIONS.md", "README.md"]
    );
    assert!(same_path("src/*/*.rs", "src/cli/git.rs"));
    assert!(!same_path("src/*.rs", "src/cli/git.rs"));
    assert!(!same_path("src/*/*.rs", "src/cli/git.toml"));
}

/// The rows of the crate table in a document: the layer, and the names in the other columns.
fn rows(text: &str) -> Vec<(String, Vec<Vec<String>>)> {
    let is_layer = |name: &str| {
        let number = name.strip_prefix('L').map(str::parse::<u8>);
        name == "tests" || number.is_some_and(|number| number.is_ok())
    };
    let names = |column: &str| {
        let quoted = column.split('`').skip(1).step_by(2);
        quoted.map(str::to_owned).collect()
    };
    let rows = text.lines().filter_map(|line| {
        let row = line.strip_prefix("| ")?.strip_suffix(" |")?;
        let mut columns = row.split(" | ");
        let layer = columns.next().filter(|name| is_layer(name))?;
        Some((layer.to_owned(), columns.map(names).collect()))
    });
    rows.collect()
}

#[test]
fn the_documents_name_every_crate_with_its_layer_and_dependencies() {
    let files = files();
    // The dependencies of every crate as its manifest has them.
    let mut manifests = BTreeMap::new();
    for (path, text) in &files {
        let internal = path.starts_with("crates/") && path.ends_with("/Cargo.toml");
        if !internal && path != "Cargo.toml" {
            continue;
        }
        let manifest = Document::parse(text.as_str()).unwrap();
        let name = manifest["package"]["name"].as_str().unwrap().to_owned();
        let table = manifest["dependencies"].as_table_like().unwrap();
        let uses = table
            .iter()
            .filter_map(|(name, _)| name.strip_prefix("sirius-"));
        manifests.insert(name, uses.map(str::to_owned).collect::<BTreeSet<_>>());
    }

    let mut layers = BTreeMap::new();
    let mut described = BTreeMap::new();
    for (layer, columns) in rows(&files["docs/ARCHITECTURE.md"]) {
        let [name, _, uses] = &columns[..] else {
            panic!(
                "a row of docs/ARCHITECTURE.md has {} columns",
                columns.len() + 1
            );
        };
        layers.insert(name[0].clone(), layer);
        described.insert(name[0].clone(), BTreeSet::from_iter(uses.iter().cloned()));
    }
    let names = |crates: &BTreeMap<String, _>| crates.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&described), names(&manifests), "docs/ARCHITECTURE.md");
    for (name, uses) in &described {
        assert_eq!(uses, &manifests[name], "{name} in docs/ARCHITECTURE.md");
        for used in uses {
            let used = &layers[&format!("sirius-{used}")];
            assert!(*used < layers[name], "{name} uses a crate of {used}");
        }
    }

    let listed = rows(&files["AGENTS.md"]).into_iter();
    let listed = listed.flat_map(|(layer, columns)| {
        let names = columns[0].iter().filter(|name| name.starts_with("sirius-"));
        let names: Vec<_> = names.map(|name| (name.clone(), layer.clone())).collect();
        names
    });
    assert_eq!(listed.collect::<BTreeMap<_, _>>(), layers, "AGENTS.md");
}
