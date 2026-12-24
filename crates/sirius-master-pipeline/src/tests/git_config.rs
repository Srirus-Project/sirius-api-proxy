//! Time limits, layout and branch of the Git worker.

use crate::git_stage::Config;
use sirius_core::region::Region;
use sirius_master_git as git;
use std::path::Path;

#[test]
fn master_git_timeout_defaults_and_bounds() {
    assert_eq!(git::Options::default().timeout_seconds, 120);
    let parsed: Config = yaml_serde::from_str("state_directory: x").unwrap();
    assert_eq!(parsed.timeout_seconds, 120);
    assert_eq!(parsed.options().timeout_seconds, 120);
    let configured: Config =
        yaml_serde::from_str("state_directory: x\ntimeout_seconds: 600").unwrap();
    assert_eq!(configured.options().timeout_seconds, 600);
    assert!(yaml_serde::from_str::<Config>("state_directory: x\ntimeout: 30").is_err());
    assert!(yaml_serde::from_str::<Config>("state_directory: x\ntimeout_seconds: -1").is_err());
    for (timeout, valid) in [
        (0, false),
        (9, false),
        (10, true),
        (600, true),
        (601, false),
    ] {
        let options = git::Options {
            timeout_seconds: timeout,
            ..Default::default()
        };
        if valid {
            assert!(options.validate().is_ok(), "{timeout}");
        } else {
            assert!(
                matches!(options.validate(), Err(git::Error::TimeoutConfig)),
                "{timeout}"
            );
        }
    }
    // The branch is still checked first and keeps its own error.
    let invalid_branch = git::Options {
        branch: "a..b".into(),
        ..Default::default()
    };
    assert!(matches!(
        invalid_branch.validate(),
        Err(git::Error::LayoutConfig)
    ));
}

#[test]
fn master_git_layout_and_branch_configuration_is_strict_and_defaults_to_native() {
    let parsed: Config = yaml_serde::from_str("state_directory: ./git\n").unwrap();
    assert_eq!(parsed.layout, git::Layout::Native);
    assert_eq!(parsed.branch, "master-data");
    assert_eq!(parsed.options(), git::Options::default());
    let parsed: Config =
        yaml_serde::from_str("state_directory: ./git\nlayout: indented_root\nbranch: main\n")
            .unwrap();
    assert_eq!(parsed.layout, git::Layout::IndentedRoot);
    assert_eq!(parsed.branch, "main");
    for invalid in [
        "state_directory: ./git\nlayout: pretty\n",
        "state_directory: ./git\nlayout: IndentedRoot\n",
        "state_directory: ./git\nbranches: main\n",
    ] {
        assert!(
            yaml_serde::from_str::<Config>(invalid).is_err(),
            "{invalid}"
        );
    }
    let mut config = parsed;
    let valid = |config: &Config| {
        let snapshots = Path::new("./master");
        config.validate(Region::Jp, Some(snapshots)).is_ok()
    };
    assert!(valid(&config));
    for branch in ["feature/x-1.2", "a_b"] {
        config.branch = branch.into();
        assert!(valid(&config), "{branch}");
    }
    for branch in [
        "",
        "refs/heads/../x",
        "main.lock",
        "main\n",
        "a:b",
        "a@{1}",
        "a*",
    ] {
        config.branch = branch.into();
        assert!(!valid(&config), "{branch:?}");
    }
}
