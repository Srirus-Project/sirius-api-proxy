//! What the headers and trailers of an answer mean, for the caller and for the path.
use crate::path_health::Outcome;
use hyper::{header::HeaderMap, Response};
use sirius_core::error::AppError;

/// `x-sirius-error-code` of every call while the game is under maintenance.
pub(crate) const UNDER_MAINTENANCE: &str = "UNDER_MAINTENANCE";
pub(crate) fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key)?.to_str().ok()
}
/// `x-sirius-error-code` when it is a bounded `[A-Z0-9_]` code; anything else is ignored.
pub(crate) fn application_code(md: &HeaderMap) -> Option<String> {
    header(md, "x-sirius-error-code")
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        })
        .map(str::to_owned)
}
/// Whether a gRPC server answered, judged by the HTTP status and the content type.
pub(super) fn is_grpc<B>(response: &Response<B>) -> bool {
    response.status().is_success()
        && header(response.headers(), "content-type")
            .is_some_and(|s| s == "application/grpc" || s.starts_with("application/grpc+"))
}
pub(super) fn grpc_status(md: &HeaderMap) -> Option<u16> {
    header(md, "grpc-status")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| *s <= 16)
}
/// Any gRPC answer shows the path works, except a bare 14 (UNAVAILABLE) without an
/// application code; later decode or identity checks concern the call, not the path.
pub(super) fn path_outcome(grpc: bool, status: Option<u16>, code: Option<&str>) -> Outcome {
    match status {
        _ if !grpc => Outcome::Fault(AppError::Protocol.code()),
        None => Outcome::Fault(AppError::Protocol.code()),
        Some(14) if code.is_none() => Outcome::Fault(AppError::Grpc(14).code()),
        Some(_) => Outcome::Healthy,
    }
}
/// The encoded message of a successful answer.
pub(super) fn message<'a>(
    grpc: bool,
    status: Option<u16>,
    code: Option<&str>,
    md: &HeaderMap,
    bytes: &'a [u8],
) -> Result<&'a [u8], AppError> {
    if !grpc {
        return Err(AppError::Protocol);
    }
    let status = status.ok_or(AppError::Protocol)?;
    if status != 0 {
        // Maintenance is a game-wide state, not an account or node fault (503, no retry).
        if code == Some(UNDER_MAINTENANCE) {
            return Err(AppError::Maintenance(status));
        }
        return Err(AppError::Grpc(status));
    }
    if header(md, "grpc-encoding").is_some_and(|s| s != "identity") {
        return Err(AppError::Protocol);
    }
    if bytes.len() < 5 || bytes[0] != 0 {
        return Err(AppError::Protocol);
    }
    let length =
        u32::from_be_bytes(bytes[1..5].try_into().map_err(|_| AppError::Protocol)?) as usize;
    if length != bytes.len() - 5 {
        return Err(AppError::Protocol);
    }
    Ok(&bytes[5..])
}
