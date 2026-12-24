//! The server list, which only the Global family has.

use crate::{contract::method, native, normalize_servers, servers::area_json_name, ProtocolBundle};
use prost::Message;
use prost_reflect::DynamicMessage;
use serde_json::json;
use sirius_core::{
    family::Family,
    rpc::{SERVER_LIST, VERSION},
};
use sirius_testkit::paths::protocol_directory;

#[test]
fn global_native_codec_and_protocol_family_are_independent() {
    let bundle = ProtocolBundle::load(&protocol_directory("global")).unwrap();
    assert_eq!(bundle.status.codec, "native");
    assert_eq!(bundle.status.family, Family::Global);
    assert_ne!(
        Some(bundle.status.sha256.as_str()),
        native::fingerprint(Family::Jp)
    );
    let wire = vec![0x0a, 1, b'm', 0x12, 1, b'r'];
    assert_eq!(
        bundle.decode(VERSION, &wire).unwrap(),
        json!({"version":"m","resourceVersion":"r"})
    );
    // The client's descriptor names ServerInfo field 8 `areaID`; the proxy publishes `areaId`.
    let servers = json!({"servers":[{"name":"EN Region","areaID":"3","cdnRoot":"https://cdn.example/prod/en_fixture","apiServerRoot":"https://api.example"}]});
    let method = method(&bundle.pool, SERVER_LIST).unwrap();
    let bytes = DynamicMessage::deserialize(method.output(), servers.clone())
        .unwrap()
        .encode_to_vec();
    let mut decoded = bundle.decode(SERVER_LIST, &bytes).unwrap();
    assert_eq!(decoded, servers);
    normalize_servers(&bundle.pool, &mut decoded);
    assert_eq!(
        decoded,
        json!({"servers":[{"name":"EN Region","areaId":"3","cdnRoot":"https://cdn.example/prod/en_fixture","apiServerRoot":"https://api.example"}]})
    );
    assert_eq!(area_json_name(&bundle.pool).as_deref(), Some("areaID"));
    assert!(bundle.encode(SERVER_LIST, json!({})).unwrap().is_empty());
}
