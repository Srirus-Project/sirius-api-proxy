//! The shipped example configurations.

use crate::config::Config;
use sirius_testkit::files::lf;

fn uncomment_block(source: &str, header: &str) -> String {
    uncomment_blocks(source, header, None)
}

/// Remove the leading `# ` from the commented block that starts with `header`: every such block,
/// or only the `occurrence`-th one (0-based) when an example documents alternatives.
fn uncomment_blocks(source: &str, header: &str, occurrence: Option<usize>) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    let mut seen = 0;
    for line in source.lines() {
        if line == format!("# {header}") {
            inside = occurrence.is_none_or(|n| n == seen);
            seen += 1;
        } else if inside && !line.starts_with("#   ") {
            inside = false;
        }
        out.push(if inside { &line[2..] } else { line });
    }
    out.join("\n")
}

#[test]
fn every_shipped_example_parses_including_documented_optional_blocks() {
    use crate::config::DeploymentConfig;
    let multi = &lf(include_str!(
        "../../../sirius-multi-region-config.example.yaml"
    ));
    assert!(matches!(
        DeploymentConfig::parse(multi).unwrap(),
        DeploymentConfig::Multi(_)
    ));
    let blocks = [
        "tls:",
        "access_log:",
        "http_compression:",
        "metrics:",
        "region_health:",
    ];
    let optional = blocks.iter().fold(multi.to_owned(), |text, block| {
        uncomment_block(&text, block)
    });
    for block in blocks {
        assert!(optional.contains(&format!("\n{block}\n")), "{block}");
    }
    let DeploymentConfig::Multi(parsed) = DeploymentConfig::parse(&optional).unwrap() else {
        panic!("multi-region example");
    };
    assert!(parsed.http_compression.unwrap().enabled);
    // A commented block inside of a region.
    let tokens = multi
        .replace(
            "\n    # internal_token_envs:\n",
            "\n    internal_token_envs:\n",
        )
        .replace("\n    #   ", "\n      ");
    let DeploymentConfig::Multi(parsed) = DeploymentConfig::parse(&tokens).unwrap() else {
        panic!("multi-region example");
    };
    let tokens = &parsed.regions["jp"].internal_token_envs;
    assert!(tokens.resource_read.is_some() && tokens.master_notify.is_some());
    // A second address, as the three files that listen offer it.
    let second = |text: &str| {
        let text = text.replace("\n# internal_listen: ", "\ninternal_listen: ");
        assert!(text.contains("\ninternal_listen: "));
        text
    };
    let single = lf(include_str!("../../../sirius-api-config.example.yaml"));
    for text in [multi, &single] {
        let parsed = DeploymentConfig::parse(&second(text)).unwrap();
        parsed.validate().unwrap();
        assert!(parsed.process().internal_listen.is_some());
    }
    let registry = lf(include_str!("../../../docs/examples/master-registry.yaml"));
    let parsed: sirius_registry::Config = yaml_serde::from_str(&second(&registry)).unwrap();
    parsed.validate().unwrap();
    assert!(parsed.internal_listen.is_some());
    for (region, source) in [
        ("en", include_str!("../../../docs/examples/en.yaml")),
        ("hk", include_str!("../../../docs/examples/hk.yaml")),
        ("kr", include_str!("../../../docs/examples/kr.yaml")),
    ] {
        let source = &lf(source);
        match DeploymentConfig::parse(source).unwrap() {
            DeploymentConfig::Single(c) => {
                assert_eq!(c.region.name(), region);
                assert!(c.master_update.is_none() && c.cdn_credential_env.is_empty());
                assert!(c.resource_snapshot.is_none());
                assert!(!c.default_cdn_root.contains("example.invalid"));
            }
            DeploymentConfig::Multi(_) => panic!("{region} example must be single-region"),
        }
        // The documented optional Master blocks validate once uncommented.
        let uncommented = source
            .lines()
            .map(
                |line| match line.find("# \"").or_else(|| line.find("#   \"")) {
                    Some(at) if line[..at].trim().is_empty() => line.replacen("# ", "", 1),
                    _ => line.into(),
                },
            )
            .collect::<Vec<_>>()
            .join("\n");
        let repository = if region == "hk" {
            "HK"
        } else {
            &region.to_uppercase()
        };
        std::env::set_var(
            format!("SIRIUS_MASTER_GIT_{repository}_AUTHORIZATION"),
            format!("Authorization: Bearer git-{}", repository.to_lowercase()),
        );
        let DeploymentConfig::Single(c) = DeploymentConfig::parse(&uncommented).unwrap() else {
            panic!("{region} example must be single-region");
        };
        let update = c.master_update.as_ref().unwrap();
        assert_eq!(
            update.cdn_authorization,
            sirius_net::authorization::CdnAuthorization::None
        );
        assert_eq!(
            c.resource_snapshot.as_ref().unwrap().cdn_authorization,
            sirius_net::authorization::CdnAuthorization::None
        );
        assert_eq!(
            c.master_git.as_ref().unwrap().layout,
            sirius_master_git::Layout::IndentedRoot
        );
        assert!(c.accounts[0].global_identity_file.is_some() && c.global_login.is_some());
    }
    // The identity template has the documented schema (placeholders only).
    let identity = sirius_global_sdk::Identity::parse(include_bytes!(
        "../../../docs/examples/global-identity.example.json"
    ))
    .unwrap();
    assert!(identity.sdk.uid.starts_with("REPLACE_WITH_"));
    // Every commented optional block of the single-region example parses once uncommented, so
    // a misspelled documented key fails here (unknown fields are rejected). master_update and
    // master_sync are alternatives and are checked one at a time.
    let single = &lf(include_str!("../../../sirius-api-config.example.yaml"));
    for block in [
        "master_update:",
        "master_sync:",
        "master_retention:",
        "accounts:",
        "tls:",
        "access_log:",
        "http_compression:",
        "metrics:",
        "region_health:",
        "logging:",
        "asset_dispatch:",
        "node_routing:",
        "master_notify:",
        "master_git:",
        "master_database:",
        "client_auth:",
        "internal_token_envs:",
    ] {
        let uncommented = uncomment_block(single, block);
        assert!(uncommented.contains(&format!("\n{block}\n")), "{block}");
        yaml_serde::from_str::<Config>(&uncommented).unwrap();
    }
    // The nested commented signing block of master_git parses as well.
    let git = uncomment_block(single, "master_git:")
        .replace("\n    # signing:\n", "\n    signing:\n")
        .replace("\n    #   ", "\n      ");
    let git = yaml_serde::from_str::<Config>(&git)
        .unwrap()
        .master_git
        .unwrap();
    assert!(git.commit.signing.is_some() && git.remote.is_some());
    let registry = &lf(include_str!("../../../docs/examples/master-registry.yaml"));
    yaml_serde::from_str::<sirius_registry::Config>(registry).unwrap();
    for block in blocks {
        let uncommented = uncomment_block(registry, block);
        assert!(uncommented.contains(&format!("\n{block}\n")), "{block}");
        yaml_serde::from_str::<sirius_registry::Config>(&uncommented).unwrap();
    }
    let notify = uncomment_block(registry, "notify:");
    assert!(notify.contains("\nnotify:\n"));
    let parsed: sirius_registry::Config = yaml_serde::from_str(&notify).unwrap();
    assert_eq!(parsed.notify.unwrap().targets.len(), 1);
    // The two documented owner variants (synchronizing and local-only) parse one at a time.
    for (occurrence, synchronizing) in [(0, true), (1, false)] {
        let owner = uncomment_blocks(registry, "owner:", Some(occurrence));
        let parsed: sirius_registry::Config = yaml_serde::from_str(&owner).unwrap();
        let owner = parsed.owner.unwrap();
        assert_eq!(owner.source.is_some(), synchronizing);
        assert_eq!(owner.local_interval_seconds.is_some(), !synchronizing);
        assert_eq!(owner.retention.is_some(), synchronizing);
        let notify = &owner.internal_token_envs.master_notify;
        assert_eq!(notify.is_some(), synchronizing);
    }
    // The documented PostgreSQL backend replaces the files backend.
    let files = "backend:\n  kind: files\n  directory: ./master\n";
    assert!(registry.contains(files));
    let postgres = uncomment_block(&registry.replace(files, ""), "backend:");
    let parsed: sirius_registry::Config = yaml_serde::from_str(&postgres).unwrap();
    assert!(matches!(
        parsed.backend,
        sirius_registry::Backend::Postgres { .. }
    ));
    let database = &lf(include_str!("../../../docs/examples/master-database.yaml"));
    yaml_serde::from_str::<sirius_master_db::Import>(database).unwrap();
    let certificate = database.replace("  # root_certificate:", "  root_certificate:");
    assert_ne!(certificate, *database);
    let parsed: sirius_master_db::Import = yaml_serde::from_str(&certificate).unwrap();
    assert!(parsed.database.root_certificate.is_some());
}
