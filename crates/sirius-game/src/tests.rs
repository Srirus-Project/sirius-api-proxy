//! A client against local servers, one file for each concern, and the parts of it that are rules
//! rather than requests. `game_wire` pins what the game and the SDK are sent.

mod accounts;
mod announced_master;
mod calls;
mod catalog;
mod connector;
mod game_wire;
mod global_accounts;
mod health;
mod log;
mod login_config;
mod metrics;
mod path_faults;
mod path_health;
mod player_login;
mod protocol_reload;
mod request_headers;
mod response_cache;
mod settings;
mod snapshot;
mod support;
mod transport;
mod unknown;
mod version;
