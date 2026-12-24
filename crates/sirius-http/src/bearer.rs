//! The bearer check of inbound requests.
use crate::error::ApiError;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use sirius_core::error::AppError;
use std::sync::Arc;

/// Middleware of routes that need the bearer token of its state.
pub async fn authorize(
    State(token): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if request.headers().get_all("authorization").iter().count() != 1
        || request
            .headers()
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            != Some(&format!("Bearer {token}"))
    {
        return Err(AppError::Unauthorized.into());
    }
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{header::AUTHORIZATION, HeaderValue},
        middleware::from_fn_with_state,
        routing::get,
        Router,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    /// Sends a request with these `Authorization` headers to a route that needs `token`. Answers
    /// whether it reached the handler, and checks the reply for both cases.
    async fn passes(token: &str, headers: &[&[u8]]) -> bool {
        let reached = Arc::new(AtomicUsize::new(0));
        let handler = reached.clone();
        let count = move || async move { handler.fetch_add(1, Ordering::Relaxed).to_string() };
        let app = Router::new()
            .route("/private", get(count))
            .route_layer(from_fn_with_state(Arc::<str>::from(token), authorize));
        let mut request = Request::get("/private").body(Body::empty()).unwrap();
        for value in headers {
            let value = HeaderValue::from_bytes(value).unwrap();
            request.headers_mut().append(AUTHORIZATION, value);
        }
        let response = app.oneshot(request).await.unwrap();
        if response.status() == 200 {
            assert_eq!(reached.load(Ordering::Relaxed), 1);
            return true;
        }
        assert_eq!(response.status(), 401);
        assert_eq!(
            sirius_testkit::http::body(response).await,
            json!({"error":"authentication required","code":"unauthorized"})
        );
        assert_eq!(reached.load(Ordering::Relaxed), 0);
        false
    }

    #[tokio::test]
    async fn one_authorization_header_with_the_exact_token_is_needed() {
        assert!(passes("token", &[b"Bearer token"]).await);
        assert!(passes("two words", &[b"Bearer two words"]).await);
        let refused: [&[&[u8]]; 18] = [
            &[],
            &[b"Bearer token", b"Bearer token"],
            &[b"Bearer token", b"Bearer other"],
            &[b"Basic dG9rZW4=", b"Bearer token"],
            // As long as the token, shorter and longer.
            &[b"Bearer tokeN"],
            &[b"Bearer Token"],
            &[b"Bearer toke"],
            &[b"Bearer t"],
            &[b"Bearer tokens"],
            &[b"Bearer token token"],
            &[b"Bearer "],
            &[b"Bearer"],
            &[b""],
            // Only this scheme, in this case, with one space.
            &[b"bearer token"],
            &[b"Bearer  token"],
            &[b"Basic token"],
            &[b"token"],
            &[b"Bearer token\xff"],
        ];
        for headers in refused {
            let shown: Vec<_> = headers.iter().map(|v| String::from_utf8_lossy(v)).collect();
            assert!(!passes("token", headers).await, "{shown:?}");
        }
    }
}
