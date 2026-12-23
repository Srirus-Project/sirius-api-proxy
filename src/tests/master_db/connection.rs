//! Connection policy, read deadline and the libpq environment.

use crate::tests::support::{master_database_config, registry_fixture, registry_scope};
use std::sync::Arc;

#[tokio::test]
async fn master_database_policy_rejects_unsafe_transport_and_source_before_connecting() {
    use crate::master_database::{self as db, Error};
    let good = master_database_config();
    good.validate().unwrap();
    for host in [
        "localhost",
        "db.example",
        "127.0.0.1/other",
        "user@127.0.0.1",
        "",
    ] {
        let mut c = good.clone();
        c.host = host.into();
        assert!(c.validate().is_err());
    }
    for n in [0, 10001] {
        let mut c = good.clone();
        c.keep_snapshots = n;
        assert!(c.validate().is_err());
    }
    for n in [0, 65] {
        let mut c = good.clone();
        c.max_read_connections = n;
        assert!(c.validate().is_err());
    }
    let mut secure = good.clone();
    secure.host = "db.example".into();
    secure.plaintext_loopback = false;
    secure.validate().unwrap();
    let (_root, _input, source, _) = registry_fixture();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let current = String::from_utf8(before.clone()).unwrap();
    let document = crate::master_registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: crate::master_registry::PublishedManifest =
        serde_json::from_slice(&document.bytes).unwrap();
    std::fs::write(
        source.join(current.trim()).join(&manifest.files[0].name),
        b"{}",
    )
    .unwrap();
    // No database or password is needed to prove corrupt source never reaches a connection.
    assert!(matches!(
        db::publish(&good, &source, registry_scope()).await,
        Err(Error::Snapshot)
    ));
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
}

#[tokio::test]
async fn master_database_read_deadline_is_bounded_defaulted_and_separate_from_writes() {
    use crate::master_database as db;
    use std::time::Duration;
    let password = format!("SIRIUS_TEST_DB_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&password, "fixture-db-secret");
    let mut good = master_database_config();
    good.password_env = password;
    // The client_auth-style literal (no read deadline) keeps validating.
    good.validate().unwrap();
    for seconds in [1, 600] {
        let mut c = good.clone();
        c.read_timeout_seconds = Some(seconds);
        c.validate().unwrap();
    }
    for seconds in [0, 601] {
        let mut c = good.clone();
        c.read_timeout_seconds = Some(seconds);
        assert!(c.validate().is_err());
    }
    let yaml = "host: 127.0.0.1\ndatabase: d\nusername: u\npassword_env: P\n";
    let parsed: db::Config =
        yaml_serde::from_str(&format!("{yaml}read_timeout_seconds: 5\n")).unwrap();
    assert_eq!(parsed.read_timeout_seconds, Some(5));
    assert_eq!(
        yaml_serde::from_str::<db::Config>(yaml)
            .unwrap()
            .read_timeout_seconds,
        None
    );
    assert!(yaml_serde::from_str::<db::Config>(&format!("{yaml}read_timeout_ms: 5\n")).is_err());
    let mut c = good.clone();
    c.timeout_seconds = 120;
    assert_eq!(c.read_timeout(), Duration::from_secs(30));
    c.timeout_seconds = 10;
    assert_eq!(c.read_timeout(), Duration::from_secs(10));
    c.read_timeout_seconds = Some(45);
    assert_eq!(c.read_timeout(), Duration::from_secs(45));
    // Writers keep timeout_seconds for their server deadlines; readers use the read deadline.
    c.timeout_seconds = 120;
    c.read_timeout_seconds = None;
    let write = c.options_named("sirius-master-database").unwrap();
    let write = write.get_options().unwrap();
    assert!(write.contains("statement_timeout=120000"), "{write}");
    assert!(write.contains("lock_timeout=120000"), "{write}");
    let read = c.read_options().unwrap();
    let read = read.get_options().unwrap().to_owned();
    assert!(read.contains("statement_timeout=30000"), "{read}");
    assert!(read.contains("lock_timeout=30000"), "{read}");
    assert!(!read.contains("fixture-db-secret"));
    let (deadline, acquire, options) = db::Reader::new(&c).unwrap().limits().await;
    assert_eq!(
        (deadline, acquire, options.as_deref()),
        (
            Duration::from_secs(30),
            Duration::from_secs(5),
            Some(read.as_str())
        )
    );
    c.read_timeout_seconds = Some(2);
    let (deadline, acquire, options) = db::Reader::new(&c).unwrap().limits().await;
    assert_eq!(
        (deadline, acquire),
        (Duration::from_secs(2), Duration::from_secs(2))
    );
    let options = options.unwrap();
    assert!(options.contains("statement_timeout=2000"), "{options}");
    assert!(options.contains("lock_timeout=2000"), "{options}");
}

#[tokio::test]
async fn master_database_reads_fail_fast_on_unresponsive_server_and_retry() {
    use crate::master_database::{self as db, Error};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    let password = format!("SIRIUS_TEST_DB_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&password, "fixture-db-secret");
    // A black-hole PostgreSQL: connections are accepted and held open, but never answered.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
    });
    let mut c = master_database_config();
    c.password_env = password;
    c.port = port;
    c.timeout_seconds = 600;
    c.read_timeout_seconds = Some(1);
    let reader = db::Reader::new(&c).unwrap();
    let scope = registry_scope();
    let expect_fast = |started: Instant, result: Result<(), Error>| {
        let error = result.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(matches!(error, Error::Timeout | Error::Database));
        let text = error.to_string();
        assert!(!text.contains("127.0.0.1") && !text.contains(&port.to_string()));
    };
    let started = Instant::now();
    expect_fast(
        started,
        reader.document(&scope, None, None).await.map(|_| ()),
    );
    let started = Instant::now();
    expect_fast(started, reader.history(&scope, 20, None).await.map(|_| ()));
    let wait_for = |n: usize| {
        let accepted = accepted.clone();
        async move {
            let started = Instant::now();
            while accepted.load(Ordering::SeqCst) < n && started.elapsed() < Duration::from_secs(2)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            accepted.load(Ordering::SeqCst)
        }
    };
    let seen = wait_for(1).await;
    assert!(seen >= 1);
    // No failure is latched: the next read tries the server again.
    let started = Instant::now();
    expect_fast(
        started,
        reader.document(&scope, None, None).await.map(|_| ()),
    );
    assert!(wait_for(seen + 1).await > seen);
    server.abort();
}

#[test]
fn master_database_rejects_only_inherited_libpq_client_environment() {
    use crate::master_database::ambient_libpq_configuration as ambient;
    // SQLx 0.9 reads these and nothing in the explicit configuration replaces them.
    for name in ["PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY", "PGOPTIONS"] {
        assert!(ambient(|n| n == name), "{name}");
    }
    // SQLx reads these too, but explicit values replace them (checked below against the real
    // process environment). Only PGHOSTADDR also depends on the configured host and has a check
    // of its own. PGPASSFILE is never consulted. Server installation variables are set wherever
    // PostgreSQL is installed (GitHub Windows runners also set PGUSER and PGPASSWORD) and must
    // not disable the database transport.
    for name in [
        "PGHOST",
        "PGHOSTADDR",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGPASSFILE",
        "PGDATABASE",
        "PGSSLMODE",
        "PGAPPNAME",
        "PGDATA",
        "PGBIN",
        "PGROOT",
    ] {
        assert!(!ambient(|n| n == name), "{name}");
    }
    assert!(!ambient(|_| false));
    let mut config = master_database_config();
    config.host = "127.0.0.2".into();
    config.port = 5433;
    config.database = "sirius_scope".into();
    config.username = "sirius_scope_user".into();
    config.password_env = format!("SIRIUS_DB_AMBIENT_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&config.password_env, "ambient-scope-password");
    let options = config.options().unwrap();
    assert_eq!(options.get_host(), "127.0.0.2");
    assert_eq!(options.get_port(), 5433);
    assert_eq!(options.get_database(), Some("sirius_scope"));
    assert_eq!(options.get_username(), "sirius_scope_user");
    assert!(options.get_socket().is_none());
    assert!(matches!(
        options.get_ssl_mode(),
        sqlx::postgres::PgSslMode::Disable
    ));
    assert_eq!(
        options.get_application_name(),
        Some("sirius-master-database")
    );
    assert_eq!(
        options.get_options(),
        Some("-c statement_timeout=10000 -c lock_timeout=10000")
    );
    config.plaintext_loopback = false;
    assert!(matches!(
        config.options().unwrap().get_ssl_mode(),
        sqlx::postgres::PgSslMode::VerifyFull
    ));
}
