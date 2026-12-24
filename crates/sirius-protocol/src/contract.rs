//! What a bundle must contain for the RPCs the proxy sends.
use prost_reflect::{Cardinality, DescriptorPool, Kind, MessageDescriptor, MethodDescriptor};
use sirius_core::{
    error::AppError,
    family::Family,
    rpc::{self, *},
};

pub fn method(pool: &DescriptorPool, route: &str) -> Result<MethodDescriptor, AppError> {
    let (service, name) = route
        .trim_start_matches('/')
        .rsplit_once('/')
        .ok_or(AppError::ProtocolDefinition)?;
    pool.get_service_by_name(service)
        .and_then(|s| s.methods().find(|m| m.name() == name))
        .ok_or(AppError::ProtocolDefinition)
}
fn invalid<T>() -> Result<T, AppError> {
    Err(AppError::ProtocolDefinition)
}
fn field(
    message: &MessageDescriptor,
    name: &str,
    kind: Kind,
    repeated: bool,
) -> Result<(), AppError> {
    let f = message
        .fields()
        .find(|f| f.json_name() == name)
        .ok_or(AppError::ProtocolDefinition)?;
    if f.kind() != kind || f.is_list() != repeated || f.is_map() {
        return invalid();
    }
    Ok(())
}
/// Field `number` must exist with the given JSON name (when given), kind and cardinality.
fn numbered(
    message: &MessageDescriptor,
    number: u32,
    json: Option<&str>,
    kind: Kind,
    repeated: bool,
) -> Result<(), AppError> {
    let f = message
        .get_field(number)
        .ok_or(AppError::ProtocolDefinition)?;
    if json.is_some_and(|name| f.json_name() != name)
        || f.kind() != kind
        || f.is_list() != repeated
        || f.is_map()
    {
        return invalid();
    }
    Ok(())
}
pub(crate) fn validate_contract(pool: &DescriptorPool, family: Family) -> Result<(), AppError> {
    let skip_auth = pool
        .get_extension_by_name("entity.method_options.skip_authentication")
        .ok_or(AppError::ProtocolDefinition)?;
    for route in rpc::contract_for_family(family) {
        let m = method(pool, route)?;
        if m.is_client_streaming() || m.is_server_streaming() {
            return invalid();
        }
        if m.options().get_extension(&skip_auth).as_bool() != Some(!rpc::authenticated(route)) {
            return invalid();
        }
        if m.input()
            .fields()
            .any(|f| f.cardinality() == Cardinality::Required)
        {
            return invalid();
        }
        match *route {
            ANNOUNCEMENT => field(&m.input(), "id", Kind::Int64, false)?,
            PROFILE => field(&m.input(), "playerProfileId", Kind::Int64, false)?,
            EVENT_RANKING => {
                field(&m.input(), "eventId", Kind::Int64, false)?;
                field(&m.input(), "ranks", Kind::Int32, true)?;
            }
            EVENT_DECK => {
                field(&m.input(), "eventId", Kind::Int64, false)?;
                field(&m.input(), "playerId", Kind::String, false)?;
            }
            MUSIC_RANKING => field(&m.input(), "musicId", Kind::Int64, false)?,
            CHALLENGE_RANKING => field(&m.input(), "challengeMusicId", Kind::Int64, false)?,
            VERSION => {
                field(&m.output(), "version", Kind::String, false)?;
                if family.requires_resource_version() {
                    field(&m.output(), "resourceVersion", Kind::String, false)?;
                }
            }
            rpc::SERVER_LIST => {
                let server = m
                    .output()
                    .get_field(1)
                    .filter(|f| f.name() == "servers")
                    .ok_or(AppError::ProtocolDefinition)?;
                let Kind::Message(info) = server.kind() else {
                    return invalid();
                };
                if !server.is_list() || server.is_map() {
                    return invalid();
                }
                for (number, key) in [
                    (1, "name"),
                    (2, "cdnRoot"),
                    (3, "apiServerRoot"),
                    (4, "chatServerRoot"),
                    (5, "atServerRoot"),
                    (6, "liveServer"),
                    (7, "displayName"),
                    (9, "ageIconSpriteName"),
                ] {
                    numbered(&info, number, Some(key), Kind::String, false)?;
                }
                // The area ID is checked by number: the client's JSON name is `areaID`.
                numbered(&info, 8, None, Kind::String, false)?;
            }
            rpc::PLAYER_LOGIN => {
                let input = m.input();
                for (number, key) in [
                    (1, "sdkUid"),
                    (2, "sdkAccessToken"),
                    (4, "deviceModel"),
                    (5, "operatingSystem"),
                    (6, "clientVersion"),
                    (8, "clientPackage"),
                    (13, "idToken"),
                ] {
                    numbered(&input, number, Some(key), Kind::String, false)?;
                }
                for (number, key) in [
                    (3, "platform"),
                    (10, "globalChannelId"),
                    (11, "brandId"),
                    (12, "areaId"),
                ] {
                    numbered(&input, number, Some(key), Kind::Uint32, false)?;
                }
                let uuid = input.get_field(7).ok_or(AppError::ProtocolDefinition)?;
                let Kind::Message(uuid) = uuid.kind() else {
                    return invalid();
                };
                if input
                    .get_field(7)
                    .is_some_and(|f| f.json_name() != "uuid" || f.is_list())
                {
                    return invalid();
                }
                numbered(&uuid, 1, Some("adId"), Kind::String, false)?;
                numbered(&uuid, 2, Some("identifier"), Kind::String, false)?;
                let output = m.output();
                let credential = output.get_field(1).ok_or(AppError::ProtocolDefinition)?;
                let Kind::Message(credential_type) = credential.kind() else {
                    return invalid();
                };
                if credential.json_name() != "credential" || credential.is_list() {
                    return invalid();
                }
                numbered(&credential_type, 1, Some("id"), Kind::String, false)?;
                numbered(&credential_type, 2, Some("credential"), Kind::String, false)?;
                numbered(&output, 2, Some("cpServerId"), Kind::String, false)?;
                numbered(&output, 3, Some("cpServerName"), Kind::String, false)?;
                numbered(&output, 4, Some("isNewUser"), Kind::Uint32, false)?;
            }
            WHOAMI => field(&m.output(), "playerId", Kind::String, false)?,
            ANNOUNCEMENTS => {
                let f = m
                    .input()
                    .get_field_by_name("selected_tab")
                    .ok_or(AppError::ProtocolDefinition)?;
                let Kind::Enum(e) = f.kind() else {
                    return invalid();
                };
                if f.json_name() != "selectedTab"
                    || f.is_list()
                    || (0..=2).any(|n| e.get_value(n).is_none())
                {
                    return invalid();
                }
            }
            _ => {}
        }
    }
    Ok(())
}
