//! The public shape of the server list.
use crate::contract::method;
use prost_reflect::{DescriptorPool, Kind};
use sirius_core::rpc;

/// JSON name of `ServerInfo` field 8 (the area ID). The Global client names it `areaID`; the
/// proxy publishes it as `areaId` regardless (see [`normalize_servers`]).
pub(crate) fn area_json_name(pool: &DescriptorPool) -> Option<String> {
    let m = method(pool, rpc::SERVER_LIST).ok()?;
    let Kind::Message(info) = m.output().get_field(1)?.kind() else {
        return None;
    };
    Some(info.get_field(8)?.json_name().to_owned())
}
/// Keep the public `/api/v1/servers` key `areaId` whatever the bundle names field 8.
pub fn normalize_servers(pool: &DescriptorPool, value: &mut serde_json::Value) {
    let Some(name) = area_json_name(pool).filter(|n| n != "areaId") else {
        return;
    };
    if let Some(servers) = value.get_mut("servers").and_then(|v| v.as_array_mut()) {
        for server in servers.iter_mut().filter_map(|s| s.as_object_mut()) {
            if let Some(area) = server.remove(&name) {
                server.insert("areaId".into(), area);
            }
        }
    }
}
