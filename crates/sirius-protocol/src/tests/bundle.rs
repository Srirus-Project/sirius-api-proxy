//! Compilation, fingerprints and contents of the shipped protocol bundles.

use crate::{compatible, contract::method, native, ProtocolBundle};
use prost::Message;
use prost_reflect::DynamicMessage;
use serde_json::{json, Value};
use sirius_core::{
    family::Family,
    rpc::{ROUTES, VERSION},
};
use sirius_testkit::{
    paths::{protocol_directory, workspace_root},
    protocol::{copy_protocol_bundle, edit_version_proto, message, pool},
};

#[test]
fn proxy_descriptor_and_int64_json_are_lossless() {
    let p = pool();
    assert_eq!(p.services().count(), 6);
    let m = DynamicMessage::deserialize(
        p.get_message_by_name("app.friend.FindByProfileIDRequest")
            .unwrap(),
        json!({"playerProfileId":"9223372036854775807"}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(m).unwrap()["playerProfileId"],
        "9223372036854775807"
    );
}

#[test]
fn proto_sources_compile_against_independent_proxy_descriptor_baseline() {
    let loaded = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    let original = pool();
    assert_eq!(loaded.pool.files().len(), 47);
    assert_eq!(loaded.pool.services().len(), 6);
    assert_eq!(
        loaded.pool.all_messages().len(),
        original.all_messages().len()
    );
    assert_eq!(loaded.pool.all_enums().len(), original.all_enums().len());
    compatible(&original, &loaded.pool).unwrap();
    compatible(&loaded.pool, &original).unwrap();
    let msg = DynamicMessage::deserialize(
        loaded
            .pool
            .get_message_by_name("app.friend.FindByProfileIDRequest")
            .unwrap(),
        json!({"playerProfileId":"9007199254740993"}),
    )
    .unwrap();
    assert_eq!(
        msg.encode_to_vec(),
        message(
            "app.friend.FindByProfileIDRequest",
            json!({"playerProfileId":"9007199254740993"})
        )
    );
}

/// A changed fingerprint would silently select the slower dynamic codec and separate peers. An
/// independent script beside the vectors computed the values.
#[test]
fn shipped_bundles_and_their_codecs_have_the_independent_fingerprints() {
    let vectors = workspace_root().join("tests/fixtures/contracts/vectors.json");
    let vectors: Value = serde_json::from_slice(&std::fs::read(vectors).unwrap()).unwrap();
    for family in [Family::Jp, Family::Global] {
        let bundles = vectors["protocol_bundles"].as_array().unwrap();
        let expected = bundles.iter().find(|b| b["family"] == family.name());
        let expected = expected.unwrap()["sha256"].as_str();
        let status = ProtocolBundle::load(&protocol_directory(family.name()))
            .unwrap()
            .status;
        assert_eq!(Some(status.sha256.as_str()), expected);
        assert_eq!(native::fingerprint(family), expected);
        assert_eq!(status.codec, "native");
    }
}

#[test]
fn native_selection_uses_content_not_path_and_dynamic_startup_supports_new_fields() {
    let directory = copy_protocol_bundle();
    let load = || ProtocolBundle::load(directory.path()).unwrap();
    assert_eq!(load().status.codec, "native");
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "// comment only\n  string version = 1;",
    );
    assert_eq!(load().status.codec, "native");
    // Same version tag, changed schema: must never select the old native codec.
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    let updated = load();
    assert_eq!(updated.status.codec, "dynamic");
    assert_eq!(
        updated.decode(VERSION, &[0x12, 0x01, b'x']).unwrap()["extra"],
        "x"
    );
    // Restoring a complete built-in bundle and restarting returns to native.
    edit_version_proto(directory.path(), "\n  string extra = 2;", "");
    assert_eq!(load().status.codec, "native");
}

#[test]
fn shipped_protocol_and_fixture_contain_only_proxy_dependency_closure() {
    use prost_reflect::Kind;
    use std::collections::BTreeSet;
    let source = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    for p in [source.pool, pool()] {
        let actual_routes: BTreeSet<_> = p
            .services()
            .flat_map(|service| {
                service
                    .methods()
                    .map(|method| format!("/{}/{}", service.full_name(), method.name()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let expected_routes = ROUTES.iter().map(|route| route.to_string()).collect();
        assert_eq!(actual_routes, expected_routes);
        let mut reachable = BTreeSet::new();
        let mut pending = Vec::new();
        for route in ROUTES {
            let method = method(&p, route).unwrap();
            pending.extend([
                Kind::Message(method.input()),
                Kind::Message(method.output()),
            ]);
        }
        while let Some(kind) = pending.pop() {
            match kind {
                Kind::Message(message) => {
                    if reachable.insert(message.full_name().to_owned()) {
                        pending.extend(message.fields().map(|field| field.kind()));
                    }
                }
                Kind::Enum(enumeration) => {
                    reachable.insert(enumeration.full_name().to_owned());
                }
                _ => {}
            }
        }
        let shipped: BTreeSet<_> = p
            .all_messages()
            .map(|m| m.full_name().to_owned())
            .chain(p.all_enums().map(|e| e.full_name().to_owned()))
            .filter(|name| !name.starts_with("google.protobuf."))
            .collect();
        assert_eq!(shipped, reachable, "no unused game types may be shipped");
        assert_eq!(
            p.all_extensions()
                .map(|e| e.full_name().to_owned())
                .collect::<Vec<_>>(),
            ["entity.method_options.skip_authentication"]
        );
        assert_eq!(
            p.files()
                .filter(|f| f.name().starts_with("google/"))
                .map(|f| f.name().to_owned())
                .collect::<Vec<_>>(),
            ["google/protobuf/descriptor.proto"]
        );
    }
}

/// The same files are accepted as a JP bundle, so only the family is the reason.
#[test]
fn bundles_of_the_reserved_or_an_unknown_family_are_refused() {
    let bundle = copy_protocol_bundle();
    let load = |family: &str| {
        std::fs::write(
            bundle.path().join("bundle.json"),
            json!({"version": "1.0.4", "family": family}).to_string(),
        )
        .unwrap();
        ProtocolBundle::load(bundle.path())
    };
    assert_eq!(load("jp").unwrap().status.family, Family::Jp);
    for family in ["cn", "global", "JP", "hk", ""] {
        assert!(load(family).is_err(), "{family}");
    }
}
