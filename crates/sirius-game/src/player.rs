//! The player that a call is made as.
use sirius_core::header::header_value;

/// The player that an authenticated call names. Built per call; never stored or logged.
pub(crate) struct Auth {
    /// Configured account name (not a secret): the source of path-health attribution.
    pub account: String,
    pub player_id: String,
    pub credential: String,
    /// Global only: the SDK uid sent as `x-player-bid`.
    pub bid: Option<String>,
}
/// Whether `value` can be sent as the ID or the credential of a player.
pub(crate) fn sendable(value: &str) -> bool {
    !value.trim().is_empty() && header_value(value).is_some()
}
