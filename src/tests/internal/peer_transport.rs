//! Peer client rules that need no executor on the other side.

#[test]
fn peer_transport_pre_dispatch_statuses_are_exactly_the_executor_rejections() {
    use crate::peer_transport::{Error, PRE_DISPATCH_STATUSES};
    for status in 100..=599 {
        assert_eq!(
            Error::Status(status).rejected_before_dispatch(),
            PRE_DISPATCH_STATUSES.contains(&status)
        );
        // The request was submitted; only the executor's answer proves non-execution.
        assert!(!Error::Status(status).definitely_not_sent());
    }
    for status in [200, 204, 307, 403, 408, 409, 429, 500, 502, 503, 504] {
        assert!(!Error::Status(status).rejected_before_dispatch());
    }
    for error in [Error::Timeout, Error::Transport, Error::Protocol] {
        assert!(!error.rejected_before_dispatch());
    }
}

#[test]
fn peer_transport_configuration_rejects_unscoped_credentials_and_bounds() {
    use crate::{
        peer_transport::{Client, Policy},
        region::Region,
    };
    for origin in [
        "http://example.invalid",
        "https://user:SECRET@example.invalid",
        "https://example.invalid/path",
        "https://example.invalid?q=SECRET",
        "https://example.invalid/#fragment",
        "https://example.invalid\\other",
        " https://example.invalid",
    ] {
        assert!(Client::new(origin, "token", Region::Jp, false, false, Policy::default()).is_err());
    }
    for token in ["", "with space", "bad\r\nvalue"] {
        assert!(Client::new(
            "https://example.invalid",
            token,
            Region::Jp,
            false,
            false,
            Policy::default()
        )
        .is_err());
    }
    assert!(Client::new(
        "https://example.invalid",
        "token",
        Region::Cn,
        false,
        false,
        Policy::default()
    )
    .is_err());
    assert!(Policy {
        max_response_bytes: usize::MAX,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(Policy {
        connect_timeout_ms: 20_001,
        ..Default::default()
    }
    .validate()
    .is_err());
}
