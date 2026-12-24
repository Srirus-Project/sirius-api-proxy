//! The response cache in front of game calls.

use super::memory_cache;
use crate::{
    client::{GameClient, ANNOUNCEMENT, VERSION},
    error::AppError,
    response_cache::Config,
    tests::support::{
        account_config, announcements_reply, client, copy_protocol_bundle, edit_version_proto,
        empty_profile_reply, fixture, maintenance_reply, pool_config, profile_call, ranking_reply,
        single_account_config, unavailable_reply, wait_for_requests, whoami_reply, Reply,
    },
};
use serde_json::{json, Value};
use sirius_internal::{executor::LocalExecutor, peer::Operation};
use sirius_testkit::{
    env::TempEnv,
    redis::{FakeRedis, Fault},
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

#[tokio::test]
async fn response_cache_hits_are_public_and_account_protocol_reload_invalidate() {
    let bundle = copy_protocol_bundle();
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        ranking_reply(2),
        Reply::version(),
        ranking_reply(3),
        whoami_reply("ranking-account"),
        whoami_reply("ranking-account"),
        empty_profile_reply(),
        empty_profile_reply(),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(5000);
    cfg.protocol_directory = bundle.path().into();
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    for _ in 0..2 {
        let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
        assert!(value.get("myRank").is_none());
        assert_eq!(value["players"][0]["score"], 1);
    }
    assert_eq!(f.received.lock().unwrap().len(), 2);
    c.reload_accounts().await.unwrap();
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        2
    );
    edit_version_proto(
        bundle.path(),
        "string version = 1;",
        "string version = 1;\n string extra = 2;",
    );
    c.reload_protocol().await.unwrap();
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        3
    );
    for _ in 0..2 {
        c.call(crate::client::WHOAMI, json!({})).await.unwrap();
    }
    for _ in 0..2 {
        c.call(crate::client::PROFILE, json!({"playerProfileId":"2"}))
            .await
            .unwrap();
    }
    assert_eq!(f.received.lock().unwrap().len(), 9);
}

#[tokio::test]
async fn response_cache_does_not_store_failures_or_reuse_different_inputs() {
    let f = fixture(vec![
        Reply::version(),
        unavailable_reply(),
        ranking_reply(1),
        ranking_reply(2),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(5000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    assert!(c.call(route, json!({"musicId":"1"})).await.is_err());
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    assert_eq!(
        c.call(route, json!({"musicId":"2"})).await.unwrap()["players"][0]["score"],
        2
    );
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    assert_eq!(f.received.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn redis_cache_serves_calls_per_account_and_an_outage_fails_no_call() {
    let server = FakeRedis::start().await;
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(10),
        Reply::version(),
        ranking_reply(20),
        ranking_reply(11),
        ranking_reply(12),
    ])
    .await;
    let mut first_config = account_config();
    first_config.response_cache = Config::Redis {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        url_env: TempEnv::new("SIRIUS_REDIS_FAKE", &server.url).keep(),
        namespace: "client-test".into(),
        ttl_ms: 60_000,
        max_entry_bytes: 4096,
        operation_timeout_ms: 1000,
    };
    let mut second_config = account_config();
    second_config.response_cache = first_config.response_cache.clone();
    std::env::set_var(
        second_config.player_id_env.as_ref().unwrap(),
        "other-fixture-account",
    );
    std::env::set_var(
        second_config.player_credential_env.as_ref().unwrap(),
        "other-fixture-credential",
    );
    let first = client(&f, first_config);
    let second = client(&f, second_config);
    let score = |client: Arc<GameClient>| async move {
        let call = client.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}));
        let result = call.await.unwrap();
        assert!(result.get("myRank").is_none());
        result["players"][0]["score"].clone()
    };
    for _ in 0..2 {
        assert_eq!(score(first.clone()).await, 10);
    }
    assert_eq!(score(second.clone()).await, 20);
    assert_eq!(f.received.lock().unwrap().len(), 4);
    // Every call goes to the game while the server is out, and what it kept is used afterwards.
    server.fail(Fault::Refusing);
    for expected in [11, 12] {
        assert_eq!(score(first.clone()).await, expected);
    }
    server.recover();
    assert_eq!(score(first).await, 10);
    assert_eq!(score(second).await, 20);
    assert_eq!(f.received.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn route_cache_ttls_expire_independently_and_zero_bypasses_rpc_cache() {
    use crate::response_cache::{Cache, Route};
    let cache = Cache::new(Config::Memory {
        stale_while_revalidate_ms: 0,
        ttl_ms: 5000,
        max_entries: 10,
        max_bytes: 8192,
        max_entry_bytes: 4096,
        route_ttl_ms: BTreeMap::from([(Route::Announcement, 20), (Route::EventRankings, 0)]),
    })
    .unwrap();
    cache
        .put_route(ANNOUNCEMENT, "short".into(), &json!({"value":1}))
        .await;
    cache
        .put_route(
            crate::client::MUSIC_RANKING,
            "long".into(),
            &json!({"value":2}),
        )
        .await;
    cache
        .put_route(
            crate::client::EVENT_RANKING,
            "disabled".into(),
            &json!({"value":3}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(cache.get("short").await.is_none());
    assert!(cache.get("disabled").await.is_none());
    assert_eq!(cache.get("long").await.unwrap()["value"], 2);
    assert!(cache.ttl(crate::client::PROFILE).is_none());
    assert!(cache.ttl(crate::client::PLAYER_DATA).is_none());
    let f = fixture(vec![Reply::version(), ranking_reply(1), ranking_reply(2)]).await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(5000);
    if let Config::Memory { route_ttl_ms, .. } = &mut cfg.response_cache {
        route_ttl_ms.insert(Route::SongRankings, 0);
    }
    let c = client(&f, cfg);
    for score in [1, 2] {
        assert_eq!(
            c.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}))
                .await
                .unwrap()["players"][0]["score"],
            score
        );
    }
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn concurrent_cache_misses_coalesce_and_cancelled_fill_releases_waiters() {
    for cancel_first in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut blocked = ranking_reply(1);
        blocked.gate = Some(gate.clone());
        let mut replies = vec![Reply::version(), blocked];
        if cancel_first {
            replies.push(ranking_reply(2));
        }
        let f = fixture(replies).await;
        let mut cfg = account_config();
        cfg.session_lock = false;
        cfg.response_cache = memory_cache(5000);
        let c = client(&f, cfg);
        c.call(VERSION, json!({})).await.unwrap();
        let a = c.clone();
        let first = tokio::spawn(async move {
            a.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}))
                .await
        });
        wait_for_requests(&f, 2).await;
        let a = c.clone();
        let second = tokio::spawn(async move {
            a.call(crate::client::MUSIC_RANKING, json!({"musicId":"1"}))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(f.received.lock().unwrap().len(), 2);
        assert!(!second.is_finished());
        if cancel_first {
            first.abort();
            assert!(first.await.unwrap_err().is_cancelled());
        } else {
            gate.add_permits(1);
            first.await.unwrap().unwrap();
        }
        let value = tokio::time::timeout(Duration::from_secs(2), second)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            value["players"][0]["score"],
            if cancel_first { 2 } else { 1 }
        );
        assert_eq!(
            f.received.lock().unwrap().len(),
            if cancel_first { 3 } else { 2 }
        );
        gate.add_permits(1);
    }
}

#[tokio::test]
async fn cache_hits_skip_admission_and_account_lease() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        announcements_reply(),
        blocked,
        ranking_reply(2),
    ])
    .await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 5000;
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    // The ranking bootstraps the Master version first, which anonymous keys include too.
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    let announcements = c
        .call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
        .await
        .unwrap();
    let a = c.clone();
    let held = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 4).await;
    // The only permit is held: hits are answered without waiting for it.
    tokio::time::timeout(Duration::from_secs(1), async {
        assert_eq!(
            c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
                .await
                .unwrap(),
            announcements
        );
        let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
        assert_eq!(value["players"][0]["score"], 1);
        assert!(value.get("myRank").is_none());
    })
    .await
    .expect("cache hits must not wait for admission");
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        1
    );
    // A miss is still admitted and queues behind the held permit.
    let a = c.clone();
    let miss = tokio::spawn(async move { a.call(route, json!({"musicId":"2"})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!miss.is_finished());
    assert_eq!(f.received.lock().unwrap().len(), 4);
    gate.add_permits(1);
    held.await.unwrap().unwrap();
    assert_eq!(miss.await.unwrap().unwrap()["players"][0]["score"], 2);
    assert_eq!(f.received.lock().unwrap().len(), 5);
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        0
    );
}

fn stale_cache(ttl_ms: u64, stale_ms: u64) -> crate::response_cache::Config {
    let mut cache = memory_cache(ttl_ms);
    if let crate::response_cache::Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cache
    {
        *stale_while_revalidate_ms = stale_ms;
    }
    cache
}

#[tokio::test]
async fn quarantined_accounts_serve_retained_entries_only_within_stale_window() {
    let f = fixture(vec![
        Reply::version(),
        empty_profile_reply(),
        ranking_reply(1),
    ])
    .await;
    let mut cfg = pool_config();
    cfg.response_cache = stale_cache(50, 400);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    // The first account serves the profile, so the second one fills the ranking entry.
    profile_call(&c).await.unwrap();
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    c.cool_down_accounts_for_test(Duration::from_secs(60));
    let before = c.account_status().unwrap()["accounts"].clone();
    let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
    assert_eq!(value["players"][0]["score"], 1);
    assert!(value.get("myRank").is_none());
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Stale inside the window: still answered, without a refresh.
    let sha = c.identity().unwrap().protocol_sha256;
    assert_eq!(
        peer_call(&c, 1, &sha).await.unwrap()["players"][0]["score"],
        1
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.received.lock().unwrap().len(), 3);
    // A hit never re-enables or charges an account.
    assert_eq!(c.account_status().unwrap()["accounts"], before);
    assert!(matches!(
        c.call(route, json!({"musicId":"2"})).await,
        Err(AppError::AccountUnavailable)
    ));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(matches!(
        c.call(route, json!({"musicId":"1"})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert!(matches!(
        peer_call(&c, 1, &sha).await,
        Err(AppError::PeerAccountUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);

    // Without a stale window a fresh entry does not outlive the quarantine.
    let f = fixture(vec![Reply::version(), ranking_reply(1)]).await;
    let mut cfg = single_account_config();
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    c.cool_down_accounts_for_test(Duration::from_secs(60));
    assert!(matches!(
        c.call(route, json!({"musicId":"1"})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn maintenance_bypasses_pre_admission_hits() {
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        maintenance_reply("14"),
        maintenance_reply("2"),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = stale_cache(60_000, 60_000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    assert!(matches!(
        profile_call(&c).await,
        Err(AppError::Maintenance(14))
    ));
    assert!(matches!(
        c.call(route, json!({"musicId":"1"})).await,
        Err(AppError::Maintenance(2))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 4);
}

/// The music ranking as a peer with the bundle `sha` asks for it.
async fn peer_call(c: &Arc<GameClient>, music_id: i64, sha: &str) -> Result<Value, AppError> {
    let operation = Operation::MusicRanking { music_id };
    c.clone().run(&operation, Some(sha.into())).await
}

#[tokio::test]
async fn peer_cache_hit_requires_matching_schema() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![Reply::version(), ranking_reply(1), blocked]).await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 5000;
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    let sha = c.identity().unwrap().protocol_sha256;
    peer_call(&c, 1, &sha).await.unwrap();
    let a = c.clone();
    let held = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 3).await;
    let value = tokio::time::timeout(Duration::from_secs(1), peer_call(&c, 1, &sha))
        .await
        .expect("a matching schema is answered before admission")
        .unwrap();
    assert_eq!(value["players"][0]["score"], 1);
    assert!(value.get("myRank").is_none());
    // Another schema never reads the entry: it is admitted and refused there.
    let a = c.clone();
    let mismatch = tokio::spawn(async move { peer_call(&a, 1, &"0".repeat(64)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!mismatch.is_finished());
    gate.add_permits(1);
    held.await.unwrap().unwrap();
    assert!(matches!(
        mismatch.await.unwrap(),
        Err(AppError::PeerIdentityMismatch)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn stale_hit_before_admission_spawns_one_pinned_refresh() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        blocked,
        ranking_reply(2),
    ])
    .await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 5000;
    cfg.response_cache = stale_cache(100, 5000);
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let a = c.clone();
    let held = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 3).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        for _ in 0..12 {
            let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
            assert_eq!(value["players"][0]["score"], 1);
            assert!(value.get("myRank").is_none());
        }
    })
    .await
    .expect("stale callers must not wait for admission");
    // The single background refresh is admitted like any call: it waits for the permit.
    assert_eq!(f.received.lock().unwrap().len(), 3);
    gate.add_permits(1);
    held.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
            if value["players"][0]["score"] == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 4);
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        0
    );
}

#[tokio::test]
async fn stale_cache_refresh_is_background_coalesced_and_keeps_public_fields() {
    let mut delayed = ranking_reply(2);
    delayed.delay = Duration::from_millis(300);
    let f = fixture(vec![Reply::version(), ranking_reply(1), delayed]).await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(200);
    if let crate::response_cache::Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cfg.response_cache
    {
        *stale_while_revalidate_ms = 1000;
    }
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    tokio::time::sleep(Duration::from_millis(220)).await;
    let mut calls = Vec::new();
    for _ in 0..12 {
        let c = c.clone();
        calls.push(tokio::spawn(async move {
            c.call(route, json!({"musicId":"1"})).await.unwrap()
        }));
    }
    tokio::time::timeout(Duration::from_millis(200), async {
        for call in calls {
            let value = call.await.unwrap();
            assert_eq!(value["players"][0]["score"], 1);
            assert!(value.get("myRank").is_none());
            assert!(value.get("myScore").is_none());
        }
    })
    .await
    .expect("stale callers must not wait for the session-locked refresh");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let value = c.call(route, json!({"musicId":"1"})).await.unwrap();
            if value["players"][0]["score"] == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        f.received.lock().unwrap().len(),
        3,
        "one bootstrap, one fill, one refresh"
    );
}

#[tokio::test]
async fn stale_cache_has_a_hard_expiry_and_failure_does_not_extend_it() {
    use crate::response_cache::Cache;
    let mut cfg = memory_cache(20);
    if let Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cfg
    {
        *stale_while_revalidate_ms = 80;
    }
    let cache = Cache::new(cfg).unwrap();
    cache.put("expiry".into(), &json!({"value": 1})).await;
    assert!(!cache.get_with_state("expiry").await.unwrap().stale);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(cache.get("expiry").await.is_none());
    assert!(cache.get_with_state("expiry").await.unwrap().stale);
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(cache.get_with_state("expiry").await.is_none());

    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        unavailable_reply(),
        ranking_reply(3),
    ])
    .await;
    let mut cfg = account_config();
    cfg.response_cache = memory_cache(20);
    if let Config::Memory {
        stale_while_revalidate_ms,
        ..
    } = &mut cfg.response_cache
    {
        *stale_while_revalidate_ms = 100;
    }
    let c = client(&f, cfg);
    let route = crate::client::MUSIC_RANKING;
    c.call(route, json!({"musicId":"1"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        1
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        c.call(route, json!({"musicId":"1"})).await.unwrap()["players"][0]["score"],
        3
    );
    assert_eq!(f.received.lock().unwrap().len(), 4);
}
