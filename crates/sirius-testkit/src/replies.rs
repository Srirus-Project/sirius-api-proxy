//! Scripted game answers.

use crate::{
    game_server::{framed, Reply},
    protocol::message,
};
use serde_json::json;

pub fn whoami_reply(id: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message("app.player.WhoamiResponse", json!({"playerId":id})));
    reply
}

pub fn empty_profile_reply() -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message("app.friend.FindByProfileIDResponse", json!({})));
    reply
}

pub fn maintenance_reply(grpc_status: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-status", grpc_status.parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "secret%20must-not-leak".parse().unwrap());
    reply
        .trailers
        .insert("x-sirius-error-code", "UNDER_MAINTENANCE".parse().unwrap());
    reply
}

/// A trailers-only JP error with an application code and a grpc-message that must not leak.
pub fn application_error_reply(grpc_status: &str, code: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-status", grpc_status.parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "secret%20must-not-leak".parse().unwrap());
    if !code.is_empty() {
        reply
            .trailers
            .insert("x-sirius-error-code", code.parse().unwrap());
    }
    reply
}

pub fn grpc_reply(status: &str) -> Reply {
    let mut reply = empty_profile_reply();
    reply
        .trailers
        .insert("grpc-status", status.parse().unwrap());
    reply
}

pub fn protocol_failure_reply() -> Reply {
    let mut reply = Reply::version();
    reply.http_status = 502;
    reply
}

pub fn announcements_reply() -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message("app.announcement.GetListResponse", json!({})));
    reply
}

pub fn unavailable_reply() -> Reply {
    let mut reply = Reply::version();
    reply.trailers.insert("grpc-status", "14".parse().unwrap());
    reply
}

pub fn ranking_reply(score: i32) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.livemusic.GetRankingResponse",
        json!({"myRank":123,"players":[{"score":score}]}),
    ));
    reply
}

/// Global VersionResponse: #1 master version, #2 resource (asset) version in the body.
pub fn global_version_reply(version: &str, resource: &str) -> Reply {
    let mut body = Vec::new();
    for (tag, value) in [(0x0a, version), (0x12, resource)] {
        body.push(tag);
        body.push(value.len() as u8);
        body.extend_from_slice(value.as_bytes());
    }
    let mut reply = Reply::version();
    reply.bytes = framed(body);
    reply
}

pub fn master_version_reply(version: &str) -> Reply {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.masterdata.VersionResponse",
        json!({ "version": version }),
    ));
    reply
}

/// A failed answer carrying an application code and a `grpc-message` that must never escape.
pub fn signal_reply(grpc_status: &str, code: &str) -> Reply {
    let mut reply = grpc_reply(grpc_status);
    reply.bytes.clear();
    reply
        .trailers
        .insert("grpc-message", "SECRET-version-message".parse().unwrap());
    reply
        .trailers
        .insert("x-sirius-error-code", code.parse().unwrap());
    reply
}
