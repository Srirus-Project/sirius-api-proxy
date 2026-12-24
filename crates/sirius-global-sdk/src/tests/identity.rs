//! What an identity file may contain.

use crate::Identity;
use serde_json::{json, Value};
use sirius_testkit::sdk::device;

fn file(sdk: Value, players: Value) -> Vec<u8> {
    let file = json!({"schema": 1, "sdk": sdk, "device": device(), "players": players});
    serde_json::to_vec(&file).unwrap()
}

#[test]
fn identity_files_hold_sendable_values_and_pins_of_global_regions() {
    let sdk = json!({"uid": 42, "access_key": "key", "mid": 7});
    let players = json!({"hk": {"expected_player_id": "a"}, "kr": {"expected_player_id": "b"}});
    let identity = Identity::parse(&file(sdk.clone(), players)).unwrap();
    assert_eq!(identity.sdk.uid, "42");
    assert_eq!(identity.sdk.id_token, "");
    assert_eq!(identity.sdk.mid.as_deref(), Some("7"));
    let pins: Vec<_> = identity.players.iter().collect();
    assert_eq!(pins, [(&"hk", &"a".to_owned()), (&"kr", &"b".to_owned())]);

    let letters = json!({"uid": "\u{fc}ser", "access_key": "schl\u{fc}ssel"});
    let identity = Identity::parse(&file(letters, json!({}))).unwrap();
    assert_eq!(identity.sdk.access_key, "schl\u{fc}ssel");

    let changed = |key: &str, value: Value| {
        let mut sdk = sdk.clone();
        sdk[key] = value;
        file(sdk, json!({}))
    };
    let pin =
        |region: &str, id: &str| file(sdk.clone(), json!({region: {"expected_player_id": id}}));
    let long = "x".repeat(4097);
    for refused in [
        changed("uid", json!(" ")),
        changed("uid", json!(4.5)),
        changed("access_key", json!(" ")),
        changed("access_key", json!(long)),
        changed("id_token", json!(" ")),
        changed("id_token", json!("line\nbreak")),
        changed("password", json!("x")),
        pin("hk", " "),
        pin("jp", "a"),
        pin("cn", "a"),
        pin("nowhere", "a"),
    ] {
        let error = Identity::parse(&refused).err().map(|e| e.to_string());
        assert_eq!(
            error.as_deref(),
            Some("invalid configuration: invalid Global identity file"),
            "{}",
            String::from_utf8_lossy(&refused)
        );
    }
}
