//! The bearer check of inbound requests.
use crate::{error::ApiError, request_id};
use axum::{
    extract::{Request, State},
    http::{header::AUTHORIZATION, HeaderMap},
    middleware::Next,
    response::Response,
};
use sirius_core::{error::AppError, secret::token_matches};
use std::sync::Arc;

/// The checks by their result. The route of the metrics describes them, because this middleware has no
/// constructor that could.
pub(crate) const CHECKS: &str = "sirius_bearer_checks_total";

/// Whether there is exactly one `Authorization` header and it is `Bearer`, one space and `token`.
/// An empty `token` is no token, so nothing carries it.
fn carries(headers: &HeaderMap, token: &str) -> bool {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let presented = value.to_str().ok().and_then(|v| v.strip_prefix("Bearer "));
    presented.is_some_and(|presented| token_matches(presented, token))
}
/// Middleware of routes that need the bearer token of its state.
pub async fn authorize(
    State(token): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let accepted = carries(request.headers(), &token);
    metrics::counter!(
        CHECKS,
        // The template, so neither a parameter nor anything else that a caller chooses.
        "route" => request_id::route(&request).to_owned(),
        "result" => if accepted { "ok" } else { AppError::Unauthorized.code() }
    )
    .increment(1);
    if !accepted {
        return Err(AppError::Unauthorized.into());
    }
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body, http::HeaderValue, middleware::from_fn_with_state, routing::get, Router,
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

    /// The configuration refuses an empty token before it gets here.
    #[tokio::test]
    async fn an_empty_token_is_never_presented() {
        let refused: [&[&[u8]]; 4] = [&[], &[b"Bearer "], &[b"Bearer"], &[b"Bearer token"]];
        for headers in refused {
            assert!(!passes("", headers).await, "{headers:?}");
        }
    }

    #[tokio::test]
    async fn checks_are_counted_for_the_template_of_the_route() {
        let metrics = sirius_testkit::metrics::Metrics::collect();
        let app = Router::new()
            .route("/private/{player}", get(|| async {}))
            .route_layer(from_fn_with_state(Arc::<str>::from("token"), authorize));
        for (player, token) in [("1234", "token"), ("5678", "token"), ("1234", "other")] {
            let request = Request::get(format!("/private/{player}"))
                .header(AUTHORIZATION, format!("Bearer {token}"));
            let request = request.body(Body::empty()).unwrap();
            app.clone().oneshot(request).await.unwrap();
        }
        assert_eq!(
            metrics.samples(""),
            [
                r#"sirius_bearer_checks_total{route="/private/{player}",result="ok"} 2"#,
                r#"sirius_bearer_checks_total{route="/private/{player}",result="unauthorized"} 1"#,
            ]
        );
    }
}
