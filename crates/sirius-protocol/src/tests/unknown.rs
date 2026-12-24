//! What answers contain beyond a bundle: found everywhere, never with a value.

use crate::{contract::method, ProtocolBundle, Unknown, Unknowns};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{json, Value};
use sirius_core::{
    family::Family,
    rpc::{for_family, ANNOUNCEMENT, PLAYER_DATA, VERSION},
};
use sirius_testkit::{
    paths::{protocol_directory, workspace_root},
    protocol::{copy_protocol_bundle, edit_version_proto, populated_proto},
};

/// The shipped JP bundle with something else in the Version answer.
fn bundle_with(version_response: &str) -> ProtocolBundle {
    let directory = copy_protocol_bundle();
    edit_version_proto(directory.path(), "string version = 1;", version_response);
    ProtocolBundle::load(directory.path()).unwrap()
}

fn answer(pool: &DescriptorPool, route: &str, value: Value) -> Vec<u8> {
    let output = method(pool, route).unwrap().output();
    let message = DynamicMessage::deserialize(output, value).unwrap();
    message.encode_to_vec()
}

fn field(definition: &str, number: u32, wire_type: &'static str) -> Unknown {
    Unknown::Field {
        definition: definition.into(),
        number,
        wire_type,
    }
}

fn enum_value(definition: &str, number: i32) -> Unknown {
    Unknown::EnumValue {
        definition: definition.into(),
        number,
    }
}

/// In their fixed order.
fn list(unknown: &Unknowns) -> Vec<Unknown> {
    Unknowns::default().add(unknown.clone())
}

#[test]
fn the_previous_bundle_names_what_the_next_version_of_the_game_added() {
    let next = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    let previous = ProtocolBundle::load(&workspace_root().join("protocol/sirius/1.0.3")).unwrap();
    let costume = json!([{"characterId":"7","costumeGroupId":"9"}]);
    for (route, value, expected) in [
        (
            ANNOUNCEMENT,
            json!({"announcement":{"title":"t","platform":"ANNOUNCEMENT_PLATFORM_ANDROID"}}),
            vec![field("entity.Announcement", 16, "varint")],
        ),
        (
            PLAYER_DATA,
            json!({"playerData":{"characterCurrentCostumes":costume,"characterUnlockedCostumes":costume},
                "notification":{"characterUnlockedCostumes":costume}}),
            vec![
                field("entity.Notification", 9, "length_delimited"),
                field("entity.PlayerData", 61, "length_delimited"),
                field("entity.PlayerData", 62, "length_delimited"),
            ],
        ),
    ] {
        let bytes = answer(&next.pool, route, value);
        assert_eq!(list(&previous.unknown(route, &bytes).unwrap()), expected);
        assert!(next.unknown(route, &bytes).unwrap().is_empty());
    }
}

#[test]
fn lists_maps_and_nested_messages_are_looked_through() {
    let known = "string version = 1;
        enum Kind { NONE = 0; }
        message Inner { Kind kind = 1; }
        Inner inner = 2;
        repeated Inner inners = 3;
        map<string, Inner> by_name = 4;
        repeated Kind kinds = 5;
        map<int32, Kind> kinds_by_number = 6;
        Kind kind = 7;";
    let bundle = bundle_with(known);
    let newer = bundle_with(
        &known
            .replace("NONE = 0;", "NONE = 0; A = 1; B = 2; C = 3; D = 4; E = 5;")
            .replace(
                "Kind kind = 1;",
                "Kind kind = 1; fixed64 a = 10; fixed32 b = 11; string c = 12; sint32 d = 13;",
            ),
    );
    let newer = answer(
        &newer.pool,
        VERSION,
        json!({"version":"v",
            "inner":{"a":"77777"},
            "inners":[{"kind":"NONE"},{"b":77777},{"b":77777,"kind":"A"}],
            "byName":{"SECRET":{"c":"SECRET"}},
            "kinds":["NONE","B"],
            "kindsByNumber":{"77777":"C"},
            "kind":"D"}),
    );
    // A group, which only the syntax before proto3 has.
    let bytes = [newer.as_slice(), &[14 << 3 | 3, 14 << 3 | 4]].concat();
    let inner = "app.masterdata.VersionResponse.Inner";
    let kind = "app.masterdata.VersionResponse.Kind";
    let unknown = bundle.unknown(VERSION, &bytes).unwrap();
    assert_eq!(
        list(&unknown),
        [
            field("app.masterdata.VersionResponse", 14, "group"),
            field(inner, 10, "fixed64"),
            field(inner, 11, "fixed32"),
            field(inner, 12, "length_delimited"),
            enum_value(kind, 1),
            enum_value(kind, 2),
            enum_value(kind, 3),
            enum_value(kind, 4),
        ]
    );
    let text = serde_json::to_string(&unknown).unwrap();
    assert!(!text.contains("SECRET") && !text.contains("77777"));
    assert!(text.starts_with(
        r#"[{"kind":"field","definition":"app.masterdata.VersionResponse","number":14,"wire_type":"group"}"#
    ));
    let last = format!(r#"{{"kind":"enum_value","definition":"{kind}","number":4}}]"#);
    assert!(text.ends_with(&last), "{text}");
}

#[test]
fn a_message_of_the_bundle_contains_nothing_unknown() {
    for family in [Family::Jp, Family::Global] {
        let (family, routes) = (family.name(), for_family(family));
        let native = ProtocolBundle::load(&protocol_directory(family)).unwrap();
        let mut dynamic = ProtocolBundle::load(&protocol_directory(family)).unwrap();
        dynamic.status.codec = "dynamic";
        for route in routes {
            let output = method(&native.pool, route).unwrap().output();
            let known = answer(&native.pool, route, populated_proto(output, 6, false));
            assert_eq!(native.unknown(route, &known).unwrap(), Unknowns::default());
            assert_eq!(native.decode_answer(route, &known).unwrap().unknown, None);
            let reflected = dynamic.decode_answer(route, &known).unwrap();
            assert_eq!(reflected.unknown, Some(Unknowns::default()), "{route}");
        }
    }
}

/// The generated codec has no way to write a number without a name, so such an answer is decoded
/// with reflection and says itself what is unknown.
#[test]
fn an_unnamed_enum_number_is_reported_without_a_second_decoding() {
    let native = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
    let value = json!({"announcement":{"title":"t","platform":77}});
    let bytes = answer(&native.pool, ANNOUNCEMENT, value.clone());
    let decoded = native.decode_answer(ANNOUNCEMENT, &bytes).unwrap();
    assert_eq!(decoded.value, value);
    assert_eq!(
        list(&decoded.unknown.unwrap()),
        [enum_value("entity.AnnouncementPlatform", 77)]
    );
}

#[test]
fn a_collection_reports_each_one_once_and_is_limited() {
    let numbers = |range: std::ops::Range<u32>| {
        // Field numbers from 100 on take two bytes in front of an empty string.
        let fields = range.flat_map(|n| {
            let key = (100 + n) << 3 | 2;
            [key as u8 | 0x80, (key >> 7) as u8, 0]
        });
        let bytes: Vec<u8> = fields.collect();
        let bundle = ProtocolBundle::load(&protocol_directory("jp")).unwrap();
        bundle.unknown(VERSION, &bytes).unwrap()
    };
    let mut seen = Unknowns::default();
    let name = "app.masterdata.VersionResponse";
    assert_eq!(
        seen.add(numbers(0..2)),
        [
            field(name, 100, "length_delimited"),
            field(name, 101, "length_delimited")
        ]
    );
    assert_eq!(
        seen.add(numbers(1..3)),
        [field(name, 102, "length_delimited")]
    );
    assert_eq!(seen.add(numbers(0..3)), []);
    // One message alone cannot bring more than the limit either.
    let many = numbers(0..1000);
    assert_eq!(list(&many).len(), 64);
    assert_eq!(seen.add(many).len(), 61);
    assert_eq!(seen.add(numbers(500..600)), []);
    assert_eq!(list(&seen).len(), 64);
}
