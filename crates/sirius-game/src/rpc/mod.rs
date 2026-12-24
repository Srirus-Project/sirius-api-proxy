//! One unary gRPC call: the request, its exchange with the game and what the answer means.
//!
//! Every call goes through [`GameClient::execute_once`](crate::client::GameClient::execute_once),
//! the calls without an account through `execute`, which may repeat them. Nothing else sends a
//! request to the game. The [`RpcKind`](crate::kind::RpcKind) of the call decides which headers the request carries, and
//! `classify` what the answer says.
mod classify;
mod exchange;
mod request;

pub(crate) use exchange::Exchange;
pub(crate) use request::Caller;
