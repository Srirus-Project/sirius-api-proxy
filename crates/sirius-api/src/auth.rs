//! Who may call the public routes.
use axum::{
    extract::{Request, State},
    http::header::AUTHORIZATION,
    middleware::Next,
    response::Response,
};
use sirius_client_auth::{Authenticator, HEADER};
use sirius_core::error::AppError;
use sirius_http::{
    bearer::{self, Tokens},
    error::ApiError,
};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct PublicAccess {
    pub token: Tokens,
    /// Absent when the region takes no tokens of single clients.
    pub clients: Option<Arc<Authenticator>>,
}

/// Public API routes accept the static bearer or, when `client_auth` is configured, exactly
/// one per-client token. Presenting both, duplicates, or a user token on a profile without
/// client authorization is rejected. Internal routes never accept user tokens.
pub(crate) async fn authorize_public(
    State(access): State<PublicAccess>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let users = headers.get_all(HEADER).iter().count();
    if users == 0 {
        return bearer::authorize(State(access.token), request, next).await;
    }
    let clients = access.clients.ok_or(AppError::Unauthorized)?;
    if users != 1 || headers.contains_key(AUTHORIZATION) {
        return Err(AppError::Unauthorized.into());
    }
    let value = headers
        .get(HEADER)
        .and_then(|h| h.to_str().ok())
        .ok_or(AppError::Unauthorized)?;
    clients.authorize(value).await?;
    Ok(next.run(request).await)
}
