use super::*;
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    env::TempEnv,
    game_server::Reply,
};

fn policy(attempts: usize) -> Network {
    Network {
        attempts,
        retry_delay_ms: 1,
        max_retry_delay_ms: 2,
        ..Default::default()
    }
}
fn status(status: u16) -> Reply {
    let mut reply = cdn_reply(Vec::new());
    reply.http_status = status;
    reply
}

#[tokio::test]
async fn a_download_repeats_only_what_may_recover() {
    let network = policy(3);
    let http = network.client("test/1").unwrap();
    for (replies, expected) in [
        (vec![cdn_reply(b"table".to_vec())], Ok(1)),
        (
            vec![status(503), status(429), cdn_reply(b"table".to_vec())],
            Ok(3),
        ),
        (vec![status(500), status(502), status(504)], Err((504, 3))),
        (vec![status(404)], Err((404, 1))),
        (vec![status(302)], Err((302, 1))),
        (vec![status(206)], Err((206, 1))),
    ] {
        let cdn = cdn_fixture(replies).await;
        let url = format!("{}/table", cdn.url);
        let result = network.download(&http, &url, None, 5).await;
        let requests = cdn.received.lock().unwrap().len();
        match expected {
            Ok(count) => {
                assert_eq!(result.unwrap(), b"table");
                assert_eq!(requests, count);
            }
            Err((code, count)) => {
                assert!(matches!(result, Err(DownloadError::Http(got)) if got == code));
                assert_eq!(requests, count);
            }
        }
    }
    // Too large is final. A connection that nobody accepts is tried again.
    let cdn = cdn_fixture(vec![cdn_reply(b"tables".to_vec())]).await;
    let result = network.download(&http, &cdn.url, None, 5).await;
    assert!(matches!(result, Err(DownloadError::TooLarge)));
    let closed = tokio::net::TcpSocket::new_v4().unwrap();
    closed.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}/table", closed.local_addr().unwrap());
    let error = network.download(&http, &url, None, 5).await.unwrap_err();
    assert!(matches!(error, DownloadError::Interrupted));
    assert!(!format!("{error} {error:?}").contains("127.0.0.1"));
}

#[tokio::test]
async fn a_download_names_the_program_and_authorizes_only_when_asked() {
    let network = policy(1);
    let http = network.client("test/1").unwrap();
    let cdn = cdn_fixture(vec![cdn_reply(Vec::new()), cdn_reply(Vec::new())]).await;
    for basic in [None, Some(("user", "password"))] {
        network.download(&http, &cdn.url, basic, 0).await.unwrap();
    }
    let received = cdn.received.lock().unwrap();
    let headers = |at: usize| &received[at].1;
    assert_eq!(headers(0)["user-agent"], "test/1");
    assert!(!headers(0).contains_key("authorization"));
    assert_eq!(headers(1)["authorization"], "Basic dXNlcjpwYXNzd29yZA==");
}

#[tokio::test]
async fn a_download_uses_its_configured_proxy_only() {
    let proxy = cdn_fixture(vec![cdn_reply(b"by proxy".to_vec())]).await;
    let url = TempEnv::new("SIRIUS_NET_PROXY", &proxy.url);
    let authorization = TempEnv::new("SIRIUS_NET_PROXY_AUTH", "Bearer proxy-only");
    let network = Network {
        proxy_url_env: Some(url.name().into()),
        proxy_authorization_env: Some(authorization.name().into()),
        ..policy(1)
    };
    let http = network.client("test/1").unwrap();
    let target = "http://cdn.example/table";
    let body = network.download(&http, target, None, 64).await.unwrap();
    assert_eq!(body, b"by proxy");
    assert_eq!(
        proxy.received.lock().unwrap()[0].1["proxy-authorization"],
        "Bearer proxy-only"
    );
    // A policy with an unusable value has no client; a blank credential counts as one.
    for value in [" ", &"x".repeat(4097)] {
        authorization.set(value);
        assert!(matches!(
            network.client("test/1"),
            Err(DownloadError::Policy)
        ));
    }
    authorization.set("Bearer proxy-only");
    url.set("http://user:password@proxy.example");
    assert!(matches!(
        network.client("test/1"),
        Err(DownloadError::Policy)
    ));
}

#[test]
fn retry_delays_double_up_to_their_limit() {
    let network = Network {
        attempts: 8,
        ..Default::default()
    };
    let delays: Vec<_> = (0..7).map(|n| network.delay(n).as_millis()).collect();
    assert_eq!(delays, [250, 500, 1000, 2000, 4000, 5000, 5000]);
}

/// The YAML of both places is checked with the configuration that contains them.
#[test]
fn omitted_fields_take_the_defaults_of_their_place() {
    let block = serde_json::json!({"request_timeout_ms": 5000});
    let other: Network = serde_json::from_value(block.clone()).unwrap();
    let master = Network::deserialize_master(block).unwrap();
    assert_eq!((other.attempts, master.attempts), (1, 3));
    for network in [other, master] {
        assert_eq!(network.request_timeout_ms, 5000);
        assert_eq!(network.connect_timeout_ms, 10_000);
        network.validate().unwrap();
    }
    for refused in [
        serde_json::json!({"attempts": null}),
        serde_json::json!({"unknown": 1}),
    ] {
        assert!(serde_json::from_value::<Network>(refused).is_err());
    }
}
