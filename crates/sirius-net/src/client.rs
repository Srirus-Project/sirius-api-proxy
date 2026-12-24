//! The one constructor of HTTP clients. Every credential belongs to one configured destination,
//! which decides the rules here.
use std::time::Duration;

/// A client for one other service. `request_timeout` covers a whole request with its answer.
pub fn http_client(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    builder(connect_timeout, request_timeout).build()
}
/// Never follows a redirect and never uses a proxy of the environment, because either would hand
/// the credential to somebody else. Sends each request once: only the caller knows what may be
/// repeated.
pub(crate) fn builder(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_testkit::{
        cdn::{cdn_fixture, cdn_reply},
        proxy::tunnel_proxy,
    };

    /// Both variables of the environment are set for this whole test binary. Nothing in this crate
    /// may read them, so no other test can notice.
    #[tokio::test]
    async fn a_client_ignores_redirects_and_the_proxies_of_the_environment() {
        let proxy = tunnel_proxy(b"HTTP/1.1 502 \r\n\r\n".to_vec(), false, Duration::ZERO).await;
        std::env::set_var("http_proxy", &proxy.url);
        std::env::set_var("ALL_PROXY", &proxy.url);
        let elsewhere = cdn_fixture(vec![]).await;
        let mut redirect = cdn_reply(Vec::new());
        redirect.http_status = 307;
        redirect
            .headers
            .insert("location", elsewhere.url.parse().unwrap());
        let server = cdn_fixture(vec![redirect]).await;
        let limit = Duration::from_secs(5);
        let client = http_client(limit, limit).unwrap();
        let answer = client.get(&server.url).send().await.unwrap();
        assert_eq!(answer.status(), 307);
        assert_eq!(server.received.lock().unwrap().len(), 1);
        assert!(elsewhere.received.lock().unwrap().is_empty());
        assert!(proxy.seen.lock().unwrap().is_empty());
        // The variables do reach a client that asks for them.
        let careless = reqwest::Client::builder().timeout(limit).build().unwrap();
        let answer = careless.get("http://node.example").send().await.unwrap();
        assert_eq!(answer.status(), 502);
        assert_eq!(proxy.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_client_ends_a_request_at_its_deadline() {
        let mut late = cdn_reply(Vec::new());
        late.delay = Duration::from_secs(5);
        let server = cdn_fixture(vec![late]).await;
        let client = http_client(Duration::from_secs(5), Duration::from_millis(100)).unwrap();
        let error = client.get(&server.url).send().await.unwrap_err();
        assert!(error.is_timeout());
    }
}
