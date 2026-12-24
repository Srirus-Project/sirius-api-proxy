//! The rules for the settings of a connection.
use super::{connection, tls_connection, DEADLINE};
use crate::{Connection, Error};
use sirius_testkit::env::TempEnv;

#[test]
fn an_unusable_connection_setting_is_refused_by_name() {
    type Change = fn(&mut Connection);
    let changes: [(Error, &[Change]); 6] = [
        (
            Error::Host,
            &[
                |c| c.host.clear(),
                |c| c.host = "h".repeat(257),
                |c| c.host = "db.example\n".into(),
                |c| c.host = "db.example/x".into(),
                |c| c.host = "db.example\\x".into(),
                |c| c.host = "user@db.example".into(),
                |c| c.host = "db.example?sslmode=disable".into(),
                |c| c.host = "db.example#x".into(),
                |c| c.host = "db example".into(),
            ],
        ),
        (Error::Port, &[|c| c.port = 0]),
        (
            Error::Database,
            &[
                |c| c.database.clear(),
                |c| c.database = "d".repeat(257),
                |c| c.database = "a\0b".into(),
            ],
        ),
        (
            Error::Username,
            &[
                |c| c.username.clear(),
                |c| c.username = "u".repeat(257),
                |c| c.username = "a\tb".into(),
            ],
        ),
        (
            Error::PasswordVariable,
            &[
                |c| c.password_env.clear(),
                |c| c.password_env = "P".repeat(129),
                |c| c.password_env = "BAD-NAME".into(),
            ],
        ),
        (
            Error::Plaintext,
            &[
                |c| c.plaintext_loopback = true,
                |c| {
                    c.host = "localhost".into();
                    c.plaintext_loopback = true;
                },
                |c| {
                    c.host = "192.0.2.7".into();
                    c.plaintext_loopback = true;
                },
                |c| {
                    c.host = "127.0.0.1".into();
                    c.plaintext_loopback = true;
                    c.root_certificate = Some("ca.pem".into());
                },
            ],
        ),
    ];
    tls_connection("P").validate().unwrap();
    for (error, changes) in changes {
        // The text reaches the operator with the refusal, so it has to say what is wanted.
        let text = error.to_string();
        assert!(text.contains(" must ") || text.contains(" may "), "{text}");
        for (index, change) in changes.iter().enumerate() {
            let mut bad = tls_connection("P");
            change(&mut bad);
            assert_eq!(bad.validate(), Err(error), "change {index}");
            // Nothing is read from the environment for it, not even the password.
            assert_eq!(bad.options("sirius", DEADLINE).unwrap_err(), error);
        }
    }
    for host in ["127.0.0.1", "127.8.9.10", "::1"] {
        let mut local = connection("P");
        local.host = host.into();
        local.validate().unwrap();
    }
}

#[test]
fn a_root_certificate_is_a_small_regular_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = |name: &str, bytes: usize| {
        let path = directory.path().join(name);
        std::fs::write(&path, vec![b'x'; bytes]).unwrap();
        path
    };
    let password = TempEnv::new("SIRIUS_DB_ROOT", "root-certificate-password");
    let with = |path| Connection {
        root_certificate: Some(path),
        ..tls_connection(password.name())
    };
    for good in [file("one", 1), file("largest", 1024 * 1024)] {
        let options = with(good.clone()).options("sirius", DEADLINE).unwrap();
        let shown = format!("{options:?}");
        assert!(shown.contains(good.file_name().unwrap().to_str().unwrap()));
    }
    let refuse = |path| assert_eq!(with(path).validate(), Err(Error::RootCertificate));
    for path in [
        file("empty", 0),
        file("oversized", 1024 * 1024 + 1),
        directory.path().join("missing"),
        directory.path().into(),
    ] {
        refuse(path);
    }
    #[cfg(unix)]
    {
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(directory.path().join("one"), &link).unwrap();
        refuse(link);
    }
}

#[test]
fn an_unusable_password_is_refused_without_naming_it() {
    let password = TempEnv::new("SIRIUS_DB_PASSWORD", "p".repeat(4096));
    let connection = connection(password.name());
    connection.options("sirius", DEADLINE).unwrap();
    for value in [String::new(), "p".repeat(4097)] {
        password.set(value);
        let error = connection.options("sirius", DEADLINE).unwrap_err();
        assert_eq!(error, Error::Password);
        let text = error.to_string();
        assert!(!text.contains("pppp") && !text.contains(password.name()));
    }
    drop(password);
    assert_eq!(
        connection.options("sirius", DEADLINE).unwrap_err(),
        Error::Password
    );
}
