//! What a client says about itself to those who may not see an account.

use crate::{
    path_health::Outcome,
    tests::support::{
        client, config, fixture, framed, global::env, global_region_config, grpc_reply,
        maintenance_reply, pool_config, profile_call, protocol_failure_reply, signal_reply,
        single_account_config, whoami_reply, Reply,
    },
    GameClient, Health,
};
use serde_json::json;
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{VERSION, WHOAMI},
};
use std::collections::BTreeMap;

/// The health with the time of the last success replaced by whether there is one.
async fn health(c: &GameClient) -> (bool, Health) {
    let health = c.health().await;
    let quiet = Health {
        last_success_at: None,
        ..health
    };
    (health.last_success_at.is_some(), quiet)
}
const CALLED: Health = Health {
    called: true,
    last_success_at: None,
    maintenance: false,
    client_outdated: false,
    no_account: false,
    game_path_open: false,
    sdk_path_open: false,
    cdn_credential_unapproved: false,
};

#[tokio::test]
async fn an_outdated_client_and_a_maintenance_end_with_the_next_success() {
    let f = fixture(vec![
        signal_reply("16", "CLIENT_UPDATE_REQUIRED"),
        Reply::version(),
        maintenance_reply("2"),
        Reply::version(),
    ])
    .await;
    let c = client(&f, pool_config());
    assert_eq!(c.health().await, Health::default());
    let outdated = Health {
        client_outdated: true,
        ..CALLED
    };
    let maintenance = Health {
        maintenance: true,
        ..CALLED
    };
    for (succeeded, expected) in [
        (false, outdated),
        (true, CALLED),
        (true, maintenance),
        (true, CALLED),
    ] {
        let _ = c.call(VERSION, json!({})).await;
        assert_eq!(health(&c).await, (succeeded, expected));
    }
}

/// After an update of the game every answer may have the status 0 and a message that nobody can read.
#[tokio::test]
async fn an_answer_that_cannot_be_used_is_no_success() {
    let unusable = |bytes| Reply {
        bytes,
        ..Reply::version()
    };
    let refused = [
        ("no message of the bundle", unusable(framed(vec![0xff; 16]))),
        ("no version in the message", unusable(framed(Vec::new()))),
        ("a part of a message", unusable(vec![0, 0, 0, 0, 9, 1])),
        ("no frame", unusable(Vec::new())),
    ];
    let count = refused.len();
    let mut replies = Vec::from(refused.clone().map(|(_, reply)| reply));
    replies.push(Reply::version());
    replies.extend(refused.clone().map(|(_, reply)| reply));
    replies.push(whoami_reply("somebody-else"));
    replies.push(Reply::version());
    let f = fixture(replies).await;
    let c = client(&f, single_account_config());

    // The game answers, so the path is fine and nothing but the missing success tells of it.
    for (name, _) in &refused {
        let answer = c.call(VERSION, json!({})).await;
        assert!(matches!(answer, Err(AppError::Protocol)), "{name}");
        assert_eq!(health(&c).await, (false, CALLED), "{name}");
    }
    c.call(VERSION, json!({})).await.unwrap();
    let first = c.health().await.last_success_at;
    assert!(first.is_some());
    for (name, _) in &refused {
        assert!(c.call(VERSION, json!({})).await.is_err(), "{name}");
        assert_eq!(c.health().await.last_success_at, first, "{name}");
    }
    let stranger = c.call(WHOAMI, json!({})).await;
    assert!(matches!(stranger, Err(AppError::Protocol)));
    assert_eq!(c.health().await.last_success_at, first);
    c.call(VERSION, json!({})).await.unwrap();
    assert!(c.health().await.last_success_at > first);
    assert_eq!(f.received.lock().unwrap().len(), 2 * count + 3);
}

#[tokio::test]
async fn one_usable_account_is_enough() {
    let f = fixture(vec![Reply::version(), grpc_reply("16"), grpc_reply("16")]).await;
    let c = client(&f, pool_config());
    let _ = profile_call(&c).await;
    assert_eq!(health(&c).await, (true, CALLED));
    let _ = profile_call(&c).await;
    let none = Health {
        no_account: true,
        ..CALLED
    };
    assert_eq!(health(&c).await, (true, none));
}

#[tokio::test]
async fn an_open_path_stays_open_until_a_call_gets_through() {
    let f = fixture(vec![
        protocol_failure_reply(),
        protocol_failure_reply(),
        Reply::version(),
    ])
    .await;
    let c = client(&f, config());
    let open = Health {
        game_path_open: true,
        ..CALLED
    };
    for expected in [CALLED, open] {
        let _ = c.call(VERSION, json!({})).await;
        assert_eq!(health(&c).await, (false, expected));
    }
    // A probe is allowed now. That says nothing about the path yet.
    c.test_path(false).expire_for_test();
    assert_eq!(health(&c).await, (false, open));
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(health(&c).await, (true, CALLED));

    let e = env(Region::Hk).await;
    let c = GameClient::for_test(e.cfg.clone());
    for _ in 0..e.cfg.account_pool.failure_threshold {
        let fault = Outcome::Fault("sdk_transport");
        c.test_path(true).record(None, fault);
    }
    let open = Health {
        sdk_path_open: true,
        ..Health::default()
    };
    assert_eq!(c.health().await, open);
}

#[tokio::test]
async fn a_cdn_credential_is_only_judged_where_there_is_one() {
    let answers = || {
        ["fixture-cdn-secret", "rotated", "fixture-cdn-secret"]
            .map(|credential| Reply::version().header("x-sirius-cred", credential))
    };
    let unapproved = Health {
        cdn_credential_unapproved: true,
        ..CALLED
    };
    let f = fixture(answers().into()).await;
    let c = client(&f, config());
    for expected in [CALLED, unapproved, CALLED] {
        c.call(VERSION, json!({})).await.unwrap();
        assert_eq!(health(&c).await, (true, expected));
    }
    let f = fixture(answers().into()).await;
    let mut anonymous = global_region_config(Region::Hk);
    anonymous.cdn_credential_env = BTreeMap::new();
    let c = client(&f, anonymous);
    for _ in 0..3 {
        c.call(VERSION, json!({})).await.unwrap();
        assert_eq!(health(&c).await, (true, CALLED));
    }
    // A service that only answers queries needs no value for the variable that its configuration names.
    let mut unset = config();
    for variable in unset.cdn_credential_env.values_mut() {
        *variable = "UNSET_FIXTURE_CDN".into();
    }
    let f = fixture(answers().into()).await;
    let c = client(&f, unset);
    assert_eq!(c.health().await, Health::default());
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(health(&c).await, (true, CALLED));
}

/// The default root of the configuration is a guess until the game names one.
#[tokio::test]
async fn a_cdn_credential_is_only_judged_once_the_game_has_named_a_cdn() {
    const OTHER: &str = "https://other-cdn.example.invalid";
    let unapproved = Health {
        cdn_credential_unapproved: true,
        ..CALLED
    };
    let set = config().cdn_credential_env.into_values().next().unwrap();
    let default = config().default_cdn_root;
    let named = |root: &str| Reply::version().header("x-sirius-env", root);
    let approved = named(OTHER).header("x-sirius-cred", "fixture-cdn-secret");
    let default_named = named(&default).header("x-sirius-cred", "fixture-cdn-secret");
    let unset = (default.clone(), "UNSET_FIXTURE_CDN".to_owned());
    for (name, roots) in [
        (
            "without a value for the default root",
            vec![unset, (OTHER.into(), set.clone())],
        ),
        ("without the default root", vec![(OTHER.into(), set)]),
    ] {
        let replies = vec![
            Reply::version(),
            approved.clone(),
            Reply::version(),
            default_named.clone(),
        ];
        let f = fixture(replies).await;
        let mut settings = config();
        settings.cdn_credential_env = BTreeMap::from_iter(roots);
        let c = client(&f, settings);
        assert_eq!(c.health().await, Health::default(), "{name}");
        for expected in [CALLED, CALLED, CALLED, unapproved] {
            c.call(VERSION, json!({})).await.unwrap();
            assert_eq!(health(&c).await, (true, expected), "{name}");
        }
    }
}
