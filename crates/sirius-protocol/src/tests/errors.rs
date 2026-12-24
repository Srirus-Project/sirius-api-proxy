//! The cause of each refusal, and what it is for the rest of the program.

use crate::{ProtocolBundle, ProtocolError, SourceError};
use serde_json::json;
use sirius_core::{
    error::AppError,
    family::Family,
    rpc::{PROFILE, VERSION, WHOAMI},
};
use sirius_testkit::{
    paths::protocol_directory,
    protocol::{copy_protocol_bundle, edit_version_proto},
};
use std::{fs, path::Path};

const VERSION_PROTO: &str = "proto/app/masterdata/masterdata_service.proto";

/// The error for a copy of the JP bundle after `change`. It never names the place on the host.
fn refusal(change: impl FnOnce(&Path)) -> ProtocolError {
    let bundle = copy_protocol_bundle();
    change(bundle.path());
    let error = ProtocolBundle::load(bundle.path()).err().unwrap();
    let texts = [error.to_string(), format!("{error:?}")];
    for text in texts {
        assert!(!text.contains(bundle.path().to_str().unwrap()), "{text}");
    }
    error
}
fn source(change: impl FnOnce(&Path)) -> SourceError {
    match refusal(change) {
        ProtocolError::Source(error) => error,
        other => panic!("{other:?}"),
    }
}
fn manifest(text: &str) -> SourceError {
    source(|bundle| fs::write(bundle.join("bundle.json"), text).unwrap())
}

#[test]
fn unreadable_files_are_named_relative_to_the_bundle() {
    for (name, path) in [
        ("the bundle directory", ""),
        ("bundle.json", "bundle.json"),
        ("proto", "proto"),
    ] {
        let error = source(|bundle| {
            let path = bundle.join(path);
            if path.is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        });
        assert!(matches!(error, SourceError::Unreadable { .. }), "{error:?}");
        assert_eq!(error.to_string(), format!("{name} cannot be read"));
    }
    let error = source(|bundle| fs::write(bundle.join(VERSION_PROTO), [0xff]).unwrap());
    assert_eq!(error.to_string(), format!("{VERSION_PROTO} cannot be read"));
}

#[test]
fn a_broken_manifest_is_its_own_cause() {
    for text in [
        "",
        "{}",
        r#"{"version":"1.0"}"#,
        r#"{"version":"1.0.4","extra":1}"#,
        r#"{"version":"1.0.4","family":"hk"}"#,
    ] {
        let error = manifest(text);
        assert!(
            matches!(error, SourceError::Manifest(_)),
            "{text}: {error:?}"
        );
        assert_eq!(error.to_string(), "bundle.json is not valid");
    }
}

#[test]
fn a_bundle_outside_of_the_limits_is_refused() {
    type Edit = fn(&Path);
    let cases: [(&str, Edit); 4] = [
        ("bundle.json is too large", |bundle| {
            fs::write(bundle.join("bundle.json"), " ".repeat(4097)).unwrap()
        }),
        ("proto contains no .proto file", |bundle| {
            fs::remove_dir_all(bundle.join("proto")).unwrap();
            fs::create_dir(bundle.join("proto")).unwrap();
        }),
        ("proto/app/big.proto is too large", |bundle| {
            let size = 4 * 1024 * 1024 + 1;
            fs::write(bundle.join("proto/app/big.proto"), " ".repeat(size)).unwrap()
        }),
        ("proto contains too many files", |bundle| {
            for number in 0..512 {
                fs::write(bundle.join(format!("proto/{number}.proto")), "").unwrap();
            }
        }),
    ];
    for (text, change) in cases {
        let error = source(change);
        assert!(matches!(error, SourceError::Refused { .. }), "{error:?}");
        assert_eq!(error.to_string(), text);
    }
    let error = source(|bundle| {
        let deep = "d/".repeat(17);
        fs::create_dir_all(bundle.join("proto").join(deep)).unwrap();
    });
    assert!(error.to_string().ends_with("/d is nested too deeply"));
}

#[cfg(unix)]
#[test]
fn links_inside_of_a_bundle_are_refused_by_name() {
    let error = source(|bundle| {
        let link = bundle.join("proto/app/link.proto");
        std::os::unix::fs::symlink(bundle.join(VERSION_PROTO), link).unwrap();
    });
    assert_eq!(error.to_string(), "proto/app/link.proto is a symbolic link");
}

#[test]
fn a_source_that_does_not_compile_is_named() {
    for (old, new) in [
        ("string version = 1;", "string version 1;"),
        ("string version = 1;", ".app.Missing version = 1;"),
        (
            "entity/method_options/method_options.proto",
            "missing.proto",
        ),
    ] {
        let error = source(|bundle| edit_version_proto(bundle, old, new));
        assert!(matches!(error, SourceError::Compile(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            format!("{VERSION_PROTO} does not compile")
        );
    }
}

#[test]
fn a_family_mismatch_is_told_from_a_broken_bundle() {
    let error = manifest(r#"{"version":"1.0.4","family":"cn"}"#);
    assert!(matches!(error, SourceError::Family(Family::Cn)));
    assert_eq!(error.to_string(), "there is no protocol for the family cn");
    // A valid bundle, but not for the region that asked for it.
    let bundle = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    bundle.expect_family(Family::Jp).unwrap();
    let error = bundle.expect_family(Family::Global).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the bundle belongs to the family jp, not to global"
    );
    // JP sources that claim to be Global lack what only Global sends.
    let error = refusal(|bundle| {
        fs::write(
            bundle.join("bundle.json"),
            r#"{"version":"1.0.4","family":"global"}"#,
        )
        .unwrap()
    });
    assert_eq!(
        error.to_string(),
        "field resourceVersion of app.masterdata.VersionResponse does not match the contract"
    );
}

#[test]
fn messages_are_refused_without_their_values() {
    let jp = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    let error = jp
        .encode(PROFILE, json!({"playerProfileId": "secret"}))
        .unwrap_err();
    assert!(matches!(error, ProtocolError::Request));
    assert!(!format!("{error} {error:?}").contains("secret"));
    let error = jp.decode(VERSION, &[0x0a, 9, b'x']).unwrap_err();
    assert!(matches!(error, ProtocolError::Response));
    // The Global bundle has no Whoami.
    let global = ProtocolBundle::load(&protocol_directory("global")).unwrap();
    for error in [
        global.encode(WHOAMI, json!({})).unwrap_err(),
        global.decode(WHOAMI, &[]).unwrap_err(),
    ] {
        assert!(matches!(error, ProtocolError::MissingRpc(route) if route == WHOAMI));
    }
}

/// Clients see these codes and statuses, and the account pool counts some of them as faults.
#[test]
fn every_cause_keeps_its_place_in_the_error_of_the_program() {
    let place = || "place".to_owned();
    let bundle_errors = [
        ProtocolError::Source(SourceError::Family(Family::Cn)),
        ProtocolError::Family {
            expected: Family::Global,
            found: Family::Jp,
        },
        ProtocolError::MissingRpc(place()),
        ProtocolError::Contract(place()),
        ProtocolError::Incompatible(place()),
    ];
    for error in bundle_errors {
        assert!(matches!(error.into(), AppError::ProtocolDefinition));
    }
    assert!(matches!(
        ProtocolError::Request.into(),
        AppError::InvalidRequest
    ));
    assert!(matches!(ProtocolError::Response.into(), AppError::Protocol));
}
