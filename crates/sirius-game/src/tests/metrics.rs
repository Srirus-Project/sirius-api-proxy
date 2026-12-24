//! What the metrics tell about the game, the accounts and the waits of the calls.

use crate::{
    metrics::{LOCK_WAIT, LOGIN_DURATION, REQUEST_DURATION},
    tests::support::{
        application_error_reply, client, config, empty_profile_reply, fixture, global,
        memory_cache, pool_config, profile_call, protocol_failure_reply, sdk::SDK_HTTP_ERROR,
        single_account_config, strict_single_account_config, unavailable_reply, wait_for_requests,
        Reply,
    },
    GameClient,
};
use serde_json::json;
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{ANNOUNCEMENTS, PLAYER_DATA, VERSION},
};
use sirius_testkit::metrics::Metrics;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};

/// The samples that are not 0, without the name of the metric and the region.
fn counted(metrics: &Metrics, name: &str) -> Vec<String> {
    let lines = metrics.samples(&format!("{name}{{")).into_iter();
    lines
        .filter(|line| !line.ends_with(" 0"))
        .map(|line| {
            let (_, labels) = line.split_once(',').unwrap();
            labels.replace(['"', '}'], "")
        })
        .collect()
}
/// What a scrape shows about the present.
fn scraped(client: &GameClient, metrics: &Metrics, name: &str) -> Vec<String> {
    client.record_metrics();
    counted(metrics, name)
}

#[tokio::test]
async fn every_request_to_the_game_is_counted_once_with_its_result() {
    let metrics = Metrics::collect();
    let f = fixture(vec![
        Reply::version(),
        empty_profile_reply(),
        application_error_reply("2", "PLAYER_NOT_FOUND"),
        application_error_reply("2", "SECRET_9007199254740993"),
        protocol_failure_reply(),
        // A call without an account is repeated.
        unavailable_reply(),
        Reply::version(),
    ])
    .await;
    let mut cfg = single_account_config();
    cfg.upstream.anonymous_attempts = 2;
    let c = client(&f, cfg);
    for expected in [
        None,
        Some("not_found"),
        Some("upstream_grpc"),
        Some("upstream_protocol"),
    ] {
        let result = profile_call(&c).await;
        assert_eq!(result.err().map(|error| error.code()), expected);
    }
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 7);
    // A call that never gets to the game is no request.
    assert!(c.call("app.unknown.Service/Get", json!({})).await.is_err());
    assert_eq!(
        counted(&metrics, "sirius_game_requests_total"),
        [
            "kind=authenticated,result=not_found 1",
            "kind=authenticated,result=ok 1",
            "kind=authenticated,result=upstream_grpc 1",
            "kind=authenticated,result=upstream_protocol 1",
            "kind=version,result=ok 2",
            "kind=version,result=upstream_grpc 1",
        ]
    );
    assert_eq!(
        counted(&metrics, "sirius_game_request_duration_seconds_count"),
        ["kind=authenticated 4", "kind=version 3"]
    );
    assert_eq!(
        counted(&metrics, "sirius_game_error_codes_total"),
        [
            "kind=authenticated,code=PLAYER_NOT 1",
            "kind=authenticated,code=other 1",
        ]
    );
}

#[tokio::test]
async fn a_request_whose_caller_goes_away_has_no_duration_and_a_late_one_is_a_timeout() {
    let gate = Arc::new(Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![Reply::version(), blocked.clone(), blocked]).await;
    let mut cfg = single_account_config();
    cfg.upstream.timeout_ms = 500;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    let metrics = Metrics::collect();
    tokio::select! {
        result = profile_call(&c) => panic!("{result:?}"),
        () = wait_for_requests(&f, 2) => {}
    }
    assert!(matches!(profile_call(&c).await, Err(AppError::Timeout)));
    gate.add_permits(2);
    assert_eq!(
        counted(&metrics, "sirius_game_requests_total"),
        [
            "kind=authenticated,result=cancelled 1",
            "kind=authenticated,result=upstream_timeout 1",
        ]
    );
    assert_eq!(
        counted(&metrics, "sirius_game_request_duration_seconds_count"),
        ["kind=authenticated 1"]
    );
}

/// Runs `call` until it waits for the only `lock` that somebody else holds, then drops it.
async fn gives_up(metrics: &Metrics, lock: &str, call: impl Future) {
    let ended = || -> u32 {
        let waits = counted(metrics, "sirius_game_lock_wait_seconds_count");
        let of_lock = format!("lock={lock} ");
        let count = waits.iter().find_map(|line| line.strip_prefix(&of_lock));
        count.map_or(0, |count| count.parse().unwrap())
    };
    let before = ended();
    {
        let expected = [format!("lock={lock} 1")];
        let waiting = async {
            while counted(metrics, "sirius_game_lock_waiters") != expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = call => panic!("{lock}"),
            waiting = timeout(Duration::from_secs(5), waiting) => waiting.expect(lock),
        }
    }
    assert_eq!(counted(metrics, "sirius_game_lock_waiters"), [""; 0]);
    assert_eq!(ended(), before + 1, "{lock}");
}

#[tokio::test]
async fn a_caller_counts_as_a_waiter_until_it_has_the_lock_or_gives_up() {
    let metrics = Metrics::collect();
    let f = fixture(vec![Reply::version()]).await;
    let mut cfg = single_account_config();
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();

    let all = c.settings.upstream.max_inflight as u32;
    let held = c.inflight.acquire_many(all).await.unwrap();
    gives_up(&metrics, "admission", profile_call(&c)).await;
    drop(held);

    let all = c.anonymous_calls.available_permits() as u32;
    let held = c.anonymous_calls.acquire_many(all).await.unwrap();
    let list = json!({"selectedTab":0});
    let announcements = || c.call(ANNOUNCEMENTS, list.clone());
    gives_up(&metrics, "anonymous_slot", announcements()).await;
    drop(held);

    let protocol = c.protocol.read().unwrap().clone();
    let key = c.response_cache_key(&protocol, ANNOUNCEMENTS, &list, None);
    let key = key.await.unwrap().unwrap();
    let held = c.response_cache.fill_guard(&key).await;
    gives_up(&metrics, "cache_fill", announcements()).await;
    drop(held);

    let account = c.accounts.lock().unwrap().find("one").unwrap();
    let held = account.lock_session().await;
    gives_up(&metrics, "account", profile_call(&c)).await;
    drop(held);
    // Nobody got so far that the game was asked.
    assert_eq!(f.received.lock().unwrap().len(), 1);

    let e = global::env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    let account = c.accounts.lock().unwrap().find("en-guest").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let held = account.global().unwrap().lock_revalidation(deadline).await;
    gives_up(&metrics, "sdk_login", c.call(PLAYER_DATA, json!({}))).await;
    drop(held);
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 0);

    // Whoever gets the lock no longer waits either.
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(counted(&metrics, "sirius_game_lock_waiters"), [""; 0]);
    assert_eq!(
        metrics.histograms(),
        [LOCK_WAIT, REQUEST_DURATION, LOGIN_DURATION].map(|(name, _)| name)
    );
}

#[tokio::test]
async fn sdk_logins_are_counted_apart_from_the_player_login_which_is_a_request() {
    let metrics = Metrics::collect();
    let e = global::env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    e.sdk.codes.lock().unwrap().push_back(SDK_HTTP_ERROR);
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(
        counted(&metrics, "sirius_sdk_logins_total"),
        [
            "purpose=call,result=SDK_PROTOCOL 1",
            "purpose=call,result=ok 1",
        ]
    );
    assert_eq!(
        metrics.samples("sirius_sdk_login_duration_seconds"),
        [r#"sirius_sdk_login_duration_seconds_count{region="en"} 2"#]
    );
    let requests = counted(&metrics, "sirius_game_requests_total");
    assert!(
        requests.contains(&"kind=player_login,result=ok 1".to_owned()),
        "{requests:?}"
    );
}

/// Nothing happens at the end of a cooldown, so only the scrape can find it.
#[tokio::test]
async fn the_states_of_accounts_and_paths_are_those_of_the_scrape() {
    let metrics = Metrics::collect();
    let accounts = "sirius_game_accounts";
    let c = client(&fixture(vec![]).await, pool_config());
    assert_eq!(scraped(&c, &metrics, accounts), ["state=ready 2"]);
    let pool = || c.accounts.lock().unwrap();
    pool().cool_down_all_for_test(Duration::from_millis(400));
    // Longer, but not a suspension of its own.
    pool().cool_down_all_for_test(Duration::from_millis(500));
    pool().find("one").unwrap().disable();
    assert_eq!(
        scraped(&c, &metrics, accounts),
        ["state=cooling 1", "state=disabled 1"]
    );
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert_eq!(
        scraped(&c, &metrics, accounts),
        ["state=disabled 1", "state=ready 1"]
    );
    assert_eq!(
        counted(&metrics, "sirius_game_account_suspensions_total"),
        ["state=cooling 2", "state=disabled 1"]
    );

    let f = fixture(vec![
        protocol_failure_reply(),
        protocol_failure_reply(),
        protocol_failure_reply(),
        Reply::version(),
    ])
    .await;
    let mut cfg = config();
    cfg.account_pool.failure_threshold = 2;
    let metrics = Metrics::collect();
    let c = client(&f, cfg);
    let path = "sirius_upstream_path_state";
    for _ in 0..2 {
        assert_eq!(scraped(&c, &metrics, path), [""; 0]);
        c.call(VERSION, json!({})).await.unwrap_err();
    }
    assert_eq!(scraped(&c, &metrics, path), ["path=game 1"]);
    for succeeds in [false, true] {
        c.test_path(false).expire_for_test();
        assert_eq!(scraped(&c, &metrics, path), ["path=game 2"]);
        assert_eq!(c.call(VERSION, json!({})).await.is_ok(), succeeds);
    }
    assert_eq!(scraped(&c, &metrics, path), [""; 0]);
    assert_eq!(
        metrics.samples("sirius_upstream_path_transitions_total"),
        [
            r#"sirius_upstream_path_transitions_total{region="jp",path="game",transition="opened"} 1"#,
            r#"sirius_upstream_path_transitions_total{region="jp",path="game",transition="probe_failed"} 1"#,
            r#"sirius_upstream_path_transitions_total{region="jp",path="game",transition="recovered"} 1"#,
        ]
    );
    // This region has no accounts.
    assert_eq!(metrics.samples(accounts), [""; 0]);
}

#[tokio::test]
async fn an_account_without_a_session_needs_a_login_and_a_refused_one_is_disabled() {
    let e = global::env(Region::Hk).await;
    let metrics = Metrics::collect();
    let c = GameClient::for_test(e.cfg.clone());
    let accounts = "sirius_game_accounts";
    assert_eq!(scraped(&c, &metrics, accounts), ["state=login_needed 1"]);
    // Both paths are there from the start.
    assert_eq!(
        metrics.samples("sirius_upstream_path_state"),
        [
            r#"sirius_upstream_path_state{region="hk",path="game"} 0"#,
            r#"sirius_upstream_path_state{region="hk",path="sdk"} 0"#,
        ]
    );
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(scraped(&c, &metrics, accounts), ["state=ready 1"]);
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((7, "BAN_ACCOUNT"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(scraped(&c, &metrics, accounts), ["state=disabled 1"]);
    assert_eq!(
        counted(&metrics, "sirius_game_error_codes_total"),
        ["kind=authenticated,code=BAN 1"]
    );
}

/// Whoever may read the metrics learns nothing about the accounts and the players.
#[tokio::test]
async fn no_account_no_player_and_no_address_becomes_a_label() {
    let metrics = Metrics::collect();
    let f = fixture(vec![
        Reply::version(),
        empty_profile_reply(),
        application_error_reply("16", "SECRET_CODE"),
    ])
    .await;
    let c = client(&f, strict_single_account_config());
    for _ in 0..2 {
        let _ = profile_call(&c).await;
    }
    c.record_metrics();
    let e = global::env(Region::En).await;
    let global = GameClient::for_test(e.cfg.clone());
    global.call(PLAYER_DATA, json!({})).await.unwrap();
    global.record_metrics();
    let values = metrics.samples("").into_iter().flat_map(|line| {
        let labels = line.split_once('{').unwrap().1;
        let labels = labels.split_once('}').unwrap().0.to_owned();
        let pairs: Vec<_> = labels.split(',').map(str::to_owned).collect();
        pairs
    });
    let mut values: Vec<_> = values.collect();
    values.sort_unstable();
    values.dedup();
    assert_eq!(
        values,
        [
            r#"code="other""#,
            r#"kind="authenticated""#,
            r#"kind="player_login""#,
            r#"kind="version""#,
            r#"lock="account""#,
            r#"lock="admission""#,
            r#"lock="sdk_login""#,
            r#"path="game""#,
            r#"path="sdk""#,
            r#"purpose="call""#,
            r#"region="en""#,
            r#"region="jp""#,
            r#"result="ok""#,
            r#"result="upstream_grpc""#,
            r#"state="cooling""#,
            r#"state="disabled""#,
            r#"state="login_needed""#,
            r#"state="ready""#,
            r#"transition="opened""#,
            r#"transition="probe_failed""#,
            r#"transition="recovered""#,
        ]
    );
}
