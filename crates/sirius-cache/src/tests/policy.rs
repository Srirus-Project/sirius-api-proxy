//! Bounds, expiry and route policy of the cache itself.

use crate::{Cache, Config, Route};
use serde_json::json;
use sirius_core::{
    region::Region,
    rpc::{ANNOUNCEMENT, MUSIC_RANKING, PROFILE},
};
use std::{collections::BTreeMap, time::Duration};

#[tokio::test]
async fn memory_response_cache_enforces_ttl_entry_and_total_bounds() {
    let c = Cache::new(
        Config::Memory {
            stale_while_revalidate_ms: 0,
            route_ttl_ms: BTreeMap::new(),
            ttl_ms: 30,
            max_entries: 1,
            max_bytes: 1024,
            max_entry_bytes: 512,
        },
        Region::Jp,
    )
    .unwrap();
    c.put_route(ANNOUNCEMENT, "first".into(), &json!({"value":1}))
        .await;
    assert_eq!(c.get(ANNOUNCEMENT, "first").await.unwrap()["value"], 1);
    c.put_route(ANNOUNCEMENT, "second".into(), &json!({"value":2}))
        .await;
    assert!(c.get(ANNOUNCEMENT, "first").await.is_none());
    assert_eq!(c.get(ANNOUNCEMENT, "second").await.unwrap()["value"], 2);
    c.put_route(
        ANNOUNCEMENT,
        "oversized".into(),
        &json!({"value":"x".repeat(1024)}),
    )
    .await;
    assert!(c.get(ANNOUNCEMENT, "oversized").await.is_none());
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(c.get(ANNOUNCEMENT, "second").await.is_none());
    assert!(Config::Memory {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        ttl_ms: 0,
        max_entries: 1,
        max_bytes: 1024,
        max_entry_bytes: 512
    }
    .validate()
    .is_err());
}

#[tokio::test]
async fn get_any_with_state_returns_first_retained_entry_in_order() {
    let cache = Cache::new(
        Config::Memory {
            stale_while_revalidate_ms: 200,
            route_ttl_ms: BTreeMap::from([(Route::Announcement, 20)]),
            ttl_ms: 5000,
            max_entries: 10,
            max_bytes: 8192,
            max_entry_bytes: 4096,
        },
        Region::Jp,
    )
    .unwrap();
    let keys = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    cache
        .put_route(ANNOUNCEMENT, "expired".into(), &json!({"value":1}))
        .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    cache
        .put_route(ANNOUNCEMENT, "stale".into(), &json!({"value":2}))
        .await;
    cache
        .put_route(MUSIC_RANKING, "fresh".into(), &json!({"value":3}))
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let first = cache
        .get_any_with_state(
            ANNOUNCEMENT,
            &keys(&["missing", "expired", "stale", "fresh"]),
        )
        .await
        .unwrap();
    assert!(first.stale);
    assert_eq!(first.value["value"], 2);
    let first = cache
        .get_any_with_state(
            ANNOUNCEMENT,
            &keys(&["missing", "expired", "fresh", "stale"]),
        )
        .await
        .unwrap();
    assert!(!first.stale);
    assert_eq!(first.value["value"], 3);
    assert!(cache
        .get_any_with_state(ANNOUNCEMENT, &keys(&["missing", "expired"]))
        .await
        .is_none());
    assert!(cache.get_any_with_state(ANNOUNCEMENT, &[]).await.is_none());
    // The hard-expired entry was dropped; the key fills again normally.
    assert!(cache
        .get_with_state(ANNOUNCEMENT, "expired")
        .await
        .is_none());
    cache
        .put_route(ANNOUNCEMENT, "expired".into(), &json!({"value":4}))
        .await;
    assert_eq!(
        cache.get(ANNOUNCEMENT, "expired").await.unwrap()["value"],
        4
    );
}

#[test]
fn cache_route_policy_rejects_unknown_or_private_routes_and_excessive_ttls() {
    let prefix = "backend: memory\nttl_ms: 1000\nmax_entries: 4\nmax_bytes: 4096\nmax_entry_bytes: 1024\nroute_ttl_ms:\n";
    for route in ["profile", "player_data", "arbitrary_rpc"] {
        assert!(yaml_serde::from_str::<Config>(&format!("{prefix}  {route}: 100")).is_err());
    }
    let too_long: Config =
        yaml_serde::from_str(&format!("{prefix}  announcements: 300001")).unwrap();
    assert!(too_long.validate().is_err());
    let disabled: Config = yaml_serde::from_str(&format!("{prefix}  announcements: 0")).unwrap();
    disabled.validate().unwrap();
}

#[tokio::test]
async fn a_disabled_cache_keeps_nothing_and_locks_nobody_out() {
    let cache = Cache::new(Config::default(), Region::Jp).unwrap();
    cache
        .put_route(ANNOUNCEMENT, "entry".into(), &json!({"value":1}))
        .await;
    assert!(cache.get_with_state(ANNOUNCEMENT, "entry").await.is_none());
    assert!(cache
        .get_any_with_state(ANNOUNCEMENT, &["entry".into()])
        .await
        .is_none());
    assert_eq!((cache.ttl(ANNOUNCEMENT), cache.stale_window()), (None, 0));
    let _fill = cache.fill_guard("entry").await;
    assert!(cache.try_refresh_guard("entry").is_some());
}

#[tokio::test]
async fn only_one_task_refreshes_an_entry_of_a_cachable_call() {
    let config =
        "backend: memory\nttl_ms: 1000\nmax_entries: 4\nmax_bytes: 4096\nmax_entry_bytes: 1024\n";
    let cache = Cache::new(yaml_serde::from_str(config).unwrap(), Region::Jp).unwrap();
    assert_eq!(cache.ttl(ANNOUNCEMENT), Some(1000));
    // Answers that belong to one player are never kept.
    assert_eq!(cache.ttl(PROFILE), None);
    let refresh = cache.try_refresh_guard("entry").unwrap();
    assert!(cache.try_refresh_guard("entry").is_none());
    drop(refresh);
    assert!(cache.try_refresh_guard("entry").is_some());
}
