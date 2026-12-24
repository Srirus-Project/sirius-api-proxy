//! The cache on a Redis server that expires entries and fails.

use crate::{Cache, Config};
use serde_json::json;
use sirius_core::{region::Region, rpc::ANNOUNCEMENT};
use sirius_testkit::{
    env::TempEnv,
    redis::{FakeRedis, Fault},
};
use std::{collections::BTreeMap, time::Duration};

/// Entries are fresh for 200 ms and kept for 200 ms more. A command may take 100 ms.
fn cache(server: &FakeRedis) -> Cache {
    let url = TempEnv::new("SIRIUS_REDIS_FAKE", &server.url);
    Cache::new(
        Config::Redis {
            stale_while_revalidate_ms: 200,
            route_ttl_ms: BTreeMap::new(),
            url_env: url.name().into(),
            namespace: "test".into(),
            ttl_ms: 200,
            max_entry_bytes: 256,
            operation_timeout_ms: 100,
        },
        Region::Jp,
    )
    .unwrap()
}

#[tokio::test]
async fn redis_cache_reads_bounded_entries_and_leaves_their_expiry_to_the_server() {
    let server = FakeRedis::start().await;
    let cache = cache(&server);
    cache
        .put_route(ANNOUNCEMENT, "entry".into(), &json!({"value":1}))
        .await;
    let remaining = server.time_to_live("test:entry").unwrap();
    assert!(remaining <= Duration::from_millis(400), "{remaining:?}");
    assert_eq!(cache.get(ANNOUNCEMENT, "entry").await.unwrap()["value"], 1);
    server.set("test:oversized", "x".repeat(100_000), None);
    assert!(cache.get(ANNOUNCEMENT, "oversized").await.is_none());
    assert_eq!(
        server.commands()[1..],
        ["GETRANGE test:entry 0 256", "GETRANGE test:oversized 0 256"]
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(cache.get(ANNOUNCEMENT, "entry").await.is_none());
    assert!(
        cache
            .get_with_state(ANNOUNCEMENT, "entry")
            .await
            .unwrap()
            .stale
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(cache.get_with_state(ANNOUNCEMENT, "entry").await.is_none());
    assert!(server.get("test:entry").is_none());
}

#[tokio::test]
async fn redis_cache_misses_during_every_kind_of_outage_and_works_again_afterwards() {
    let server = FakeRedis::start().await;
    let cache = cache(&server);
    let keys: Vec<_> = (0..6).map(|i| format!("missing-{i}")).collect();
    for fault in [Fault::Refusing, Fault::Silent, Fault::Disconnected] {
        server.set(
            "test:kept",
            r#"{"expires_ms":18446744073709551615,"value":7}"#,
            None,
        );
        server.fail(fault);
        // Each of the three waits for one command at most.
        tokio::time::timeout(Duration::from_secs(1), async {
            assert!(cache.get(ANNOUNCEMENT, "kept").await.is_none(), "{fault:?}");
            assert!(
                cache
                    .get_any_with_state(ANNOUNCEMENT, &keys)
                    .await
                    .is_none(),
                "{fault:?}"
            );
            cache
                .put_route(ANNOUNCEMENT, "new".into(), &json!({"value":1}))
                .await;
        })
        .await
        .unwrap();
        server.recover();
        tokio::time::timeout(Duration::from_secs(5), async {
            while cache.get(ANNOUNCEMENT, "kept").await.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the cache stays off after {fault:?}"));
    }
}

#[tokio::test]
async fn redis_urls_are_plain_and_never_repeated_in_errors() {
    let url = TempEnv::new("SIRIUS_REDIS_URL", "");
    let open = || {
        Cache::new(
            Config::Redis {
                url_env: url.name().into(),
                namespace: "test".into(),
                ttl_ms: 200,
                stale_while_revalidate_ms: 0,
                route_ttl_ms: BTreeMap::new(),
                max_entry_bytes: 256,
                operation_timeout_ms: 100,
            },
            Region::Jp,
        )
    };
    for good in [
        "redis://127.0.0.1:1/",
        "rediss://:hunter2@cache.example:6380/2",
    ] {
        url.set(good);
        open().unwrap();
    }
    for bad in [
        "",
        "hunter2",
        "http://:hunter2@cache.example",
        "unix:///run/hunter2.sock",
        "redis://:hunter2@cache.example/?protocol=3",
        "redis://:hunter2@cache.example/#insecure",
        "redis://:hunter2@cache.example/not-a-number",
    ] {
        url.set(bad);
        let error = open().err().unwrap_or_else(|| panic!("{bad} is accepted"));
        let error = error.to_string();
        assert!(!error.contains("hunter2"), "{error}");
    }
}
