//! The tables from an empty database, from the one of an earlier release and in a steady state. Every
//! test has a database of its own, so it may drop tables and watch the statements.

use super::test_database;
use crate::{publish, Config, Error, Receipt};
use sirius_core::scope::Scope;
use sirius_master::fixtures::{install_plain_master, registry_fixture, registry_scope};
use sirius_testkit::locks::POSTGRES_TEST_LOCK;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use std::{future::Future, path::Path};

/// Runs `test` with a new empty database and drops it afterwards.
async fn with_empty_database<F>(test: impl FnOnce(Config) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let mut server = connect(&test_database()).await;
    let name = format!("sirius_schema_{}", uuid::Uuid::new_v4().simple());
    execute(&mut server, format!("CREATE DATABASE {name}")).await;
    let config = Config {
        database: name.clone(),
        ..test_database()
    };
    let outcome = tokio::spawn(test(config)).await;
    execute(&mut server, format!("DROP DATABASE {name} WITH (FORCE)")).await;
    outcome.unwrap();
}
async fn connect(config: &Config) -> PgConnection {
    PgConnection::connect_with(&config.options().unwrap())
        .await
        .unwrap()
}
async fn execute(connection: &mut PgConnection, statements: String) {
    sqlx::raw_sql(AssertSqlSafe(statements))
        .execute(connection)
        .await
        .unwrap();
}
fn scope(environment: impl std::fmt::Display) -> Scope {
    Scope {
        environment: format!("schema-{environment}"),
        ..registry_scope()
    }
}
/// Installs new content in `store` and publishes it for `scope`.
async fn publish_version(config: &Config, store: &Path, version: u32, scope: Scope) -> Receipt {
    install(store, version);
    publish(config, store, scope).await.unwrap()
}
fn install(store: &Path, version: u32) {
    let table = format!("[{version}]");
    let tables = [("MasterAlpha", table.as_bytes())];
    install_plain_master(store, &format!("{version}.0.0"), None, &tables);
}
/// All columns, indexes and constraints. The position of a column in its table does not count.
async fn schema(connection: &mut PgConnection) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT format('%s.%s %s%s %s', c.relname, a.attname, format_type(a.atttypid,a.atttypmod),
  CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END, pg_get_expr(d.adbin,d.adrelid))
 FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid
 LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum
 WHERE c.relnamespace='public'::regnamespace AND c.relkind='r' AND a.attnum>0 AND NOT a.attisdropped
UNION ALL SELECT indexdef FROM pg_indexes WHERE schemaname='public'
UNION ALL SELECT format('%s %s %s', conrelid::regclass, conname, pg_get_constraintdef(oid))
 FROM pg_constraint WHERE connamespace='public'::regnamespace
ORDER BY 1",
    )
    .fetch_all(connection)
    .await
    .unwrap()
}

/// The tables as 1.2 created them.
const RELEASE_1_2: &str = "
CREATE TABLE public.sirius_master_snapshots (
 scope TEXT NOT NULL, content_hash TEXT NOT NULL, manifest BYTEA NOT NULL,
 touched BIGINT NOT NULL, PRIMARY KEY(scope, content_hash));
CREATE TABLE public.sirius_master_documents (
 scope TEXT NOT NULL, content_hash TEXT NOT NULL, name TEXT NOT NULL,
 sha256 TEXT NOT NULL, bytes BYTEA NOT NULL, document JSONB NOT NULL,
 PRIMARY KEY(scope, content_hash, name), FOREIGN KEY(scope, content_hash)
 REFERENCES public.sirius_master_snapshots(scope, content_hash) ON DELETE CASCADE);
CREATE INDEX sirius_master_documents_json ON public.sirius_master_documents USING GIN(document);
CREATE TABLE public.sirius_master_history (
 id BIGSERIAL PRIMARY KEY, scope TEXT NOT NULL, content_hash TEXT NOT NULL,
 published_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX sirius_master_history_scope ON public.sirius_master_history(scope,id DESC);
CREATE TABLE public.sirius_master_current (
 scope TEXT PRIMARY KEY, content_hash TEXT NOT NULL,
 FOREIGN KEY(scope, content_hash) REFERENCES public.sirius_master_snapshots(scope, content_hash));
";

/// Two services start at the same time on an empty database and on one of 1.2.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_tables_are_the_same_from_every_start() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    with_empty_database(|config| async move {
        let (_root, _, store, _) = registry_fixture();
        let mut connection = connect(&config).await;
        install(&store, 1);
        let mut results = Vec::new();
        for start in ["", RELEASE_1_2] {
            execute(&mut connection, start.into()).await;
            let (a, b) = tokio::join!(
                publish(&config, &store, scope("start")),
                publish(&config, &store, scope("start"))
            );
            let changed = [a.unwrap().changed, b.unwrap().changed];
            assert_eq!(changed.iter().filter(|changed| **changed).count(), 1);
            let first = schema(&mut connection).await;
            publish_version(&config, &store, 2, scope("start")).await;
            assert_eq!(schema(&mut connection).await, first);
            results.push(first);
            let drop = "DROP TABLE public.sirius_master_snapshots, public.sirius_master_documents,
 public.sirius_master_history, public.sirius_master_current";
            execute(&mut connection, drop.into()).await;
            assert!(schema(&mut connection).await.is_empty());
            install(&store, 1);
        }
        assert!(results[0]
            .iter()
            .any(|line| line.contains("total_size bigint")));
        assert_eq!(results[0], results[1]);
    })
    .await;
}

/// Whatever is missing is created, one thing at a time.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_missing_tables_columns_and_indexes_are_created() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    with_empty_database(|config| async move {
        let (_root, _, store, _) = registry_fixture();
        let mut connection = connect(&config).await;
        publish_version(&config, &store, 1, scope("first")).await;
        let complete = schema(&mut connection).await;
        let losses = [
            "DROP INDEX public.sirius_master_documents_json",
            "DROP INDEX public.sirius_master_history_scope",
            "ALTER TABLE public.sirius_master_history DROP COLUMN version",
            "ALTER TABLE public.sirius_master_history DROP COLUMN resource_version",
            "ALTER TABLE public.sirius_master_history DROP COLUMN file_count",
            "ALTER TABLE public.sirius_master_history DROP COLUMN total_size",
            "DROP TABLE public.sirius_master_history",
            "DROP TABLE public.sirius_master_current",
            "DROP TABLE public.sirius_master_documents",
            "DROP TABLE public.sirius_master_snapshots, public.sirius_master_documents, public.sirius_master_current",
        ];
        for (number, loss) in losses.into_iter().enumerate() {
            execute(&mut connection, loss.into()).await;
            assert_ne!(schema(&mut connection).await, complete, "{loss}");
            // Of its own scope, because the other ones may have lost their content.
            let receipt = publish(&config, &store, scope(number)).await.unwrap();
            assert!(receipt.changed, "{loss}");
            assert_eq!(schema(&mut connection).await, complete, "{loss}");
        }
    })
    .await;
}

/// The database refuses every statement that defines something, and another session holds the
/// strongest lock on each table that still lets rows be written.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn master_database_steady_state_publication_defines_and_locks_no_table() {
    let _database_guard = POSTGRES_TEST_LOCK.lock().await;
    with_empty_database(|config| async move {
        let config = Config {
            timeout_seconds: 5,
            ..config
        };
        let (_root, _, store, _) = registry_fixture();
        let mut connection = connect(&config).await;
        publish_version(&config, &store, 1, scope("steady")).await;
        execute(
            &mut connection,
            "DROP INDEX public.sirius_master_history_scope;
CREATE FUNCTION public.refuse() RETURNS event_trigger LANGUAGE plpgsql
 AS 'BEGIN RAISE EXCEPTION ''no definitions''; END';
CREATE EVENT TRIGGER refuse ON ddl_command_start EXECUTE FUNCTION public.refuse();"
                .into(),
        )
        .await;
        // The trigger works: without the index the statements run and are refused.
        install(&store, 2);
        assert!(matches!(
            publish(&config, &store, scope("steady")).await,
            Err(Error::Database)
        ));
        execute(
            &mut connection,
            "ALTER EVENT TRIGGER refuse DISABLE;
CREATE INDEX sirius_master_history_scope ON public.sirius_master_history(scope,id DESC);
ALTER EVENT TRIGGER refuse ENABLE;"
                .into(),
        )
        .await;
        let mut vacuum = connection.begin().await.unwrap();
        sqlx::query(
            "LOCK TABLE public.sirius_master_snapshots, public.sirius_master_documents,
 public.sirius_master_history, public.sirius_master_current IN SHARE UPDATE EXCLUSIVE MODE",
        )
        .execute(&mut *vacuum)
        .await
        .unwrap();
        // New content, content that is there and more than `keep_snapshots` has room for.
        for version in 2..=4 {
            let receipt = publish_version(&config, &store, version, scope("steady")).await;
            assert!(receipt.changed);
            let repeated = publish(&config, &store, scope("steady")).await;
            assert!(!repeated.unwrap().changed);
        }
        vacuum.rollback().await.unwrap();
    })
    .await;
}
