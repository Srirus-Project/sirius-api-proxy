//! The libpq environment: what is replaced, ignored or refused.
use super::{connection, tls_connection, DEADLINE};
use crate::{
    ambient::{address_redirects, inherited},
    Connection, Error,
};
use sirius_testkit::env::TempEnv;
use sqlx::postgres::PgSslMode;

#[test]
fn ambient_host_address_is_refused_only_when_it_redirects() {
    for (host, address, redirects) in [
        ("db.example", Some("203.0.113.9"), true),
        ("db.example", Some("::1"), true),
        ("127.0.0.1", Some("203.0.113.9"), false),
        ("::1", Some("203.0.113.9"), false),
        ("db.example", Some("db.example"), false),
        ("db.example", Some(""), false),
        ("db.example", None, false),
    ] {
        assert_eq!(
            address_redirects(host, address),
            redirects,
            "{host} {address:?}"
        );
    }
}

#[test]
fn master_database_rejects_only_inherited_libpq_client_environment() {
    // SQLx 0.9 reads these and nothing in the explicit configuration replaces them.
    for name in ["PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY", "PGOPTIONS"] {
        assert_eq!(inherited(|n| n == name), Some(name));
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
        assert_eq!(inherited(|n| n == name), None, "{name}");
    }
    assert_eq!(inherited(|_| false), None);
    let password = TempEnv::new("SIRIUS_DB_AMBIENT", "ambient-scope-password");
    let mut explicit = connection(password.name());
    explicit.host = "127.0.0.2".into();
    explicit.port = 5433;
    explicit.database = "sirius_scope".into();
    explicit.username = "sirius_scope_user".into();
    let options = explicit.options("sirius-scope", DEADLINE).unwrap();
    assert_eq!(options.get_host(), "127.0.0.2");
    assert_eq!(options.get_port(), 5433);
    assert_eq!(options.get_database(), Some("sirius_scope"));
    assert_eq!(options.get_username(), "sirius_scope_user");
    assert!(options.get_socket().is_none());
    assert!(matches!(options.get_ssl_mode(), PgSslMode::Disable));
    assert_eq!(options.get_application_name(), Some("sirius-scope"));
    assert_eq!(
        options.get_options(),
        Some("-c statement_timeout=10000 -c lock_timeout=10000")
    );
    explicit.plaintext_loopback = false;
    assert!(matches!(
        explicit
            .options("sirius-scope", DEADLINE)
            .unwrap()
            .get_ssl_mode(),
        PgSslMode::VerifyFull
    ));
}

/// The client variables documented for libpq 18, with values that SQLx could take over.
const LIBPQ_VARIABLES: &[(&str, &str)] = &[
    ("PGHOST", "ambient.example"),
    ("PGHOSTADDR", "203.0.113.9"),
    ("PGPORT", "54329"),
    ("PGDATABASE", "ambient"),
    ("PGUSER", "ambient"),
    ("PGPASSWORD", "ambient"),
    ("PGPASSFILE", "ambient"),
    ("PGREQUIREAUTH", "none"),
    ("PGCHANNELBINDING", "disable"),
    ("PGSERVICE", "ambient"),
    ("PGSERVICEFILE", "ambient"),
    ("PGOPTIONS", "-c search_path=ambient"),
    ("PGAPPNAME", "ambient"),
    ("PGSSLMODE", "allow"),
    ("PGREQUIRESSL", "0"),
    ("PGSSLNEGOTIATION", "direct"),
    ("PGSSLCOMPRESSION", "1"),
    ("PGSSLCERT", "ambient"),
    ("PGSSLKEY", "ambient"),
    ("PGSSLCERTMODE", "require"),
    ("PGSSLROOTCERT", "ambient"),
    ("PGSSLCRL", "ambient"),
    ("PGSSLCRLDIR", "ambient"),
    ("PGSSLSNI", "0"),
    ("PGREQUIREPEER", "ambient"),
    ("PGSSLMINPROTOCOLVERSION", "TLSv1"),
    ("PGSSLMAXPROTOCOLVERSION", "TLSv1.2"),
    ("PGGSSENCMODE", "require"),
    ("PGKRBSRVNAME", "ambient"),
    ("PGGSSLIB", "ambient"),
    ("PGGSSDELEGATION", "1"),
    ("PGCONNECT_TIMEOUT", "2"),
    ("PGCLIENTENCODING", "LATIN1"),
    ("PGTARGETSESSIONATTRS", "any"),
    ("PGLOADBALANCEHOSTS", "random"),
    ("PGMINPROTOCOLVERSION", "3.0"),
    ("PGMAXPROTOCOLVERSION", "3.2"),
    ("PGDATESTYLE", "ambient"),
    ("PGTZ", "ambient"),
    ("PGGEQO", "off"),
    ("PGSYSCONFDIR", "ambient"),
    ("PGLOCALEDIR", "ambient"),
];

/// Runs itself again as a child process: the variables are process-wide and would disturb
/// the other database tests.
#[test]
fn every_libpq_variable_is_replaced_ignored_or_refused() {
    const CHILD: &str = "SIRIUS_TEST_LIBPQ_CHILD";
    const PASSWORD: &str = "SIRIUS_TEST_LIBPQ_PASSWORD";
    if std::env::var_os(CHILD).is_some() {
        return check_libpq_variables(PASSWORD);
    }
    let module = module_path!().split_once("::").unwrap().1;
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
        {
            child.env_remove(name);
        }
    }
    let output = child
        .arg("--exact")
        .arg(format!(
            "{module}::every_libpq_variable_is_replaced_ignored_or_refused"
        ))
        .env(CHILD, "1")
        .env(PASSWORD, "explicit")
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed"),
        "{report}"
    );
}

fn check_libpq_variables(password_env: &str) {
    const REFUSED: [&str; 5] = [
        "PGHOSTADDR",
        "PGOPTIONS",
        "PGSSLCERT",
        "PGSSLKEY",
        "PGSSLROOTCERT",
    ];
    for (host, connection, expected) in [
        ("db.example", tls_connection(password_env), &REFUSED[..]),
        // An IP address as host leaves nothing for PGHOSTADDR to redirect.
        ("192.0.2.7", tls_connection(password_env), &REFUSED[1..]),
        ("127.0.0.1", connection(password_env), &REFUSED[1..]),
    ] {
        let connection = Connection {
            host: host.into(),
            ..connection
        };
        let options = || connection.options("explicit", DEADLINE);
        // The Debug form shows every field, including those without a getter.
        let explicit = format!("{:?}", options().unwrap());
        let mut refused = Vec::new();
        for &(name, value) in LIBPQ_VARIABLES {
            std::env::set_var(name, value);
            let options = options();
            std::env::remove_var(name);
            match options {
                Ok(options) => {
                    assert!(format!("{options:?}") == explicit, "{name} survives");
                }
                Err(Error::Environment(variable)) => {
                    assert_eq!(variable, name);
                    refused.push(name);
                }
                Err(error) => panic!("{name}: {error}"),
            }
        }
        assert_eq!(refused, expected, "{host}");
    }
}
