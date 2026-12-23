//! The indented root layout and its JSON formatting.

use crate::tests::support::{git_output, install_plain_master, master_git_message, registry_scope};
use serde_json::Value;

/// Remove insignificant whitespace (outside strings) without interpreting any token.
fn strip_json_whitespace(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut in_string, mut escaped) = (false, false);
    for &b in input {
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if !matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            in_string = b == b'"';
            out.push(b);
        }
    }
    out
}

fn assert_reindent_preserves_tokens(input: &[u8]) -> Vec<u8> {
    let output = crate::master_git::reindent(input).unwrap();
    assert_eq!(strip_json_whitespace(&output), strip_json_whitespace(input));
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        serde_json::from_slice::<Value>(input).unwrap()
    );
    assert!(output.ends_with(b"\n") && !output.ends_with(b"\n\n"));
    // Idempotent: formatting the formatted document changes nothing.
    assert_eq!(crate::master_git::reindent(&output).unwrap(), output);
    output
}

const INDENT_FIXTURE: &str = concat!(
    "{\"b\":1,\"a\":[1.0,1e3,-0,1E+3,0.5e-7,-12.50],\"a\":\"dup\",",
    "\"s\":\"q\\\"uote\\nline\\u00e9\\ud83d\\ude00\\\\\",\"e\":{},\"f\":[ ],",
    "\"n\":{\"x\":[[],[{}],[1,[2,[3]]]],\"y\":null,\"z\":true},",
    "\"u\":\"日本\", \"p\":\" a, b: {c} [d] \\t\" ,\r\n \"w\": { \"k\" : false }}"
);

const INDENT_EXPECTED: &str = r#"{
  "b": 1,
  "a": [
    1.0,
    1e3,
    -0,
    1E+3,
    0.5e-7,
    -12.50
  ],
  "a": "dup",
  "s": "q\"uote\nline\u00e9\ud83d\ude00\\",
  "e": {},
  "f": [],
  "n": {
    "x": [
      [],
      [
        {}
      ],
      [
        1,
        [
          2,
          [
            3
          ]
        ]
      ]
    ],
    "y": null,
    "z": true
  },
  "u": "日本",
  "p": " a, b: {c} [d] \t",
  "w": {
    "k": false
  }
}
"#;

#[test]
fn master_git_reindent_changes_whitespace_only_with_exact_bytes() {
    use crate::master_git::reindent;
    let output = assert_reindent_preserves_tokens(INDENT_FIXTURE.as_bytes());
    assert_eq!(std::str::from_utf8(&output).unwrap(), INDENT_EXPECTED);
    for (input, expected) in [
        ("[]", "[]\n"),
        (" { } ", "{}\n"),
        ("[\n]", "[]\n"),
        ("-0", "-0\n"),
        ("\"\\u0000\\/\"", "\"\\u0000\\/\"\n"),
        ("[{\"a\":[]}]", "[\n  {\n    \"a\": []\n  }\n]\n"),
        (
            "{\"\\\"k\\\\\":{\"\":1}}",
            "{\n  \"\\\"k\\\\\": {\n    \"\": 1\n  }\n}\n",
        ),
    ] {
        assert_eq!(
            std::str::from_utf8(&assert_reindent_preserves_tokens(input.as_bytes())).unwrap(),
            expected
        );
    }
    for invalid in ["", "   ", "[", "]", "{\"a\":[1}", "\"open"] {
        assert!(reindent(invalid.as_bytes()).is_none(), "{invalid:?}");
    }
    assert_eq!(
        crate::master_git::version_document("1.2.3/0123456789abcdef0123456789abcdef", "a.1_b-2"),
        b"{\n  \"dataVersion\": \"1.2.3/0123456789abcdef0123456789abcdef\",\n  \"assetVersion\": \"a.1_b-2\"\n}\n"
    );
}

#[test]
fn master_git_reindent_property_preserves_every_token_of_generated_documents() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound
        }
    }
    fn space(rng: &mut Rng, out: &mut String) {
        for _ in 0..rng.next(3) {
            out.push([' ', '\t', '\n', '\r'][rng.next(4) as usize]);
        }
    }
    fn string(rng: &mut Rng, out: &mut String) {
        const PARTS: [&str; 12] = [
            "a",
            "Z",
            "\\\"",
            "\\\\",
            "\\n",
            "\\u00e9",
            "\\ud83d\\ude00",
            " ",
            "{",
            "]",
            ",:",
            "日",
        ];
        out.push('"');
        for _ in 0..rng.next(5) {
            out.push_str(PARTS[rng.next(PARTS.len() as u64) as usize]);
        }
        out.push('"');
    }
    fn value(rng: &mut Rng, depth: u32, out: &mut String) {
        const SCALARS: [&str; 12] = [
            "0",
            "-0",
            "1.0",
            "1e3",
            "1E+3",
            "-2.50e-7",
            "123456789012345678901234567890",
            "true",
            "false",
            "null",
            "0.1",
            "-1",
        ];
        match if depth > 4 {
            2 + rng.next(2)
        } else {
            rng.next(4)
        } {
            0 => {
                out.push('{');
                let keys = rng.next(4);
                space(rng, out);
                for i in 0..keys {
                    if i > 0 {
                        out.push(',');
                        space(rng, out);
                    }
                    if rng.next(3) == 0 {
                        out.push_str("\"dup\"");
                    } else {
                        string(rng, out);
                    }
                    space(rng, out);
                    out.push(':');
                    space(rng, out);
                    value(rng, depth + 1, out);
                    space(rng, out);
                }
                out.push('}');
            }
            1 => {
                out.push('[');
                space(rng, out);
                for i in 0..rng.next(4) {
                    if i > 0 {
                        out.push(',');
                        space(rng, out);
                    }
                    value(rng, depth + 1, out);
                    space(rng, out);
                }
                out.push(']');
            }
            2 => string(rng, out),
            _ => out.push_str(SCALARS[rng.next(SCALARS.len() as u64) as usize]),
        }
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..2000 {
        let mut document = String::new();
        space(&mut rng, &mut document);
        value(&mut rng, 0, &mut document);
        space(&mut rng, &mut document);
        assert_reindent_preserves_tokens(document.as_bytes());
        // For canonical serde_json output the result is exactly serde_json's pretty format.
        let canonical: Value = serde_json::from_str(&document).unwrap();
        let pretty = [
            serde_json::to_vec_pretty(&canonical).unwrap(),
            b"\n".to_vec(),
        ]
        .concat();
        assert_eq!(
            crate::master_git::reindent(&serde_json::to_vec(&canonical).unwrap()).unwrap(),
            pretty
        );
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_indented_root_publishes_only_tables_and_version_on_configured_branch() {
    use crate::{master_git, master_registry as registry};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let repository = state.join("repository.git");
    let options = master_git::Options {
        layout: master_git::Layout::IndentedRoot,
        branch: "main".into(),
        ..Default::default()
    };
    let policy = master_git::CommitPolicy::default();
    let commit = |options: master_git::Options| {
        let (source, state, policy) = (source.clone(), state.clone(), policy.clone());
        async move {
            master_git::commit_with_options(&source, &state, registry_scope(), &policy, &options)
                .await
        }
    };
    let git = |args: &[&str]| git_output(&repository, args).unwrap();
    let alpha = INDENT_FIXTURE.as_bytes();
    let beta: &[u8] = b"[{\"id\":1,\"v\":1.0}]";
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-1"),
        &[("MasterAlpha", alpha), ("MasterBeta", beta)],
    );
    let first = commit(options.clone()).await.unwrap();
    assert!(first.changed);
    assert_eq!(git(&["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
    assert!(git_output(
        &repository,
        &["rev-parse", "--verify", "refs/heads/master-data"]
    )
    .is_none());
    assert_eq!(git(&["rev-parse", "refs/heads/main"]).trim(), first.commit);
    assert_eq!(
        git(&[
            "ls-tree",
            "-r",
            "--format=%(objectmode) %(objecttype) %(path)",
            "main"
        ]),
        "100644 blob MasterAlpha.json\n100644 blob MasterBeta.json\n100644 blob version.json\n"
    );
    assert_eq!(git(&["show", "main:MasterAlpha.json"]), INDENT_EXPECTED);
    assert_eq!(
        git(&["show", "main:MasterBeta.json"]),
        "[\n  {\n    \"id\": 1,\n    \"v\": 1.0\n  }\n]\n"
    );
    assert_eq!(
        git(&["show", "main:version.json"]),
        "{\n  \"dataVersion\": \"1.0.0\",\n  \"assetVersion\": \"asset-1\"\n}\n"
    );
    assert_eq!(
        git(&["log", "-1", "--format=%s", "main"]).trim(),
        "Sirius Master jp 1.0.0"
    );
    let manifest: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(&source, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(first.content_sha256, manifest.content_sha256);
    assert_eq!(
        master_git_message(&repository, &first.commit),
        (
            format!(
                "Sirius Master jp 1.0.0\n\nSirius-Content-SHA256: {}\n",
                first.content_sha256
            ),
            first.content_sha256.clone()
        )
    );
    // Repeated publication and an identical reinstall (new snapshot UUID) reuse the commit.
    assert!(!commit(options.clone()).await.unwrap().changed);
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-1"),
        &[("MasterAlpha", alpha), ("MasterBeta", beta)],
    );
    let repeated = commit(options.clone()).await.unwrap();
    assert!(!repeated.changed);
    assert_eq!(repeated.commit, first.commit);
    // Only the asset version changed: version.json differs, so a new commit carries the same
    // content identity as its predecessor. The trailer is not a one-to-one link.
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-2"),
        &[("MasterAlpha", alpha), ("MasterBeta", beta)],
    );
    let asset_only = commit(options.clone()).await.unwrap();
    assert!(asset_only.changed);
    assert_eq!(asset_only.content_sha256, first.content_sha256);
    assert_eq!(git(&["rev-parse", "main^"]).trim(), first.commit);
    assert_eq!(
        master_git_message(&repository, &asset_only.commit),
        master_git_message(&repository, &first.commit)
    );
    assert_eq!(
        git(&["log", "-1", "--format=%s", "main"]).trim(),
        "Sirius Master jp 1.0.0"
    );
    // A table removed upstream disappears from the tree; history is linear.
    install_plain_master(&source, "1.0.1", Some("asset-2"), &[("MasterAlpha", alpha)]);
    let next = commit(options.clone()).await.unwrap();
    assert!(next.changed);
    assert_ne!(next.content_sha256, first.content_sha256);
    assert_eq!(git(&["rev-parse", "main^"]).trim(), asset_only.commit);
    assert_eq!(
        master_git_message(&repository, &next.commit),
        (
            format!(
                "Sirius Master jp 1.0.1\n\nSirius-Content-SHA256: {}\n",
                next.content_sha256
            ),
            next.content_sha256.clone()
        )
    );
    assert_eq!(
        git(&["ls-tree", "--name-only", "main"]),
        "MasterAlpha.json\nversion.json\n"
    );
    assert_eq!(
        git(&["show", "main:version.json"]),
        "{\n  \"dataVersion\": \"1.0.1\",\n  \"assetVersion\": \"asset-2\"\n}\n"
    );
    // The native layout keeps its 1.2.0 tree: provenance never enters sirius-publication.json.
    let native = commit(master_git::Options::default()).await.unwrap();
    assert!(native.changed);
    assert_eq!(
        git(&["ls-tree", "--name-only", "refs/heads/master-data"]),
        "MasterAlpha.json\nsirius-publication.json\n"
    );
    assert_eq!(
        git(&["show", "refs/heads/master-data:MasterAlpha.json"]),
        INDENT_FIXTURE
    );
    let metadata: Value = serde_json::from_str(&git(&[
        "show",
        "refs/heads/master-data:sirius-publication.json",
    ]))
    .unwrap();
    assert!(metadata.get("resource_version").is_none() && metadata.get("snapshot").is_none());
    assert_eq!(git(&["rev-parse", "main"]).trim(), next.commit);
    // Identical tables without recorded provenance: the native tree is unchanged, while the
    // indented publication fails before touching any ref.
    install_plain_master(&source, "1.0.1", None, &[("MasterAlpha", alpha)]);
    let native_again = commit(master_git::Options::default()).await.unwrap();
    assert!(!native_again.changed);
    assert_eq!(native_again.commit, native.commit);
    assert!(matches!(
        commit(options.clone()).await,
        Err(master_git::Error::AssetVersion)
    ));
    assert_eq!(git(&["rev-parse", "main"]).trim(), next.commit);
    assert_eq!(
        git(&["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main\nrefs/heads/master-data\n"
    );
    for branch in [
        "", "HEAD", "-x", ".x", "a..b", "a/", "/a", "a//b", "x.lock", "a b", "a~1", "é",
    ] {
        let invalid = master_git::Options {
            layout: master_git::Layout::IndentedRoot,
            branch: branch.into(),
            ..Default::default()
        };
        assert!(
            matches!(commit(invalid).await, Err(master_git::Error::LayoutConfig)),
            "{branch:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_indented_root_pushes_configured_branch_to_remote() {
    use crate::master_git;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let remote_path = root.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&remote_path)
        .status()
        .unwrap()
        .success());
    let remote = master_git::Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(&remote_path)
            .unwrap()
            .to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    };
    let options = master_git::Options {
        layout: master_git::Layout::IndentedRoot,
        branch: "release/main".into(),
        ..Default::default()
    };
    install_plain_master(
        &source,
        "2.0.0",
        Some("r9"),
        &[("MasterOnly", b"{\"a\":{}}")],
    );
    let policy = master_git::CommitPolicy::default();
    let publish = || {
        master_git::publish_with_options(
            &source,
            &state,
            registry_scope(),
            &remote,
            &policy,
            &options,
        )
    };
    let receipt = publish().await.unwrap();
    assert!(receipt.changed && receipt.remote_verified);
    assert_eq!(
        git_output(
            &remote_path,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        )
        .unwrap(),
        format!("refs/heads/release/main {}\n", receipt.commit)
    );
    assert_eq!(
        git_output(&remote_path, &["show", "release/main:MasterOnly.json"]).unwrap(),
        "{\n  \"a\": {}\n}\n"
    );
    // The pushed commit keeps its trailer.
    assert_eq!(
        master_git_message(&remote_path, &receipt.commit),
        (
            format!(
                "Sirius Master jp 2.0.0\n\nSirius-Content-SHA256: {}\n",
                receipt.content_sha256
            ),
            receipt.content_sha256.clone()
        )
    );
    let again = publish().await.unwrap();
    assert!(!again.changed && again.remote_verified);
    assert_eq!(again.commit, receipt.commit);
}
