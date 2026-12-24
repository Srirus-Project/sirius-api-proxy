//! Proxy settings and CONNECT requests of the connector alone.

use crate::tests::support::proxy_policy;
use hyper_util::rt::TokioIo;

#[test]
fn proxy_configuration_rejects_unsupported_urls_and_header_injection_without_echoing_secrets() {
    for value in [
        "socks5://127.0.0.1:1080",
        "http://user:secret@127.0.0.1",
        "http://localhost/path",
        "http://localhost?secret",
        "https://localhost#secret",
        " http://localhost",
        "http://localhost\\secret",
    ] {
        let error = match crate::transport::Connector::new(&proxy_policy(value)) {
            Ok(_) => panic!("invalid proxy accepted"),
            Err(e) => e,
        };
        assert!(!error.to_string().contains("secret"));
    }
    for url in [
        "http://127.0.0.1:8080",
        "https://localhost:8443",
        "http://[::1]:8080",
    ] {
        assert!(crate::transport::Connector::new(&proxy_policy(url)).is_ok());
    }
    let mut policy = crate::UpstreamConfig {
        proxy_authorization_env: Some("UNUSED".into()),
        ..Default::default()
    };
    assert!(policy.validate().is_err());
    policy = proxy_policy("http://127.0.0.1:8080");
    let name = format!("BAD_PROXY_AUTH_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, "Basic test\r\nX-Leak: secret");
    policy.proxy_authorization_env = Some(name);
    assert!(crate::transport::Connector::new(&policy).is_err());
}

#[tokio::test]
async fn connect_authority_keeps_dns_remote_ipv6_ports_and_tunnel_bytes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower_service::Service;
    for (target, expected) in [
        (
            "https://not-resolvable.invalid",
            "not-resolvable.invalid:443",
        ),
        ("https://[::1]", "[::1]:443"),
        ("https://example.invalid:9443", "example.invalid:9443"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let policy = proxy_policy(&format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = vec![];
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
            }
            assert!(String::from_utf8(header)
                .unwrap()
                .starts_with(&format!("CONNECT {expected} HTTP/1.1\r\n")));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 123\r\n\r\ntunnel")
                .await
                .unwrap();
        });
        let stream = crate::transport::Connector::new(&policy)
            .unwrap()
            .call(target.parse().unwrap())
            .await
            .unwrap();
        let mut stream = TokioIo::new(stream);
        let mut bytes = [0; 6];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"tunnel");
        server.await.unwrap();
    }
}
