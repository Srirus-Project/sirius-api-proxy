//! What a bundle must contain for the RPCs the proxy sends.
use crate::error::ProtocolError;
use prost_reflect::{
    Cardinality, DescriptorPool, ExtensionDescriptor, FieldDescriptor, Kind, MessageDescriptor,
    MethodDescriptor,
};
use sirius_core::{
    family::Family,
    rpc::{self, *},
};

const SKIP_AUTHENTICATION: &str = "entity.method_options.skip_authentication";

type Check = Result<(), ProtocolError>;

pub fn method(pool: &DescriptorPool, route: &str) -> Result<MethodDescriptor, ProtocolError> {
    let name = route.trim_start_matches('/').rsplit_once('/');
    name.and_then(|(service, name)| Some((pool.get_service_by_name(service)?, name)))
        .and_then(|(service, name)| service.methods().find(|m| m.name() == name))
        .ok_or_else(|| ProtocolError::MissingRpc(route.into()))
}
/// How errors name a field.
pub(crate) fn place(message: &MessageDescriptor, field: &str) -> String {
    format!("field {field} of {}", message.full_name())
}
fn require(met: bool, place: impl FnOnce() -> String) -> Check {
    if met {
        Ok(())
    } else {
        Err(ProtocolError::Contract(place()))
    }
}
fn is(field: Option<FieldDescriptor>, kind: Kind, repeated: bool) -> bool {
    field.is_some_and(|f| f.kind() == kind && f.is_list() == repeated && !f.is_map())
}
fn field(message: &MessageDescriptor, name: &str, kind: Kind, repeated: bool) -> Check {
    let found = message.fields().find(|f| f.json_name() == name);
    require(is(found, kind, repeated), || place(message, name))
}
/// A single field that must keep its number too.
fn numbered(message: &MessageDescriptor, number: u32, name: &str, kind: Kind) -> Check {
    let found = message.get_field(number).filter(|f| f.json_name() == name);
    require(is(found, kind, false), || place(message, name))
}
/// The type of a single field that must hold a message.
fn nested(
    message: &MessageDescriptor,
    number: u32,
    name: &str,
) -> Result<MessageDescriptor, ProtocolError> {
    let found = message
        .get_field(number)
        .filter(|f| f.json_name() == name && !f.is_list() && !f.is_map());
    match found.map(|f| f.kind()) {
        Some(Kind::Message(message)) => Ok(message),
        _ => Err(ProtocolError::Contract(place(message, name))),
    }
}

pub(crate) fn validate(pool: &DescriptorPool, family: Family) -> Check {
    let skip_authentication = pool
        .get_extension_by_name(SKIP_AUTHENTICATION)
        .ok_or_else(|| ProtocolError::Contract(format!("the extension {SKIP_AUTHENTICATION}")))?;
    for route in rpc::contract_for_family(family) {
        let rpc = method(pool, route)?;
        call(route, &rpc, &skip_authentication)?;
        messages(route, &rpc.input(), &rpc.output(), family)?;
    }
    Ok(())
}
/// The properties every RPC must have.
fn call(route: &str, rpc: &MethodDescriptor, skip_authentication: &ExtensionDescriptor) -> Check {
    require(
        !rpc.is_client_streaming() && !rpc.is_server_streaming(),
        || format!("the streaming of {route}"),
    )?;
    let options = rpc.options();
    require(
        options.get_extension(skip_authentication).as_bool() == Some(!rpc::authenticated(route)),
        || format!("the option {SKIP_AUTHENTICATION} of {route}"),
    )?;
    let input = rpc.input();
    let required = input
        .fields()
        .find(|f| f.cardinality() == Cardinality::Required);
    match required {
        Some(field) => Err(ProtocolError::Contract(place(&input, field.json_name()))),
        None => Ok(()),
    }
}
/// The fields the proxy writes into requests and reads from responses.
fn messages(
    route: &str,
    input: &MessageDescriptor,
    output: &MessageDescriptor,
    family: Family,
) -> Check {
    match route {
        ANNOUNCEMENT => field(input, "id", Kind::Int64, false),
        PROFILE => field(input, "playerProfileId", Kind::Int64, false),
        EVENT_RANKING => {
            field(input, "eventId", Kind::Int64, false)?;
            field(input, "ranks", Kind::Int32, true)
        }
        EVENT_DECK => {
            field(input, "eventId", Kind::Int64, false)?;
            field(input, "playerId", Kind::String, false)
        }
        MUSIC_RANKING => field(input, "musicId", Kind::Int64, false),
        CHALLENGE_RANKING => field(input, "challengeMusicId", Kind::Int64, false),
        VERSION => {
            field(output, "version", Kind::String, false)?;
            if family.requires_resource_version() {
                field(output, "resourceVersion", Kind::String, false)?;
            }
            Ok(())
        }
        SERVER_LIST => server_list(output),
        PLAYER_LOGIN => player_login(input, output),
        WHOAMI => field(output, "playerId", Kind::String, false),
        ANNOUNCEMENTS => selected_tab(input),
        _ => Ok(()),
    }
}
fn server_list(output: &MessageDescriptor) -> Check {
    let servers = output
        .get_field(1)
        .filter(|f| f.name() == "servers" && f.is_list() && !f.is_map());
    let Some(Kind::Message(info)) = servers.map(|f| f.kind()) else {
        return Err(ProtocolError::Contract(place(output, "servers")));
    };
    for (number, name) in [
        (1, "name"),
        (2, "cdnRoot"),
        (3, "apiServerRoot"),
        (4, "chatServerRoot"),
        (5, "atServerRoot"),
        (6, "liveServer"),
        (7, "displayName"),
        (9, "ageIconSpriteName"),
    ] {
        numbered(&info, number, name, Kind::String)?;
    }
    // The area ID is checked by number: the client's JSON name is `areaID`.
    require(is(info.get_field(8), Kind::String, false), || {
        place(&info, "areaId")
    })
}
fn player_login(input: &MessageDescriptor, output: &MessageDescriptor) -> Check {
    for (number, name) in [
        (1, "sdkUid"),
        (2, "sdkAccessToken"),
        (4, "deviceModel"),
        (5, "operatingSystem"),
        (6, "clientVersion"),
        (8, "clientPackage"),
        (13, "idToken"),
    ] {
        numbered(input, number, name, Kind::String)?;
    }
    for (number, name) in [
        (3, "platform"),
        (10, "globalChannelId"),
        (11, "brandId"),
        (12, "areaId"),
    ] {
        numbered(input, number, name, Kind::Uint32)?;
    }
    let uuid = nested(input, 7, "uuid")?;
    numbered(&uuid, 1, "adId", Kind::String)?;
    numbered(&uuid, 2, "identifier", Kind::String)?;
    let credential = nested(output, 1, "credential")?;
    numbered(&credential, 1, "id", Kind::String)?;
    numbered(&credential, 2, "credential", Kind::String)?;
    numbered(output, 2, "cpServerId", Kind::String)?;
    numbered(output, 3, "cpServerName", Kind::String)?;
    numbered(output, 4, "isNewUser", Kind::Uint32)
}
/// The API passes the numbers 0 to 2 on as they are.
fn selected_tab(input: &MessageDescriptor) -> Check {
    let tab = input
        .get_field_by_name("selected_tab")
        .filter(|f| f.json_name() == "selectedTab" && !f.is_list());
    let known = match tab.map(|f| f.kind()) {
        Some(Kind::Enum(tabs)) => (0..=2).all(|number| tabs.get_value(number).is_some()),
        _ => false,
    };
    require(known, || place(input, "selectedTab"))
}
