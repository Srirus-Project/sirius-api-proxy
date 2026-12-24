//! One unary gRPC call: the request, its exchange with the game and what the answer means.
//!
//! Every call goes through [`GameClient::execute`](crate::client::GameClient::execute) or, when it
//! must never be repeated, through `execute_once`. Nothing else sends a request to the game.
mod classify;
mod exchange;
mod request;

pub(crate) use classify::{application_code, header, UNDER_MAINTENANCE};
pub(crate) use exchange::Exchange;
pub(crate) use request::header_value;
