//! One SDK session per identity, shared by regions and kept across restarts.

use crate::{
    login::RevalidationGuard,
    tests::support::{
        count,
        global::{global_config, global_pool, sdk_keepalive, status, upstream, Upstream},
        sdk::{
            identity_file, sdk_mock, SdkMock, ACCESS_KEY, REFRESHED_ID_TOKEN, SDK_HTTP_ERROR, UDID,
        },
        write_private, Fixture,
    },
    GameClient, GameSettings,
};
use prost_reflect::DynamicMessage;
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{PLAYER_DATA, PLAYER_LOGIN, SERVER_LIST, VERSION},
};
use sirius_testkit::capture::lines;
use std::{path::PathBuf, sync::Arc, time::Duration};

/// A JWT-shaped `id_token` expiring `seconds` from now (payload `{"exp": ..}`).
fn jwt(seconds: i64) -> String {
    use base64::Engine;
    let payload = json!({"exp": chrono::Utc::now().timestamp() + seconds, "sub": "fixture"});
    format!(
        "eyJhbGciOiJSUzI1NiJ9.{}.SECRETSIGNATURE",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string())
    )
}

/// `idToken` of each PlayerLogin a fixture received, in order.
fn login_id_tokens(f: &Fixture) -> Vec<String> {
    f.received
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.0 == PLAYER_LOGIN)
        .map(|r| {
            let request = DynamicMessage::decode(
                global_pool()
                    .get_message_by_name("app.playerlogin.PlayerLoginRequest")
                    .unwrap(),
                &r.2[5..],
            )
            .unwrap();
            serde_json::to_value(request).unwrap()["idToken"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

/// Regions of one deployment: one SDK mock and identity, a game mock per region.
struct Shared {
    dir: tempfile::TempDir,
    sdk: SdkMock,
    identity: PathBuf,
    regions: Vec<(Arc<Upstream>, Fixture, GameSettings)>,
}

async fn shared(state: bool) -> Shared {
    let dir = tempfile::tempdir().unwrap();
    let sdk = sdk_mock().await;
    let identity = identity_file(dir.path(), json!({}));
    let mut regions = Vec::new();
    for region in [Region::Hk, Region::En] {
        let script = Upstream::new(region.name());
        let f = upstream(script.clone()).await;
        let mut cfg = global_config(region, &f, &sdk, &identity);
        if state {
            cfg.global_login.as_mut().unwrap().state_directory = Some(dir.path().join("sdk-state"));
        }
        regions.push((script, f, cfg));
    }
    Shared {
        dir,
        sdk,
        identity,
        regions,
    }
}

impl Shared {
    /// A (re)started deployment: fresh clients sharing fresh sessions.
    fn start(&self) -> Vec<Arc<GameClient>> {
        let directory = self.regions[0]
            .2
            .global_login
            .as_ref()
            .unwrap()
            .state_directory
            .clone();
        let sessions = sirius_global_sdk::SdkSessions::open(directory.as_deref()).unwrap();
        self.regions
            .iter()
            .map(|(_, _, cfg)| {
                GameClient::for_test_with_sdk_sessions(cfg.clone(), sessions.clone())
            })
            .collect()
    }
    fn state_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.dir.path().join("sdk-state"))
            .map(|d| {
                d.map(|e| e.unwrap().path())
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn regions_share_one_cache_login_per_identity() {
    let d = shared(false).await;
    let clients = d.start();
    let (hk, en) = (&clients[0], &clients[1]);
    assert_eq!(status(hk)["sdk_session"], "none");
    // Concurrent first logins of both regions: one cache.login, one PlayerLogin each.
    let (a, b) = tokio::join!(
        hk.call(PLAYER_DATA, json!({})),
        en.call(PLAYER_DATA, json!({}))
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    for (_, f, _) in &d.regions {
        assert_eq!(count(f, PLAYER_LOGIN), 1);
        assert_eq!(login_id_tokens(f), [REFRESHED_ID_TOKEN]);
    }
    assert_eq!(status(hk)["sdk_session"], "valid");
    assert_eq!(status(en)["sdk_session"], "valid");
    // TOKEN_* in one region makes the shared identity stale: the next login of any region
    // revalidates once, and the other region's session is untouched.
    d.regions[0]
        .0
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(hk.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(status(en)["sdk_session"], "stale");
    hk.call(PLAYER_DATA, json!({})).await.unwrap();
    en.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(count(&d.regions[0].1, PLAYER_LOGIN), 2);
    assert_eq!(count(&d.regions[1].1, PLAYER_LOGIN), 1);
    assert_eq!(status(en)["sdk_session"], "valid");
    // Clients built on their own (no shared registry) keep separate sessions.
    let alone = GameClient::for_test(d.regions[1].2.clone());
    alone.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 3);
    assert!(d.state_files().is_empty());
}

#[tokio::test]
async fn expiring_id_token_is_revalidated_instead_of_shared() {
    let d = shared(false).await;
    d.sdk.tokens.lock().unwrap().extend([jwt(120), jwt(7200)]);
    let clients = d.start();
    clients[0].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(status(&clients[1])["sdk_session"], "expired");
    // Within the expiry margin: the second region revalidates instead of sending it.
    clients[1].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(status(&clients[0])["sdk_session"], "valid");
}

#[tokio::test]
async fn persisted_sdk_session_skips_cache_login_after_restart() {
    let d = shared(true).await;
    let token = jwt(7200);
    d.sdk.tokens.lock().unwrap().push_back(token.clone());
    let first = d.start();
    first[0].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    let files = d.state_files();
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(!text.contains(ACCESS_KEY));
    assert!(!text.contains(UDID));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    drop(first);
    // Restart: both regions log in with the persisted id_token and no SDK request.
    let second = d.start();
    assert_eq!(status(&second[1])["sdk_session"], "valid");
    second[0].call(PLAYER_DATA, json!({})).await.unwrap();
    second[1].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    assert_eq!(
        login_id_tokens(&d.regions[0].1),
        [token.clone(), token.clone()]
    );
    assert_eq!(
        login_id_tokens(&d.regions[1].1),
        std::slice::from_ref(&token)
    );
    let verified = d.start()[1]
        .verify_global_account("en-guest", false)
        .await
        .unwrap();
    assert_eq!(verified["sdk_cache_login"], "reused");
    // TOKEN_* drops the persisted id_token: the next start revalidates.
    d.regions[1]
        .0
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_EXPIRED"));
    assert!(second[1].call(PLAYER_DATA, json!({})).await.is_err());
    drop(second);
    let third = d.start();
    assert_eq!(status(&third[0])["sdk_session"], "none");
    third[0].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    // A state file of a replaced identity (another access key) is ignored.
    drop(third);
    let mut identity: Value = serde_json::from_slice(&std::fs::read(&d.identity).unwrap()).unwrap();
    identity["sdk"]["access_key"] = json!("SECRETACCESSKEY-replaced");
    write_private(&d.identity, &identity);
    assert_eq!(status(&d.start()[0])["sdk_session"], "none");
}

#[tokio::test]
async fn sdk_refusal_stops_every_region_and_survives_restart() {
    let d = shared(true).await;
    d.sdk.codes.lock().unwrap().push_back(900200);
    let first = d.start();
    assert!(matches!(
        first[0].call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    // The other region is disabled by the shared refusal without an SDK request.
    assert!(first[1].call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    for client in &first {
        let s = status(client);
        assert_eq!(s["disabled"], true);
        assert_eq!(s["last_error_code"], "SDK_REFUSED");
        assert_eq!(s["last_sdk_code"], 900200);
        assert_eq!(s["sdk_session"], "refused");
    }
    for (_, f, _) in &d.regions {
        assert_eq!(count(f, PLAYER_LOGIN), 0);
    }
    drop(first);
    // A restart honours the persisted refusal: still nothing is sent.
    let second = d.start();
    assert!(second[1].call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    assert_eq!(status(&second[1])["last_sdk_code"], 900200);
    drop(second);
    // After sdk_refusal_retry_seconds one cache.login may try again.
    let file = d.state_files().pop().unwrap();
    let mut state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    state["refusal"]["at"] = json!(chrono::Utc::now() - chrono::Duration::days(2));
    write_private(&file, &state);
    let third = d.start();
    third[1].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(status(&third[0])["sdk_session"], "valid");
}

#[tokio::test]
async fn regions_waiting_on_a_failed_cache_login_do_not_repeat_it() {
    let d = shared(false).await;
    d.sdk.codes.lock().unwrap().push_back(SDK_HTTP_ERROR);
    let clients = d.start();
    // The identity is held until both regions wait for it. Otherwise a slow machine could start the
    // second call only after the login of the first has failed, and then it may try once more.
    let metrics = sirius_testkit::metrics::Metrics::collect();
    let account = clients[0].test_account("hk-guest");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let held = RevalidationGuard::wait(account.global().unwrap(), deadline).await;
    let both_wait = async {
        let waiter =
            |region| format!(r#"sirius_game_lock_waiters{{region="{region}",lock="sdk_login"}} 1"#);
        let expected = ["en", "hk"].map(waiter);
        let waiters = || metrics.samples("sirius_game_lock_waiters");
        while !expected.iter().all(|waiter| waiters().contains(waiter)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(held.unwrap());
    };
    let (a, b, both_waited) = tokio::join!(
        clients[0].call(PLAYER_DATA, json!({})),
        clients[1].call(PLAYER_DATA, json!({})),
        tokio::time::timeout(Duration::from_secs(10), both_wait)
    );
    both_waited.unwrap();
    assert!(a.is_err() && b.is_err());
    // One SDK request for both regions; neither account is disabled.
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    for client in &clients {
        assert_eq!(status(client)["disabled"], false);
    }
    // The next request tries once more.
    clients[1].call(PLAYER_DATA, json!({})).await.unwrap();
    clients[0].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
}

#[tokio::test]
async fn token_signal_of_an_older_generation_keeps_the_newer_sdk_session() {
    let d = shared(false).await;
    let clients = d.start();
    let (hk, en) = (&clients[0], &clients[1]);
    hk.call(PLAYER_DATA, json!({})).await.unwrap();
    en.call(PLAYER_DATA, json!({})).await.unwrap();
    // hk's TOKEN_* revalidates (generation 2); en's session still uses generation 1.
    d.regions[0]
        .0
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(hk.call(PLAYER_DATA, json!({})).await.is_err());
    hk.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    // A late TOKEN_* on en's older session does not invalidate hk's newer id_token.
    d.regions[1]
        .0
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_EXPIRED"));
    assert!(en.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(status(en)["sdk_session"], "valid");
    en.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(count(&d.regions[1].1, PLAYER_LOGIN), 2);
}

#[tokio::test]
async fn processes_sharing_a_state_directory_keep_each_others_refusal() {
    let d = shared(true).await;
    d.sdk.tokens.lock().unwrap().push_back(jwt(7200));
    // The service has a valid session; a separate process (verify) then gets refused.
    let service = d.start();
    service[0].call(PLAYER_DATA, json!({})).await.unwrap();
    let other = d.start();
    d.regions[1]
        .0
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(other[1].call(PLAYER_DATA, json!({})).await.is_err());
    d.sdk.codes.lock().unwrap().push_back(900200);
    assert!(other[1].call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    // The service's next write keeps the newer refusal instead of overwriting it, and its
    // next login adopts it without an SDK request.
    d.regions[0]
        .0
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(service[0].call(PLAYER_DATA, json!({})).await.is_err());
    assert!(service[0].call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(status(&service[0])["last_sdk_code"], 900200);
    let file = d.state_files().pop().unwrap();
    let state: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(state["refusal"]["code"], 900200);
    assert_eq!(state["id_token"], "");
}

/// Rewrites the deployment's persisted SDK session as last revalidated `days` ago, and
/// optionally refused just now.
fn age_state(d: &Shared, days: i64, refused: bool) {
    let files = d.state_files();
    assert_eq!(files.len(), 1);
    let mut state: Value = serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
    state["validated_at"] = json!(chrono::Utc::now() - chrono::Duration::days(days));
    if refused {
        state["refusal"] = json!({"code": 900200, "at": chrono::Utc::now()});
    }
    write_private(&files[0], &state);
}

#[tokio::test]
async fn sdk_keepalive_revalidates_an_old_identity_once_across_regions() {
    let d = shared(true).await;
    // Never revalidated by this deployment: nothing is sent.
    let fresh = d.start();
    assert_eq!(sdk_keepalive(&fresh[0]).await, 0);
    assert!(crate::keepalive::Worker::for_client(fresh[0].clone()).is_some());
    fresh[0].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    assert!(status(&fresh[0])["sdk_validated_at"].is_string());
    // Recently revalidated: not due.
    assert_eq!(sdk_keepalive(&fresh[1]).await, 0);
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    drop(fresh);
    // 21 days later (restart in between): both regions check concurrently, one
    // cache.login, no PlayerLogin, and the identity is fresh again.
    age_state(&d, 21, false);
    let clients = d.start();
    // The persisted id_token cannot be reused (it carries no exp), yet the time of the last
    // cache.login survives the restart and drives the keepalive.
    assert_eq!(status(&clients[0])["sdk_session"], "none");
    assert!(status(&clients[0])["sdk_validated_at"].is_string());
    let logins: Vec<usize> = d
        .regions
        .iter()
        .map(|(_, f, _)| count(f, PLAYER_LOGIN))
        .collect();
    let (a, b) = tokio::join!(sdk_keepalive(&clients[0]), sdk_keepalive(&clients[1]));
    assert_eq!(a + b, 1);
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    let after: Vec<usize> = d
        .regions
        .iter()
        .map(|(_, f, _)| count(f, PLAYER_LOGIN))
        .collect();
    assert_eq!(after, logins);
    let validated: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(status(&clients[1])["sdk_validated_at"].clone()).unwrap();
    assert!(chrono::Utc::now() - validated < chrono::Duration::minutes(1));
    assert_eq!(sdk_keepalive(&clients[0]).await, 0);
    // The revalidated session serves the next login without another cache.login.
    clients[1].call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
}

#[tokio::test]
async fn sdk_keepalive_never_revalidates_a_refused_identity() {
    let d = shared(true).await;
    d.start()[0].call(PLAYER_DATA, json!({})).await.unwrap();
    age_state(&d, 25, true);
    let clients = d.start();
    assert_eq!(status(&clients[0])["sdk_session"], "refused");
    assert_eq!(sdk_keepalive(&clients[0]).await, 0);
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
}

#[tokio::test]
async fn sdk_keepalive_goes_on_while_the_game_demands_a_newer_client() {
    let d = shared(true).await;
    d.start()[0].call(PLAYER_DATA, json!({})).await.unwrap();
    age_state(&d, 21, false);
    let clients = d.start();
    let (script, f, _) = &d.regions[0];
    clients[0].call(VERSION, json!({})).await.unwrap();
    let refused = (16, "CLIENT_UPDATE_REQUIRED");
    script.call_errors.lock().unwrap().push_back(refused);
    clients[0].call(SERVER_LIST, json!({})).await.unwrap_err();
    let result = clients[0].call(PLAYER_DATA, json!({})).await;
    assert!(matches!(result, Err(AppError::AccountUnavailable)));
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    // The identity expires without it.
    assert_eq!(sdk_keepalive(&clients[0]).await, 1);
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(count(f, PLAYER_LOGIN), 1);
}

#[tokio::test]
async fn sdk_keepalive_does_not_wait_for_the_session_of_a_running_call() {
    let d = shared(true).await;
    d.start()[0].call(PLAYER_DATA, json!({})).await.unwrap();
    age_state(&d, 21, false);
    let clients = d.start();
    let account = clients[0].test_account("hk-guest");
    let running = account.lock_session().await;
    let metrics = sirius_testkit::metrics::Metrics::collect();
    let events = lines(async {
        let keepalive = sdk_keepalive(&clients[0]);
        let revalidated = tokio::time::timeout(Duration::from_secs(10), keepalive).await;
        assert_eq!(revalidated.unwrap(), 1);
    })
    .await;
    assert_eq!(
        events,
        [
            r#"INFO sirius_game::keepalive: Global SDK keepalive cache.login succeeded account=hk-guest region="hk""#
        ]
    );
    assert_eq!(
        metrics.samples("sirius_sdk_logins_total"),
        [r#"sirius_sdk_logins_total{region="hk",purpose="keepalive",result="ok"} 1"#]
    );
    drop(running);
    // The login of the other region waits until nobody revalidates the identity any more, and
    // then finds the result instead of asking the SDK once more.
    age_state(&d, 21, false);
    let clients = d.start();
    let account = clients[0].test_account("hk-guest");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let revalidating = RevalidationGuard::wait(account.global().unwrap(), deadline);
    let revalidating = revalidating.await.unwrap();
    let login = clients[1].call(PLAYER_DATA, json!({}));
    tokio::pin!(login);
    let waited = tokio::time::timeout(Duration::from_millis(200), &mut login).await;
    assert!(waited.is_err());
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(count(&d.regions[1].1, PLAYER_LOGIN), 0);
    drop(revalidating);
    login.await.unwrap();
    assert_eq!(d.sdk.count(sirius_global_sdk::CACHE_LOGIN), 3);
    assert_eq!(count(&d.regions[1].1, PLAYER_LOGIN), 1);
}
