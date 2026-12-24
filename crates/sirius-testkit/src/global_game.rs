//! A Global game server that logs players in.

use crate::{
    game_server::{framed, serve, Fixture, Reply},
    protocol::global_pool,
};
use prost::Message;
use prost_reflect::DynamicMessage;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

const VERSION: &str = "/app.masterdata.MasterdataService/Version";
const PLAYER_LOGIN: &str = "/app.playerlogin.PlayerLoginService/PlayerLogin";
const SERVER_LIST: &str = "/app.playerlogin.PlayerLoginService/GetServerList";
const WHOAMI: &str = "/app.player.PlayerService/Whoami";
const PLAYER_DATA: &str = "/app.player.PlayerService/GetPlayerData";
const EVENT_RANKING: &str = "/app.event.EventService/GetRankingList";
const PROFILE: &str = "/app.friend.FriendService/FindByProfileID";

fn gmsg(name: &str, value: Value) -> Vec<u8> {
    DynamicMessage::deserialize(global_pool().get_message_by_name(name).unwrap(), value)
        .unwrap()
        .encode_to_vec()
}

fn ok(bytes: Vec<u8>) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(bytes);
    reply
}

fn fail(status: u16, code: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-status", status.to_string().parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "SECRET-upstream-message".parse().unwrap());
    if !code.is_empty() {
        reply
            .trailers
            .insert("x-sirius-error-code", code.parse().unwrap());
    }
    reply
}

/// A scripted Global game server for one region.
pub struct Upstream {
    region: &'static str,
    pub logins: AtomicUsize,
    /// gRPC status and application code of the next failed logins.
    pub login_errors: Mutex<VecDeque<(u16, &'static str)>>,
    /// The same for the next calls that need a login.
    pub call_errors: Mutex<VecDeque<(u16, &'static str)>>,
}

impl Upstream {
    pub fn new(region: &'static str) -> Arc<Self> {
        Arc::new(Self {
            region,
            logins: AtomicUsize::new(0),
            login_errors: Mutex::new(VecDeque::new()),
            call_errors: Mutex::new(VecDeque::new()),
        })
    }
    pub fn player(&self) -> String {
        format!("PLAYERID-{}", self.region)
    }
    pub fn credential(&self, n: usize) -> String {
        format!("SECRETCRED-{}-{n}", self.region)
    }
    /// The answer to the next request for `path`.
    pub fn reply(&self, path: &str) -> Reply {
        match path {
            VERSION => ok(gmsg(
                "app.masterdata.VersionResponse",
                json!({"version": format!("master-{}", self.region), "resourceVersion": "1.0.0.104"}),
            )),
            PLAYER_LOGIN => {
                if let Some((status, code)) = self.login_errors.lock().unwrap().pop_front() {
                    return fail(status, code);
                }
                let n = self.logins.fetch_add(1, Ordering::SeqCst) + 1;
                ok(gmsg(
                    "app.playerlogin.PlayerLoginResponse",
                    json!({"credential": {"id": self.player(), "credential": self.credential(n)},
                           "cpServerId": "16841", "cpServerName": "global server", "isNewUser": 1}),
                ))
            }
            // Global production rejects Whoami; the proxy must never send it.
            WHOAMI => fail(7, ""),
            _ => {
                if let Some((status, code)) = self.call_errors.lock().unwrap().pop_front() {
                    return fail(status, code);
                }
                match path {
                    PLAYER_DATA => ok(gmsg(
                        "app.player.GetPlayerDataResponse",
                        json!({"chatReportUsedToday": 3}),
                    )),
                    EVENT_RANKING => ok(gmsg(
                        "app.event.GetRankingListResponse",
                        json!({"ranking": [{"rank": 1, "point": 10}]}),
                    )),
                    PROFILE => ok(gmsg(
                        "app.friend.FindByProfileIDResponse",
                        json!({"playerProfile": {"id": "someone", "profileId": "9007199254740993"}}),
                    )),
                    SERVER_LIST => ok(gmsg(
                        "app.playerlogin.GetServerListResponse",
                        json!({"servers": [{"name": "EN Region", "areaID": "3"}]}),
                    )),
                    _ => fail(12, ""),
                }
            }
        }
    }
}

pub async fn upstream(script: Arc<Upstream>) -> Fixture {
    serve(move |path| script.reply(path)).await
}
