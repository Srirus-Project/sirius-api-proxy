//! Native and dynamic codecs against each other and against known wire bytes.

use crate::{contract::method, native, ProtocolBundle, ProtocolStatus};
use prost::Message;
use prost_reflect::DynamicMessage;
use serde_json::json;
use sirius_core::{
    family::Family,
    rpc::{ANNOUNCEMENT, PLAYER_DATA, ROUTES},
};
use sirius_testkit::{
    paths::{protocol_directory, workspace_root},
    protocol::{message, pool, populated_proto},
};

#[test]
fn native_codecs_match_independent_wire_and_dynamic_json_for_all_exposed_routes() {
    let loaded = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    assert_eq!(loaded.status.codec, "native");
    assert_eq!(
        Some(loaded.status.sha256.as_str()),
        native::fingerprint(Family::Jp)
    );
    let original = pool();
    for route in ROUTES {
        let method = method(&original, route).unwrap();
        for unknown in [false, true] {
            for input in [json!({}), populated_proto(method.input(), 6, unknown)] {
                let expected = DynamicMessage::deserialize(method.input(), input.clone()).unwrap();
                if !unknown {
                    assert!(
                        native::encode(Family::Jp, route, &input).unwrap().is_some(),
                        "native encode {route}"
                    );
                }
                let encoded = loaded.encode(route, input).unwrap();
                assert_eq!(
                    DynamicMessage::decode(method.input(), encoded.as_slice()).unwrap(),
                    expected,
                    "{route}"
                );
            }
            for output in [json!({}), populated_proto(method.output(), 6, unknown)] {
                let message = DynamicMessage::deserialize(method.output(), output).unwrap();
                let expected = serde_json::to_value(&message).unwrap();
                if !unknown {
                    assert!(
                        native::decode(Family::Jp, route, &message.encode_to_vec())
                            .unwrap()
                            .is_some(),
                        "native decode {route}"
                    );
                }
                assert_eq!(
                    loaded.decode(route, &message.encode_to_vec()).unwrap(),
                    expected,
                    "{route}"
                );
            }
        }
        assert!(loaded.decode(route, &[0xff]).is_err());
        assert!(loaded.encode(route, json!({"notAField": true})).is_err());
    }
}

#[test]
fn the_reserved_family_has_no_codec_and_borrows_none() {
    assert_eq!(native::fingerprint(Family::Cn), None);
    for route in ROUTES {
        assert!(native::encode(Family::Cn, route, &json!({})).is_err());
        assert!(native::decode(Family::Cn, route, &[]).is_err());
    }
}

#[test]
fn jp_1_0_4_fields_decode_natively_and_dynamically() {
    let loaded = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    assert_eq!(loaded.status.version, "1.0.4");
    assert_eq!(loaded.status.codec, "native");
    let cases = [
        (
            ANNOUNCEMENT,
            "app.announcement.GetResponse",
            json!({"announcement":{"title":"t","platform":"ANNOUNCEMENT_PLATFORM_ANDROID"}}),
            "/announcement/platform",
            json!("ANNOUNCEMENT_PLATFORM_ANDROID"),
        ),
        (
            PLAYER_DATA,
            "app.player.GetPlayerDataResponse",
            json!({"playerData":{"characterCurrentCostumes":[{"characterId":"7","costumeTarget":2,"costumeGroupId":"9"}],
                "characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]},
                "notification":{"characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]}}),
            "/playerData/characterCurrentCostumes/0/costumeGroupId",
            json!("9"),
        ),
    ];
    for (route, name, value, pointer, expected) in cases {
        let bytes = message(name, value);
        let dynamic = loaded.decode(route, &bytes).unwrap();
        assert_eq!(dynamic.pointer(pointer), Some(&expected), "{route}");
        let native = native::decode(Family::Jp, route, &bytes).unwrap().unwrap();
        assert_eq!(native, dynamic, "{route}");
    }
}

#[test]
fn global_1_0_3_fields_decode_natively_and_dynamically() {
    let loaded = ProtocolBundle::load(&protocol_directory("global")).unwrap();
    assert_eq!(loaded.status.version, "1.0.3");
    assert_eq!(loaded.status.family, Family::Global);
    assert_eq!(loaded.status.codec, "native");
    let dynamic = ProtocolBundle {
        pool: loaded.pool.clone(),
        status: ProtocolStatus {
            codec: "dynamic",
            ..loaded.status.clone()
        },
    };
    // 1.0.1 stays loadable for a restart-based rollback; it has its own fingerprint, so it runs
    // with dynamic codecs and drops the 1.0.3 fields.
    let rollback = ProtocolBundle::load(&workspace_root().join("protocol/global/1.0.1")).unwrap();
    assert_eq!(rollback.status.version, "1.0.1");
    assert_eq!(rollback.status.family, Family::Global);
    assert_eq!(rollback.status.codec, "dynamic");
    let cases = [
        (
            ANNOUNCEMENT,
            json!({"announcement":{"title":"t","platform":"ANNOUNCEMENT_PLATFORM_ANDROID"}}),
            "/announcement/platform",
            json!("ANNOUNCEMENT_PLATFORM_ANDROID"),
        ),
        (
            PLAYER_DATA,
            json!({"playerData":{"characterCurrentCostumes":[{"characterId":"7","costumeTarget":2,"costumeGroupId":"9"}],
                "characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]},
                "notification":{"characterUnlockedCostumes":[{"characterId":"7","costumeGroupId":"9","gotAt":"1"}]}}),
            "/playerData/characterCurrentCostumes/0/costumeGroupId",
            json!("9"),
        ),
    ];
    for (route, value, pointer, expected) in cases {
        let method = method(&loaded.pool, route).unwrap();
        let bytes = DynamicMessage::deserialize(method.output(), value)
            .unwrap()
            .encode_to_vec();
        let native = loaded.decode(route, &bytes).unwrap();
        assert_eq!(native.pointer(pointer), Some(&expected), "{route}");
        assert_eq!(native, dynamic.decode(route, &bytes).unwrap(), "{route}");
        let old = rollback.decode(route, &bytes).unwrap();
        assert_eq!(old.pointer(pointer), None, "{route}");
    }
}
