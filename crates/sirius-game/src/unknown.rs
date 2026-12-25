//! What the game answers although the active protocol bundle does not define it. The bundle is older
//! than the game then, and callers do not get everything that the game sends.
//!
//! An answer that was decoded with reflection tells it by itself. The generated codec does not, so
//! looking costs a second decoding: the first answer of every route gets one, and later ones once an
//! hour. What only some answers contain can therefore stay unseen.
use crate::state::State;
use sirius_core::region::Region;
use sirius_protocol::{ProtocolBundle, Unknown, Unknowns};
use tokio::{sync::Mutex, time::Instant};

/// Notes what the bundle does not define in the answer `message`, which is decoded already; the
/// codec has `told` that, or nothing. The caller gets its answer whatever happens here.
pub(crate) async fn note(
    state: &Mutex<State>,
    region: Region,
    protocol: &ProtocolBundle,
    route: &str,
    message: &[u8],
    told: Option<Unknowns>,
) {
    let found = match told {
        Some(found) => found,
        None if state.lock().await.look_due(route, Instant::now()) => {
            // The codec has accepted the message. If reflection does not, nothing can be said.
            protocol.unknown(route, message).unwrap_or_default()
        }
        None => return,
    };
    if found.is_empty() {
        return;
    }
    let new = state.lock().await.unknown_found(found);
    let region = region.name();
    for unknown in new {
        match unknown {
            Unknown::Field {
                definition,
                number,
                wire_type,
            } => tracing::warn!(
                event = "protocol_unknown_field",
                region,
                definition,
                number,
                wire_type,
                "the game sent a field that the protocol bundle does not define"
            ),
            Unknown::EnumValue { definition, number } => tracing::warn!(
                event = "protocol_unknown_enum_value",
                region,
                definition,
                number,
                "the game sent an enum number that the protocol bundle does not name"
            ),
        }
    }
}
