//! Answers that contain what the protocol bundle does not define.

use crate::{
    tests::{
        log::lines,
        support::{client, config, copy_protocol_bundle, edit_version_proto, fixture, Reply},
    },
    GameClient,
};
use prost_reflect::DescriptorPool;
use serde_json::{json, Value};
use sirius_core::rpc::{ANNOUNCEMENT, VERSION};
use sirius_protocol::ProtocolBundle;
use sirius_testkit::{game_server::framed, protocol::message};
use std::sync::Arc;

/// A Version answer whose field 2 holds the text `SECRET`.
fn newer_version_reply() -> Reply {
    let known = message(
        "app.masterdata.VersionResponse",
        json!({"version":"master-fixture"}),
    );
    let mut reply = Reply::version();
    reply.bytes = framed([&*known, b"\x12\x06SECRET"].concat());
    reply
}

/// A detail answer on a platform without a name.
fn unnamed_platform_reply() -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.announcement.GetResponse",
        json!({"announcement":{"platform":77}}),
    ));
    reply
}

fn unknown_field() -> Value {
    json!({"kind":"field","definition":"app.masterdata.VersionResponse","number":2,"wire_type":"length_delimited"})
}

async fn unknown(c: &GameClient) -> Value {
    serde_json::to_value(c.unknown_definitions().await).unwrap()
}

async fn version(c: &Arc<GameClient>) -> Value {
    c.call(VERSION, json!({})).await.unwrap()
}

#[tokio::test]
async fn unknown_definitions_are_reported_once_per_bundle_and_never_change_an_answer() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.protocol_directory = directory.path().into();
    let f = fixture(vec![
        newer_version_reply(),
        newer_version_reply(),
        unnamed_platform_reply(),
        unnamed_platform_reply(),
        newer_version_reply(),
        newer_version_reply(),
    ])
    .await;
    let c = client(&f, cfg);
    assert_eq!(unknown(&c).await, json!([]));
    let field = r#"WARN sirius_game::unknown: the game sent a field that the protocol bundle does not define event="protocol_unknown_field" region="jp" definition="app.masterdata.VersionResponse" number=2 wire_type="length_delimited""#;
    let number = r#"WARN sirius_game::unknown: the game sent an enum number that the protocol bundle does not name event="protocol_unknown_enum_value" region="jp" definition="entity.AnnouncementPlatform" number=77"#;
    let known = json!({"version":"master-fixture"});
    let events = lines(async {
        for _ in 0..2 {
            assert_eq!(version(&c).await, known);
        }
        for _ in 0..2 {
            let detail = c.call(ANNOUNCEMENT, json!({"id":"1"})).await.unwrap();
            assert_eq!(detail, json!({"announcement":{"platform":77}}));
        }
    })
    .await;
    assert_eq!(events, [field, number]);
    let platform =
        json!({"kind":"enum_value","definition":"entity.AnnouncementPlatform","number":77});
    let found = json!([unknown_field(), platform]);
    assert_eq!(unknown(&c).await, found);
    // The same bundle again is no new generation.
    c.reload_protocol().await.unwrap();
    assert_eq!(unknown(&c).await, found);
    // Another bundle has to show for itself what it lacks.
    let more = "string version = 1;\n  string other = 3;";
    edit_version_proto(directory.path(), "string version = 1;", more);
    let events = lines(async {
        let reloaded = c.reload_protocol().await.unwrap();
        assert_eq!(reloaded.codec, "dynamic");
        assert_eq!(unknown(&c).await, json!([]));
        for _ in 0..2 {
            assert_eq!(version(&c).await, known);
        }
    })
    .await;
    assert_eq!(events, [field]);
    assert_eq!(unknown(&c).await, json!([unknown_field()]));
}

/// With the generated codec only the first answer of a route within an hour is decoded twice.
#[tokio::test]
async fn an_answer_between_two_looks_can_hide_an_unknown_field() {
    let f = fixture(vec![Reply::version(), newer_version_reply()]).await;
    let c = client(&f, config());
    for _ in 0..2 {
        assert_eq!(version(&c).await["version"], "master-fixture");
        assert_eq!(unknown(&c).await, json!([]));
    }
}

#[tokio::test]
async fn a_look_that_fails_leaves_the_answer_as_it_is() {
    let f = fixture(vec![newer_version_reply()]).await;
    let c = client(&f, config());
    let status = c.protocol_status().unwrap();
    assert_eq!(status.codec, "native");
    // The generated codec works without the definitions, reflection does not.
    let without_definitions = ProtocolBundle {
        pool: DescriptorPool::new(),
        status,
    };
    assert!(without_definitions.unknown(VERSION, &[]).is_err());
    *c.protocol.write().unwrap() = Arc::new(without_definitions);
    let events = lines(async {
        assert_eq!(version(&c).await, json!({"version":"master-fixture"}));
    })
    .await;
    assert_eq!(events, [""; 0]);
    assert_eq!(unknown(&c).await, json!([]));
    assert_eq!(c.account_status().unwrap()["path"]["failures"], 0);
}
