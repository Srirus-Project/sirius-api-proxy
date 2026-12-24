//! One SDK identity across a deployment of all regions.

use crate::{
    client::GameClient,
    global_sdk,
    region::Region,
    tests::support::{
        client, fixture, framed,
        global::{global_config, status, upstream, Upstream},
        message, paths, regional_config,
        sdk::{app_key_env, identity_file, sdk_mock, UID},
        whoami_reply, Reply,
    },
};
use serde_json::json;
use sirius_core::rpc::{PLAYER_DATA, PLAYER_LOGIN, VERSION as V, WHOAMI};

#[tokio::test]
async fn multi_region_jp_hk_en_kr_keep_accounts_and_sessions_isolated() {
    use crate::deployment::DeploymentConfig;
    let dir = tempfile::tempdir().unwrap();
    // One SDK identity, one independent player per Global server.
    let identity = identity_file(dir.path(), json!({}));
    let sdk = sdk_mock().await;
    let mut clients = Vec::new();
    let mut fixtures = Vec::new();
    for region in [Region::Hk, Region::En, Region::Kr] {
        let script = Upstream::new(region.name());
        let f = upstream(script).await;
        let c = GameClient::for_test(global_config(region, &f, &sdk, &identity).game_settings());
        clients.push(c);
        fixtures.push(f);
    }
    // JP keeps static credentials, Whoami before GetPlayerData and no Global headers.
    let id = format!("SIRIUS_TEST_ID_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&id, "jp-player");
    std::env::set_var(format!("{id}_KEY"), "jp-secret");
    let mut jp_cfg = regional_config(Region::Jp);
    jp_cfg.player_id_env = Some(id.clone());
    jp_cfg.player_credential_env = Some(format!("{id}_KEY"));
    let mut data = Reply::version();
    data.bytes = framed(message("app.player.GetPlayerDataResponse", json!({})));
    let jp_f = fixture(vec![Reply::version(), whoami_reply("jp-player"), data]).await;
    let jp = client(&jp_f, jp_cfg.clone());
    jp.call(PLAYER_DATA, json!({})).await.unwrap();
    let jp_seen = paths(&jp_f);
    assert_eq!(jp_seen, [V, WHOAMI, PLAYER_DATA]);
    for (_, headers, _) in jp_f.received.lock().unwrap().iter().skip(1) {
        assert_eq!(headers["x-player-id"], "jp-player");
        assert_eq!(headers["x-platform"], "ios");
        assert!(!headers.contains_key("x-player-bid"));
        assert!(!headers.contains_key("x-resource-version"));
    }
    for (c, f) in clients.iter().zip(&fixtures) {
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(paths(f), [V, PLAYER_LOGIN, PLAYER_DATA]);
    }
    assert_eq!(sdk.count(global_sdk::CACHE_LOGIN), 3);
    for (region, f) in ["hk", "en", "kr"].iter().zip(&fixtures) {
        let received = f.received.lock().unwrap();
        assert_eq!(received[2].1["x-player-id"], format!("PLAYERID-{region}"));
        assert_eq!(
            received[2].1["x-player-credential"],
            format!("SECRETCRED-{region}-1")
        );
        assert_eq!(received[1].1["x-player-bid"], UID);
    }
    // A failure in one region does not touch the others.
    clients[1].reload_accounts().await.unwrap();
    assert_eq!(status(&clients[0])["session_state"], "active");
    assert_eq!(status(&clients[1])["session_state"], "relogin_pending");
    // The same shapes validate as one four-region deployment.
    let key = app_key_env();
    let path = identity.display().to_string().replace('\\', "/");
    let yaml = format!(
        r#"listen: 127.0.0.1:0
regions:
  jp:
    region: jp
    environment: release
    endpoint: https://api.example
    client_version: 1.0.3
    api_token_env: {jp_api}
    internal_token_env: {jp_internal}
    player_id_env: {id}
    player_credential_env: {id}_KEY
    default_cdn_root: https://cdn.example
    cdn_credential_env: {{"https://cdn.example": SIRIUS_UNUSED}}
{globals}"#,
        jp_api = jp_cfg.api_token_env,
        jp_internal = jp_cfg.internal_token_env,
        globals = [("hk", "https://l12-prod-hk-all-gs-sirius.gamerfusiontech.com"),
                   ("en", "https://l14-prod-va-all-gs-sirius.bilibiligame.net"),
                   ("kr", "https://l14-prod-kr-all-gs-sirius.bilibiligame.net")]
            .iter()
            .map(|(r, endpoint)| format!(
                "  {r}:\n    region: {r}\n    environment: release\n    endpoint: {endpoint}\n    client_version: 1.0.1\n    api_token_env: SIRIUS_{r}_API\n    internal_token_env: SIRIUS_{r}_INTERNAL\n    default_cdn_root: https://cdn.example/prod/{r}_fixture\n    cdn_credential_env: {{}}\n    accounts:\n      - name: {r}-guest\n        global_identity_file: \"{path}\"\n    global_login:\n      sdk_app_key_env: {key}\n      login_min_interval_seconds: 600\n"
            ))
            .collect::<String>()
    );
    let deployment = DeploymentConfig::parse(&yaml).unwrap();
    let DeploymentConfig::Multi(multi) = &deployment else {
        panic!("multi-region expected");
    };
    assert_eq!(multi.regions.len(), 4);
    assert!(multi.regions["kr"].accounts[0]
        .global_identity_file
        .is_some());
    // Global accounts require the session lock.
    assert!(DeploymentConfig::parse(&yaml.replacen(
        "    global_login:",
        "    session_lock: false\n    global_login:",
        1
    ))
    .is_err());
    // An identity file on the JP profile is rejected.
    let jp_static = format!("    player_id_env: {id}\n    player_credential_env: {id}_KEY\n");
    assert!(yaml.contains(&jp_static));
    assert!(DeploymentConfig::parse(&yaml.replacen(
        &jp_static,
        &format!(
            "    accounts:\n      - name: jp-guest\n        global_identity_file: \"{path}\"\n"
        ),
        1
    ))
    .is_err());
}
