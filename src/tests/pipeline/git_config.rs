//! Time limits of the Git worker.

#[test]
fn master_git_timeout_defaults_and_bounds() {
    use crate::master_git;
    assert_eq!(master_git::Options::default().timeout_seconds, 120);
    let parsed: crate::master_git_worker::Config =
        yaml_serde::from_str("state_directory: x").unwrap();
    assert_eq!(parsed.timeout_seconds, 120);
    assert_eq!(parsed.options().timeout_seconds, 120);
    let configured: crate::master_git_worker::Config =
        yaml_serde::from_str("state_directory: x\ntimeout_seconds: 600").unwrap();
    assert_eq!(configured.options().timeout_seconds, 600);
    assert!(yaml_serde::from_str::<crate::master_git_worker::Config>(
        "state_directory: x\ntimeout: 30"
    )
    .is_err());
    assert!(yaml_serde::from_str::<crate::master_git_worker::Config>(
        "state_directory: x\ntimeout_seconds: -1"
    )
    .is_err());
    for (timeout, valid) in [
        (0, false),
        (9, false),
        (10, true),
        (600, true),
        (601, false),
    ] {
        let options = master_git::Options {
            timeout_seconds: timeout,
            ..Default::default()
        };
        if valid {
            assert!(options.validate().is_ok(), "{timeout}");
        } else {
            assert!(
                matches!(options.validate(), Err(master_git::Error::TimeoutConfig)),
                "{timeout}"
            );
        }
    }
    // The branch is still checked first and keeps its own error.
    let invalid_branch = master_git::Options {
        branch: "a..b".into(),
        ..Default::default()
    };
    assert!(matches!(
        invalid_branch.validate(),
        Err(master_git::Error::LayoutConfig)
    ));
}
