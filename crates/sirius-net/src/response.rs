//! Reading the answers of other services.
use reqwest::{header::CONTENT_TYPE, Response};

#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    #[error("the answer is larger than allowed")]
    TooLarge,
    /// Without the URL, like every error here.
    #[error("the answer was not received completely")]
    Incomplete(#[source] reqwest::Error),
}

/// The body, unless it is announced to have more than `limit` bytes or turns out to.
pub async fn read_body(mut response: Response, limit: u64) -> Result<Vec<u8>, BodyError> {
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(BodyError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| BodyError::Incomplete(error.without_url()))?
    {
        if chunk.len() as u64 > limit - bytes.len() as u64 {
            return Err(BodyError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
/// Whether the answer says that it is JSON, with or without parameters.
pub fn is_json(response: &Response) -> bool {
    let kind = response.headers().get(CONTENT_TYPE);
    let kind = kind.and_then(|value| value.to_str().ok());
    kind.and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::http_client;
    use axum::{body::Body, http::Response as Answer, routing::get, Router};
    use sirius_testkit::http::peer_http_server;
    use std::time::Duration;

    async fn answer(url: String) -> Response {
        let limit = Duration::from_secs(5);
        let client = http_client(limit, limit).unwrap();
        client.get(url).send().await.unwrap()
    }

    #[tokio::test]
    async fn a_body_is_limited_with_and_without_an_announced_length() {
        let app = Router::new()
            .route("/announced", get(|| async { "12345" }))
            .route(
                "/streamed",
                get(|| async {
                    let chunks = ["123", "45"].map(Ok::<_, std::io::Error>);
                    Body::from_stream(futures::stream::iter(chunks))
                }),
            );
        let (url, server) = peer_http_server(app).await;
        for path in ["announced", "streamed"] {
            let url = format!("{url}/{path}");
            let whole = answer(url.clone()).await;
            assert_eq!(whole.content_length().is_some(), path == "announced");
            assert_eq!(read_body(whole, 5).await.unwrap(), b"12345");
            for limit in [4, 3, 0] {
                let result = read_body(answer(url.clone()).await, limit).await;
                assert!(matches!(result, Err(BodyError::TooLarge)), "{path} {limit}");
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn only_the_json_type_is_json() {
        let app = Router::new().fallback(|uri: axum::http::Uri| async move {
            let kind = uri.query().map(|kind| kind.replace('_', " "));
            let answer = Answer::builder();
            match kind {
                Some(kind) => answer.header("content-type", kind),
                None => answer,
            }
            .body(Body::empty())
            .unwrap()
        });
        let (url, server) = peer_http_server(app).await;
        for (query, expected) in [
            ("?application/json", true),
            ("?Application/JSON_;charset=utf-8", true),
            ("?application/json5", false),
            ("?text/html;application/json", false),
            ("", false),
        ] {
            let answer = answer(format!("{url}/{query}")).await;
            assert_eq!(is_json(&answer), expected, "{query}");
        }
        server.abort();
    }
}
