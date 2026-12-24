//! What a bundle must define, and what may change under a running client. Each case takes one thing
//! away from a shipped bundle or changes it.

use crate::{compatible, contract::validate, ProtocolBundle, ProtocolError};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{json, Value};
use sirius_core::{
    family::Family::{self, Global, Jp},
    rpc,
};
use sirius_testkit::paths::protocol_directory;

type Change = fn(&mut Value);

/// The descriptors of a bundle as JSON, which keeps the options that extensions define.
struct Descriptors {
    pool: DescriptorPool,
    files: Value,
}
impl Descriptors {
    fn of(family: Family) -> Self {
        let pool = ProtocolBundle::load(&protocol_directory(family.name()))
            .unwrap()
            .pool;
        let set = pool.get_message_by_name("google.protobuf.FileDescriptorSet");
        let set = DynamicMessage::decode(set.unwrap(), pool.encode_to_vec().as_slice()).unwrap();
        Self {
            files: serde_json::to_value(set).unwrap(),
            pool,
        }
    }
    /// The pool after `change` was made to the entry `name` (with its package) of `list`.
    fn changed(&self, list: &str, name: &str, change: impl FnOnce(&mut Value)) -> DescriptorPool {
        let mut files = self.files.clone();
        let entries = files["file"].as_array_mut().unwrap().iter_mut();
        let entry = entries
            .filter_map(|file| {
                let name = name.strip_prefix(file["package"].as_str()?)?;
                find(&mut file[list], "name", name.strip_prefix('.')?)
            })
            .next();
        change(entry.unwrap_or_else(|| panic!("no {name} in {list}")));
        let set = self
            .pool
            .get_message_by_name("google.protobuf.FileDescriptorSet");
        let set = DynamicMessage::deserialize(set.unwrap(), files).unwrap();
        DescriptorPool::decode(set.encode_to_vec().as_slice()).unwrap()
    }
    fn field(&self, message: &str, field: &str, change: impl FnOnce(&mut Value)) -> DescriptorPool {
        self.changed("messageType", message, |message| {
            change(find(&mut message["field"], "jsonName", field).unwrap())
        })
    }
    /// The pool after `change` was made to the method of `route`.
    fn method(&self, route: &str, change: impl FnOnce(&mut Value)) -> DescriptorPool {
        let (service, method) = route[1..].rsplit_once('/').unwrap();
        self.changed("service", service, |service| {
            change(find(&mut service["method"], "name", method).unwrap())
        })
    }
}
fn find<'a>(list: &'a mut Value, key: &str, value: &str) -> Option<&'a mut Value> {
    let mut entries = list.as_array_mut()?.iter_mut();
    entries.find(|entry| entry[key] == value)
}

/// Every field the proxy names: it writes these into requests or reads them from responses.
const FIELDS: &[(Family, &str, &[&str])] = &[
    (Jp, "app.masterdata.VersionResponse", &["version"]),
    (Jp, "app.announcement.GetListRequest", &["selectedTab"]),
    (Jp, "app.announcement.GetRequest", &["id"]),
    (
        Jp,
        "app.friend.FindByProfileIDRequest",
        &["playerProfileId"],
    ),
    (Jp, "app.event.GetRankingListRequest", &["eventId", "ranks"]),
    (Jp, "app.event.GetDeckRequest", &["eventId", "playerId"]),
    (Jp, "app.livemusic.GetRankingRequest", &["musicId"]),
    (
        Jp,
        "app.event.GetChallengeMusicRankingRequest",
        &["challengeMusicId"],
    ),
    (Jp, "app.player.WhoamiResponse", &["playerId"]),
    (
        Global,
        "app.masterdata.VersionResponse",
        &["version", "resourceVersion"],
    ),
    (
        Global,
        "app.playerlogin.GetServerListResponse",
        &["servers"],
    ),
    (
        Global,
        "app.playerlogin.ServerInfo",
        &[
            "name",
            "cdnRoot",
            "apiServerRoot",
            "chatServerRoot",
            "atServerRoot",
            "liveServer",
            "displayName",
            "ageIconSpriteName",
        ],
    ),
    (
        Global,
        "app.playerlogin.PlayerLoginRequest",
        &[
            "sdkUid",
            "sdkAccessToken",
            "platform",
            "deviceModel",
            "operatingSystem",
            "clientVersion",
            "uuid",
            "clientPackage",
            "globalChannelId",
            "brandId",
            "areaId",
            "idToken",
        ],
    ),
    (
        Global,
        "app.playerlogin.PlayerUuid",
        &["adId", "identifier"],
    ),
    (Global, "entity.PlayerCredential", &["id", "credential"]),
    (
        Global,
        "app.playerlogin.PlayerLoginResponse",
        &["credential", "cpServerId", "cpServerName", "isNewUser"],
    ),
];

#[test]
fn a_bundle_without_a_field_the_proxy_uses_is_refused_by_name() {
    for family in [Jp, Global] {
        let shipped = Descriptors::of(family);
        for (_, message, fields) in FIELDS.iter().filter(|(of, ..)| *of == family) {
            for field in *fields {
                let place = format!("field {field} of {message}");
                let changes: [(&str, Change); 3] = [
                    ("name", |field| {
                        field["name"] = json!("renamed");
                        field["jsonName"] = json!("renamed");
                    }),
                    ("type", |field| {
                        field["type"] = json!("TYPE_BOOL");
                        field.as_object_mut().unwrap().remove("typeName");
                    }),
                    ("cardinality", |field| {
                        let repeated = field["label"] == "LABEL_REPEATED";
                        field["label"] = json!(if repeated {
                            "LABEL_OPTIONAL"
                        } else {
                            "LABEL_REPEATED"
                        });
                    }),
                ];
                for (what, change) in changes {
                    let pool = shipped.field(message, field, change);
                    let error = validate(&pool, family).expect_err(&place);
                    assert!(
                        matches!(&error, ProtocolError::Contract(found) if *found == place),
                        "{what} of {place}: {error}"
                    );
                }
            }
        }
    }
}

/// The client names it `areaID`, so only its number and type are fixed.
#[test]
fn the_area_of_a_server_is_found_by_number() {
    let shipped = Descriptors::of(Global);
    let area = |change: Change| {
        let pool = shipped.field("app.playerlogin.ServerInfo", "areaID", change);
        validate(&pool, Global)
    };
    area(|field| field["jsonName"] = json!("areaId")).unwrap();
    for change in [(|field| field["number"] = json!(100)) as Change, |field| {
        field["type"] = json!("TYPE_INT32")
    }] {
        assert_eq!(
            area(change).unwrap_err().to_string(),
            "field areaId of app.playerlogin.ServerInfo does not match the contract"
        );
    }
}

#[test]
fn every_rpc_must_exist_be_unary_and_keep_its_authentication() {
    for family in [Jp, Global] {
        let shipped = Descriptors::of(family);
        validate(&shipped.pool, family).unwrap();
        for route in rpc::contract_for_family(family) {
            let error =
                |change: Change| validate(&shipped.method(route, change), family).expect_err(route);
            let missing = error(|method| method["name"] = json!("Renamed"));
            assert!(matches!(missing, ProtocolError::MissingRpc(found) if found == *route));
            for streaming in [
                (|method| method["clientStreaming"] = json!(true)) as Change,
                |method| method["serverStreaming"] = json!(true),
            ] {
                assert_eq!(
                    error(streaming).to_string(),
                    format!("the streaming of {route} does not match the contract")
                );
            }
            // An anonymous call with credentials would leak them, the opposite would always fail.
            let flipped = error(|method| {
                let option = "[entity.method_options.skip_authentication]";
                let skipped = method["options"][option] == true;
                method["options"][option] = json!(!skipped);
            });
            assert_eq!(
                flipped.to_string(),
                format!(
                    "the option entity.method_options.skip_authentication of {route} \
                     does not match the contract"
                )
            );
        }
    }
}

#[test]
fn a_running_client_accepts_only_additions() {
    let shipped = Descriptors::of(Jp);
    let message = "app.masterdata.VersionResponse";
    let field =
        |change: Change| compatible(&shipped.pool, &shipped.field(message, "version", change));
    let whole = |list: &str, name: &str, change: Change| {
        compatible(&shipped.pool, &shipped.changed(list, name, change))
    };
    whole("messageType", message, |message| {
        let mut added = message["field"][0].clone();
        added["name"] = json!("added");
        added["jsonName"] = json!("added");
        added["number"] = json!(2);
        message["field"].as_array_mut().unwrap().push(added);
    })
    .unwrap();
    whole("enumType", "app.announcement.Tab", |tabs| {
        let values = tabs["value"].as_array_mut().unwrap();
        values.push(json!({"name": "ADDED", "number": 3}));
    })
    .unwrap();

    for change in [
        (|field| field["name"] = json!("renamed")) as Change,
        |field| field["jsonName"] = json!("renamed"),
        |field| field["number"] = json!(9),
        |field| field["type"] = json!("TYPE_INT32"),
        |field| field["label"] = json!("LABEL_REPEATED"),
    ] {
        let error = field(change).unwrap_err();
        assert_eq!(
            error.to_string(),
            "field version of app.masterdata.VersionResponse \
             is not compatible with the active bundle"
        );
    }
    let renamed_value = whole("enumType", "app.announcement.Tab", |tabs| {
        tabs["value"][1]["name"] = json!("RENAMED");
    });
    assert!(matches!(
        renamed_value,
        Err(ProtocolError::Incompatible(place))
            if place == "field selectedTab of app.announcement.GetListRequest"
    ));
    let pool = shipped.method(rpc::VERSION, |method| {
        method["outputType"] = json!(".app.masterdata.VersionRequest");
    });
    assert!(matches!(
        compatible(&shipped.pool, &pool),
        Err(ProtocolError::Incompatible(place)) if place == rpc::VERSION
    ));
    let pool = shipped.method(rpc::VERSION, |method| method["name"] = json!("Renamed"));
    assert!(matches!(
        compatible(&shipped.pool, &pool),
        Err(ProtocolError::MissingRpc(route)) if route == rpc::VERSION
    ));
}
