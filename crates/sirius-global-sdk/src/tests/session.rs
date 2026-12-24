//! The shared session of an identity and its state file.

use crate::{SdkAccount, SdkSession, SdkSessions};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sirius_core::{error::AppError, files::private_options};
use sirius_testkit::contracts::vector;
use std::{io::Write, path::Path, sync::Arc, time::Duration};

/// The identity of `sdk_session` in `tests/fixtures/contracts/vectors.json`, where an independent
/// script computed the name of the file and the fingerprint of the access key.
const FILE: &str = "sdk-session-d67b7223ce51558f.json";
const FINGERPRINT: &str = "4a432a051721c893";
fn account(id_token: &str, mid: Option<&str>) -> SdkAccount {
    SdkAccount {
        uid: "10000001".into(),
        access_key: "synthetic-access-key".into(),
        id_token: id_token.into(),
        mid: mid.map(str::to_owned),
    }
}

/// An `id_token` that expires `seconds` from now.
fn id_token(seconds: i64) -> String {
    let claims = json!({"exp": Utc::now().timestamp() + seconds}).to_string();
    format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(claims))
}

/// What a session in `directory` starts with, in a process of its own.
fn restarted(directory: &Path) -> Arc<SdkSession> {
    let sessions = SdkSessions::open(Some(directory)).unwrap();
    sessions.session(&account("", None))
}

fn write(directory: &Path, content: &str) {
    let path = directory.join(FILE);
    let _ = std::fs::remove_file(&path);
    let mut file = private_options()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.write_all(content.as_bytes()).unwrap();
}

/// The service reads the files of earlier versions after an upgrade, and they read its files after
/// a rollback.
#[test]
fn sdk_session_files_keep_their_content_byte_for_byte() {
    let content = |id_token: &str, mid: &str, validated_at: &str, refusal: &str| {
        format!(
            "{{\"schema\":1,\"uid\":\"10000001\",\"access_key_fingerprint\":\"{FINGERPRINT}\",\
             \"id_token\":\"{id_token}\",\"mid\":{mid},\"validated_at\":{validated_at},\
             \"refusal\":{refusal}}}"
        )
    };
    let text = |time: DateTime<Utc>| serde_json::to_string(&time).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let stored = || std::fs::read_to_string(directory.path().join(FILE)).unwrap();
    let (first, second) = (id_token(7200), id_token(9000));
    let earlier = "\"2026-01-02T03:04:05.123456789Z\"";
    write(directory.path(), &content(&first, "\"7\"", earlier, "null"));

    let session = restarted(directory.path());
    assert_eq!(session.label(Utc::now()), "valid");
    assert_eq!(text(session.validated_at().unwrap()), earlier);
    let (reused, generation) = session.reusable(Utc::now()).unwrap();
    assert_eq!(
        (reused.id_token.as_str(), reused.mid.as_deref()),
        (first.as_str(), Some("7"))
    );
    assert_eq!(reused.access_key, "synthetic-access-key");

    session.mark_stale(generation);
    assert_eq!(stored(), content("", "null", earlier, "null"));

    session.validated(account(&second, None));
    let validated_at = text(session.validated_at().unwrap());
    assert_eq!(stored(), content(&second, "null", &validated_at, "null"));

    session.refused(900200);
    let now = Utc::now();
    let refusal = session.refusal(now, chrono::Duration::days(1)).unwrap();
    let refusal = format!("{{\"code\":900200,\"at\":{}}}", text(refusal.at));
    assert_eq!(stored(), content("", "null", &validated_at, &refusal));
    assert_eq!(restarted(directory.path()).label(now), "refused");

    let mut names: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, [FILE], "temporary files stay behind");
}

#[test]
fn unusable_sdk_session_files_are_ignored() {
    let good = json!({"schema": 1, "uid": "10000001", "access_key_fingerprint": FINGERPRINT,
                      "id_token": id_token(7200), "validated_at": Utc::now()});
    let directory = tempfile::tempdir().unwrap();
    let label = |content: &str| {
        write(directory.path(), content);
        restarted(directory.path()).label(Utc::now())
    };
    assert_eq!(label(&good.to_string()), "valid");
    for (key, value) in [
        ("schema", json!(2)),
        ("uid", json!("10000002")),
        ("access_key_fingerprint", json!("0000000000000000")),
        ("access_key", json!("x")),
        ("mid", json!("x".repeat(16 * 1024))),
        // Read, but its token cannot be sent again.
        ("id_token", json!(id_token(299))),
        ("id_token", json!("without-exp")),
        ("mid", json!("line\nbreak")),
    ] {
        let mut content = good.clone();
        content[key] = value;
        assert_eq!(label(&content.to_string()), "none", "{key}");
    }
    assert_eq!(label("{"), "none");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        write(directory.path(), &good.to_string());
        let path = directory.path().join(FILE);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(restarted(directory.path()).label(Utc::now()), "none");
    }
}

#[test]
fn accounts_of_one_sdk_identity_share_its_session_while_one_uses_it() {
    let sessions = SdkSessions::open(None).unwrap();
    let first = sessions.session(&account("", None));
    first.validated(account("token", None));
    // The key is the identity, not its current id_token.
    let same = sessions.session(&account("other", Some("7")));
    assert!(Arc::ptr_eq(&first, &same));
    let mut replaced = account("", None);
    replaced.access_key.push('2');
    let other = sessions.session(&replaced);
    assert!(!Arc::ptr_eq(&first, &other));
    assert_eq!(other.label(Utc::now()), "none");
    drop((first, same));
    let next = sessions.session(&account("", None));
    assert_eq!(next.label(Utc::now()), "none");
}

#[tokio::test]
async fn processes_take_turns_with_the_lock_beside_the_sdk_session_file() {
    let soon = || tokio::time::Instant::now() + Duration::from_millis(20);
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let (service, command) = (restarted(&state), restarted(&state));
    let held = service.exclusive(soon()).await.unwrap();
    assert!(held.is_some());
    assert!(state.join(format!("{FILE}.lock")).exists());
    assert!(matches!(
        command.exclusive(soon()).await,
        Err(AppError::Timeout)
    ));
    let token = id_token(7200);
    service.validated(account(&token, None));
    assert_eq!(command.label(Utc::now()), "none");
    drop(held);
    // The next holder uses the answer of the first one instead of asking again.
    let _held = command.exclusive(soon()).await.unwrap().unwrap();
    let (reused, _) = command.reusable(Utc::now()).unwrap();
    assert_eq!(reused.id_token, token);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&state), 0o700);
        assert_eq!(mode(&state.join(FILE)), 0o600);
        assert_eq!(mode(&state.join(format!("{FILE}.lock"))), 0o600);
    }
    let memory = SdkSessions::open(None).unwrap();
    let memory = memory.session(&account("", None));
    assert!(memory.exclusive(soon()).await.unwrap().is_none());
}

/// Another name would forget the persisted SDK session of every identity.
#[test]
fn sdk_session_file_name_matches_the_independent_vector() {
    let vector = vector("sdk_session");
    let text = |name: &str| vector[name].as_str().unwrap().to_owned();
    let directory = tempfile::tempdir().unwrap();
    let sessions = SdkSessions::open(Some(directory.path())).unwrap();
    let account = SdkAccount {
        uid: text("uid"),
        access_key: text("access_key"),
        id_token: "synthetic".into(),
        mid: None,
    };
    sessions.session(&account).validated(account);
    let file = directory.path().join(text("file"));
    let persisted: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(persisted["schema"], 1);
    assert_eq!(persisted["uid"], vector["uid"]);
    assert_eq!(
        persisted["access_key_fingerprint"],
        vector["access_key_fingerprint"]
    );
}
