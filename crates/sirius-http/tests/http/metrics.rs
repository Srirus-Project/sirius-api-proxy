//! The route of the metrics: its token, its answer and its section of a configuration.

use sirius_http::metrics::{router, Config, Scrape};
use sirius_testkit::{
    env::TempEnv,
    http::{get_json, negotiated},
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

const TOKEN: &str = "metrics-token";

/// Answers with the number of the scrape.
fn counted() -> (Scrape, Arc<AtomicUsize>) {
    let scrapes = Arc::new(AtomicUsize::new(0));
    let count = scrapes.clone();
    let scrape: Scrape = Arc::new(move || {
        let count = count.clone();
        Box::pin(async move { format!("scrape {}\n", count.fetch_add(1, Ordering::Relaxed)) })
    });
    (scrape, scrapes)
}

#[tokio::test]
async fn metrics_are_text_for_the_holder_of_the_token() {
    let (scrape, scrapes) = counted();
    let app = router(TOKEN.into(), scrape);
    let own = [
        ("authorization", "Bearer metrics-token"),
        ("accept-encoding", "gzip, zstd"),
    ];
    for number in 0..2 {
        let (status, headers, body) = negotiated(&app, "GET", "/metrics", &own).await;
        assert_eq!(status, 200);
        assert_eq!(
            headers["content-type"],
            "text/plain; version=0.0.4; charset=utf-8"
        );
        assert_eq!(headers["cache-control"], "no-store");
        assert!(!headers.contains_key("content-encoding"));
        assert_eq!(body, format!("scrape {number}\n").as_bytes());
    }
    assert_eq!(negotiated(&app, "POST", "/metrics", &own).await.0, 405);
    assert_eq!(scrapes.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn metrics_are_not_even_collected_without_the_token() {
    let (scrape, scrapes) = counted();
    let app = router(TOKEN.into(), scrape);
    for token in ["", "other", "metrics-toke", "metrics-token "] {
        let (status, body) = get_json(&app, "/metrics", token).await;
        assert_eq!(status, 401, "{token:?}");
        assert_eq!(
            body,
            serde_json::json!({"error": "authentication required", "code": "unauthorized"})
        );
    }
    let twice = [("authorization", "Bearer metrics-token"); 2];
    for headers in [&[][..], &twice] {
        assert_eq!(negotiated(&app, "GET", "/metrics", headers).await.0, 401);
    }
    assert_eq!(scrapes.load(Ordering::Relaxed), 0);
}

#[test]
fn the_metrics_section_names_a_variable_with_a_usable_token() {
    let read = |text: &str| yaml_serde::from_str::<Config>(text);
    for text in ["{}", "enabled: true", "{token_env: X, token: Y}"] {
        assert!(read(text).is_err(), "{text}");
    }
    assert!(read("token_env: ''").unwrap().validate().is_err());

    let variable = TempEnv::new("SIRIUS_METRICS", TOKEN);
    let config = read(&format!("token_env: {}", variable.name())).unwrap();
    config.validate().unwrap();
    assert_eq!(config.token().unwrap(), TOKEN);
    for unusable in ["", " ", "two words", "tab\t", "ä", &"x".repeat(4097)] {
        variable.set(unusable);
        let error = config.token().unwrap_err().to_string();
        let start = format!("token_env: environment variable {} ", variable.name());
        assert!(error.starts_with(&start), "{error}");
        assert!(!unusable.contains("two") || !error.contains(unusable));
    }
    variable.set("x".repeat(4096));
    config.token().unwrap();
    drop(variable);
    // The text is fine without the variable, only the token is not there.
    config.validate().unwrap();
    assert!(config.token().is_err());
}
