//! What the metrics and the log tell about the cache.

use crate::{Cache, Config};
use serde_json::json;
use sirius_core::{
    region::Region,
    rpc::{ANNOUNCEMENT, MUSIC_RANKING},
};
use sirius_testkit::{
    capture::logged,
    env::TempEnv,
    metrics::Metrics,
    redis::{FakeRedis, Fault},
};
use std::{collections::BTreeMap, time::Duration};

/// The samples without the name of the metric and the region.
fn counted(metrics: &Metrics, name: &str) -> Vec<String> {
    let lines = metrics.samples(name).into_iter();
    lines
        .map(|line| {
            let (_, labels) = line.split_once(r#"region="jp","#).unwrap();
            labels.replace(['"', '}'], "")
        })
        .collect()
}

#[tokio::test]
async fn every_lookup_is_counted_with_what_it_found() {
    let metrics = Metrics::collect();
    let cache = Cache::new(
        Config::Memory {
            stale_while_revalidate_ms: 10_000,
            route_ttl_ms: BTreeMap::new(),
            ttl_ms: 500,
            max_entries: 10,
            max_bytes: 4096,
            max_entry_bytes: 256,
        },
        Region::Jp,
    )
    .unwrap();
    let (first, second) = ("secret-key-1", "secret-key-2");
    let lookup = |key| cache.get_with_state(ANNOUNCEMENT, key);
    assert!(lookup(first).await.is_none());
    // Its turn to ask the game has come, and nobody else has done it.
    assert!(cache.get(ANNOUNCEMENT, first).await.is_none());
    let answer = json!({"value":1});
    cache.put_route(ANNOUNCEMENT, first.into(), &answer).await;
    let large = json!("x".repeat(1024));
    cache.put_route(ANNOUNCEMENT, second.into(), &large).await;
    assert!(!lookup(first).await.unwrap().stale);
    // This one had to wait for its turn and finds what the other has stored.
    assert!(cache.get(ANNOUNCEMENT, first).await.is_some());
    let keys = [second.to_owned(), first.to_owned()];
    let any = cache.get_any_with_state(MUSIC_RANKING, &keys).await;
    assert!(!any.unwrap().stale);
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(lookup(first).await.unwrap().stale);
    assert!(cache.get(ANNOUNCEMENT, first).await.is_none());
    assert_eq!(
        counted(&metrics, "sirius_cache_lookups_total"),
        [
            "route=announcement,result=filled 1",
            "route=announcement,result=hit 1",
            "route=announcement,result=miss 1",
            "route=announcement,result=stale 1",
            "route=song_rankings,result=hit 1",
        ]
    );
    assert_eq!(
        counted(&metrics, "sirius_cache_writes_total"),
        [
            "route=announcement,result=stored 1",
            "route=announcement,result=too_large 1",
        ]
    );
    assert_eq!(metrics.samples("").len(), 7);
}

#[tokio::test]
async fn a_cache_that_is_off_counts_nothing() {
    let metrics = Metrics::collect();
    let cache = Cache::new(Config::default(), Region::Jp).unwrap();
    assert!(cache.get_with_state(ANNOUNCEMENT, "key").await.is_none());
    let answer = json!({"value":1});
    cache.put_route(ANNOUNCEMENT, "key".into(), &answer).await;
    assert_eq!(metrics.samples(""), [""; 0]);
}

#[tokio::test]
async fn an_outage_is_an_error_and_no_miss_and_the_log_tells_it_once() {
    let metrics = Metrics::collect();
    let server = FakeRedis::start().await;
    let cache = Cache::new(
        Config::Redis {
            stale_while_revalidate_ms: 0,
            route_ttl_ms: BTreeMap::new(),
            url_env: TempEnv::new("SIRIUS_REDIS_FAKE", &server.url).keep(),
            namespace: "test".into(),
            ttl_ms: 60_000,
            max_entry_bytes: 256,
            operation_timeout_ms: 100,
        },
        Region::Jp,
    )
    .unwrap();
    // What a call does with an entry that is not there, or not to be had.
    let call = |key: &'static str| {
        let cache = &cache;
        async move {
            let found = cache.get_with_state(ANNOUNCEMENT, key).await.is_some();
            if !found {
                assert!(cache.get(ANNOUNCEMENT, key).await.is_none());
                let answer = json!({"value":1});
                cache.put_route(ANNOUNCEMENT, key.into(), &answer).await;
            }
            found
        }
    };
    let ((), lines) = logged(async {
        assert!(!call("first").await);
        assert!(call("first").await);
        for fault in [Fault::Refusing, Fault::Silent, Fault::Disconnected] {
            server.fail(fault);
            assert!(!call("second").await);
            // Works for a moment in between.
            server.recover();
            let working = async {
                while !call("first").await {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let working = tokio::time::timeout(Duration::from_secs(5), working);
            working.await.unwrap();
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::time::resume();
        for _ in 0..2 {
            assert!(call("first").await);
        }
    })
    .await;
    assert_eq!(
        lines,
        [
            r#"WARN sirius_cache::redis: Redis fails; calls go on without the response cache event="response_cache_unavailable" error_code="redis_unavailable" region="jp""#,
            r#"INFO sirius_cache::redis: Redis answers again; the response cache is in use event="response_cache_recovered" region="jp""#,
        ]
    );
    let lookups = counted(&metrics, "sirius_cache_lookups_total");
    // How soon the connection is back is up to the client, so how many failed is not certain.
    let failed = |line: &str| -> u32 { line.rsplit(' ').next().unwrap().parse().unwrap() };
    assert_eq!(lookups.len(), 3, "{lookups:?}");
    assert!(lookups[0].starts_with("route=announcement,result=error "));
    assert!(failed(&lookups[0]) >= 6, "{lookups:?}");
    assert_eq!(
        lookups[1..],
        [
            "route=announcement,result=hit 6",
            "route=announcement,result=miss 1",
        ]
    );
    let writes = counted(&metrics, "sirius_cache_writes_total");
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(failed(&writes[0]) >= 3, "{writes:?}");
    assert!(writes[1].starts_with("route=announcement,result=stored "));
}
