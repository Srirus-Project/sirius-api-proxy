//! Wire format of PlayerLogin.

use crate::global_sdk;
use serde_json::json;
use sirius_core::rpc::{PLAYER_LOGIN, WHOAMI};

#[test]
fn player_login_wire_format_matches_verified_probe_bytes() {
    let bundle =
        crate::protocol::ProtocolBundle::load(&crate::config::default_global_protocol_directory())
            .unwrap();
    assert_eq!(bundle.status.codec, "native");
    let sdk = global_sdk::SdkAccount {
        uid: "4242".into(),
        access_key: "ak~x y*z".into(),
        id_token: "idt".into(),
        mid: None,
    };
    let device: global_sdk::Device = serde_json::from_value(json!({
        "udid": "u", "model": "m", "pf_ver": "12", "dp": "1*1", "net": "4", "lang": "en",
        "time_zone": "UTC", "isRoot": "0", "unity_device_model": "Samsung SM-S9180",
        "unity_operating_system": "Android OS 12 / API-32 (W528JS/224)",
        "unity_device_id": "0123456789abcdef0123456789abcdef"}))
    .unwrap();
    let request = crate::global_account::login_request(&sdk, &device, "1.0.1");
    // global_login_probe.py encode_message(LOGIN_REQ_SCHEMA, ...) for the same values:
    // platform 0 and uuid.adId "" are omitted, area 6, channel 2001, brand 5.
    let expected = "0a04343234321208616b7e7820792a7a221053616d73756e6720534d2d53393138302a23416e64726f6964204f53203132202f204150492d33322028573532384a532f323234293205312e302e313a22122030313233343536373839616263646566303132333435363738396162636465664213636f6d2e62696c6962696c692e73697269757350d10f580560066a03696474";
    let encoded = bundle.encode(PLAYER_LOGIN, request).unwrap();
    let hex = encoded
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert_eq!(hex, expected);
    let hex = "0a0f0a057069642d311206637265642d31120531363834311a0d676c6f62616c207365727665722001";
    let response = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let session =
        crate::global_account::parse_login(&bundle.decode(PLAYER_LOGIN, &response).unwrap())
            .unwrap();
    assert_eq!(
        (session.player_id.as_str(), session.credential.as_str()),
        ("pid-1", "cred-1")
    );
    assert!(session.is_new_user);
    assert_eq!(session.cp_server_name, "global server");
    // The Global bundle has no Whoami RPC at all.
    assert!(crate::protocol::method(&bundle.pool, WHOAMI).is_err());
}
