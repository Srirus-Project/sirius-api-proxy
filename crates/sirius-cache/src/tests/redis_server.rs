//! The cache on the real server, which this test starts itself.

use crate::{Cache, Config, Route};
use serde_json::json;
use sirius_core::{
    region::Region,
    rpc::{ANNOUNCEMENT, MUSIC_RANKING},
};
use sirius_testkit::env::TempEnv;
use std::{collections::BTreeMap, time::Duration};

#[tokio::test]
#[ignore = "requires SIRIUS_TEST_REDIS_SERVER to run an isolated local Redis instance"]
async fn redis_response_cache_bounds_reads_expires_and_fails_open_on_outage() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut server = Child(
        std::process::Command::new(std::env::var("SIRIUS_TEST_REDIS_SERVER").unwrap())
            .args([
                "--bind",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--save",
                "",
                "--appendonly",
                "no",
                "--dir",
                root.path().to_str().unwrap(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let url = format!("redis://127.0.0.1:{port}/");
    let raw = redis::Client::open(url.clone()).unwrap();
    let mut ready = None;
    for _ in 0..50 {
        if let Ok(c) = raw.get_multiplexed_async_connection().await {
            ready = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut connection = ready.expect("Redis became ready");
    let env = TempEnv::new("SIRIUS_REDIS_TEST", url);
    let c = Cache::new(
        Config::Redis {
            stale_while_revalidate_ms: 0,
            route_ttl_ms: BTreeMap::from([(Route::SongRankings, 2000)]),
            url_env: env.name().into(),
            namespace: "test".into(),
            ttl_ms: 100,
            max_entry_bytes: 1024,
            operation_timeout_ms: 100,
        },
        Region::Jp,
    )
    .unwrap();
    c.put_route(ANNOUNCEMENT, "safe".into(), &json!({"value":42}))
        .await;
    assert_eq!(c.get(ANNOUNCEMENT, "safe").await.unwrap()["value"], 42);
    c.put_route(MUSIC_RANKING, "override".into(), &json!({"value":43}))
        .await;
    let _: () = redis::cmd("SET")
        .arg("test:oversized")
        .arg("x".repeat(100_000))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(c.get(ANNOUNCEMENT, "oversized").await.is_none());
    // Probing several scopes skips the oversized value and spans more than one pipeline.
    c.put_route(ANNOUNCEMENT, "any-last".into(), &json!({"value":44}))
        .await;
    let keys = ["oversized", "any-1", "any-2", "any-3", "any-4", "any-last"].map(String::from);
    let found = c.get_any_with_state(ANNOUNCEMENT, &keys).await.unwrap();
    assert_eq!(found.value["value"], 44);
    assert!(!found.stale);
    let pair = ["oversized".to_string(), "any-last".to_string()];
    assert_eq!(
        c.get_any_with_state(ANNOUNCEMENT, &pair)
            .await
            .unwrap()
            .value["value"],
        44
    );
    assert!(c
        .get_any_with_state(ANNOUNCEMENT, &keys[..5])
        .await
        .is_none());
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(c.get(ANNOUNCEMENT, "safe").await.is_none());
    assert_eq!(c.get(MUSIC_RANKING, "override").await.unwrap()["value"], 43);
    let remaining: i64 = redis::cmd("PTTL")
        .arg("test:override")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((100..=2000).contains(&remaining));

    let stale = Cache::new(
        Config::Redis {
            stale_while_revalidate_ms: 200,
            route_ttl_ms: BTreeMap::new(),
            url_env: env.name().into(),
            namespace: "stale-test".into(),
            ttl_ms: 20,
            max_entry_bytes: 4096,
            operation_timeout_ms: 100,
        },
        Region::Jp,
    )
    .unwrap();
    stale
        .put_route(ANNOUNCEMENT, "value".into(), &json!({"value":1}))
        .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(stale.get(ANNOUNCEMENT, "value").await.is_none());
    assert!(
        stale
            .get_with_state(ANNOUNCEMENT, "value")
            .await
            .unwrap()
            .stale
    );
    let remaining: i64 = redis::cmd("PTTL")
        .arg("stale-test:value")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!((1..=200).contains(&remaining));
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(stale.get_with_state(ANNOUNCEMENT, "value").await.is_none());
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        assert!(c.get(ANNOUNCEMENT, "outage").await.is_none());
        assert!(c.get_any_with_state(ANNOUNCEMENT, &keys).await.is_none());
        c.put_route(ANNOUNCEMENT, "outage".into(), &json!({"value":1}))
            .await;
    })
    .await
    .unwrap();
}
