//! Creation of a guest identity file.

use crate::{
    global_sdk::{self, OriginPolicy},
    tests::support::{
        sdk::{app_key_env, device, sdk_mock, ACCESS_KEY, ID_TOKEN, UDID, UID},
        write_private,
    },
};

#[tokio::test]
async fn bootstrap_plans_offline_and_creates_exactly_one_guest_with_the_flag() {
    use crate::global_account::{bootstrap, BootstrapOptions};
    let sdk = sdk_mock().await;
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let device_file = dir.path().join("device.json");
    write_private(&device_file, &device());
    let identity = dir.path().join("guest.json");
    let mut options = BootstrapOptions {
        device_file: device_file.clone(),
        identity_file: identity.clone(),
        sdk_origin: sdk.url.clone(),
        app_key_env: app_key_env(),
        client_version: "1.0.3".into(),
        create_sdk_guest: false,
    };
    let plan = bootstrap(&options, OriginPolicy::Loopback).await.unwrap();
    assert_eq!(plan["network_requests"], 0);
    assert!(sdk.requests.lock().unwrap().is_empty());
    assert!(!identity.exists());
    options.create_sdk_guest = true;
    // The command accepts official origins only: a mock is refused before anything is sent.
    let refused = bootstrap(&options, OriginPolicy::Official)
        .await
        .unwrap_err();
    assert!(refused.contains("official"), "{refused}");
    assert!(sdk.requests.lock().unwrap().is_empty());
    assert!(!crate::global_account::attempt_marker(&identity).exists());
    // An invalid client version fails before anything is sent or marked.
    options.client_version = "latest".into();
    assert!(bootstrap(&options, OriginPolicy::Loopback).await.is_err());
    assert!(sdk.requests.lock().unwrap().is_empty());
    assert!(!crate::global_account::attempt_marker(&identity).exists());
    options.client_version = "1.0.3".into();
    let created = bootstrap(&options, OriginPolicy::Loopback).await.unwrap();
    assert_eq!(created["sdk_guest_created"], true);
    assert!(!created.to_string().contains(ACCESS_KEY));
    assert_eq!(sdk.count(global_sdk::TOURIST_LOGIN), 1);
    {
        let requests = sdk.requests.lock().unwrap();
        let (_, headers, form) = &requests[0];
        assert_eq!(headers["user-agent"], "Mozilla/5.0 BSGameSDK");
        assert!(!headers.contains_key("accept-encoding"));
        assert_eq!(headers["api-version"], "1");
        assert_eq!(headers["one-sdk-ver"], "1.25.0");
        assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
        assert_eq!(form["channel_id"], "100");
        assert_eq!(form["platform"], "google");
        assert_eq!(form["app_ver"], "1.0.3");
        assert_eq!(form["udid"], UDID);
        assert!(!form.contains_key("access_key"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&identity).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let loaded = crate::global_account::Identity::load(&identity).unwrap();
    assert_eq!(
        (loaded.sdk.uid.as_str(), loaded.sdk.access_key.as_str()),
        (UID, ACCESS_KEY)
    );
    assert_eq!(loaded.sdk.id_token, ID_TOKEN);
    // Never repeated: the identity and attempt marker block a second run before any request.
    assert!(bootstrap(&options, OriginPolicy::Loopback).await.is_err());
    std::fs::remove_file(&identity).unwrap();
    assert!(bootstrap(&options, OriginPolicy::Loopback).await.is_err());
    assert_eq!(sdk.requests.lock().unwrap().len(), 1);
    // A CAPTCHA stops without an identity file; the marker keeps the attempt visible.
    let other = dir.path().join("second.json");
    options.identity_file = other.clone();
    sdk.codes
        .lock()
        .unwrap()
        .push_back(global_sdk::CAPTCHA_CODE);
    let error = bootstrap(&options, OriginPolicy::Loopback)
        .await
        .unwrap_err();
    assert!(error.contains("CAPTCHA"));
    assert!(!other.exists());
    assert!(dir.path().join("second.json.attempt.json").exists());
    assert_eq!(sdk.requests.lock().unwrap().len(), 2);
    // Official origins only.
    options.identity_file = dir.path().join("third.json");
    options.sdk_origin = "https://example.com".into();
    assert!(bootstrap(&options, OriginPolicy::Loopback).await.is_err());
    assert_eq!(sdk.requests.lock().unwrap().len(), 2);
}
