//! The Master routes of the API and of the standalone registry over the same store.
//!
//! The two services answer the same consumers but differ in details that must stay as they are.
//! Each test covers one difference and compares with recorded answers. What needs a database
//! with content is in `master_postgres`.

use crate::{
    assembly::fixtures::{client, prepare_registry_with, region_with_gate, service_routes},
    config::fixtures::{config, master_database_config, standalone_registry_config},
};
use serde_json::{json, Map, Value};
use sirius_http::error::json_client_errors;
use sirius_master::{admission::Gate, fixtures::contract_scope};
use sirius_master_pipeline::database_stage;
use sirius_testkit::{
    contracts::{assert_recorded, master_store},
    game_server::{fixture, Fixture},
    http::conditional_get,
};
use std::time::Duration;

const RECORD: &str = "master-routes.json";
/// Newest snapshot of the store, and of it one table and its hash.
const SNAPSHOT: &str = "master-00000000000000000000000000000003";
pub(super) const TABLE_SHA256: &str =
    "95a34a139a987985e1cc6308bb9bbe21651ca5cce1ada72be2cc8c63733a7f4a";
pub(super) const CONTENT_SHA256: &str =
    "9b0439f1dfccb70240da4ce81127b475d09dc1480cc38ce74160c2d89488a905";
pub(super) const OTHER_SHA256: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// One set of Master routes behind its read token.
pub(super) struct Routes {
    pub(super) name: &'static str,
    app: axum::Router,
    token: &'static str,
    prefix: &'static str,
    gate: Gate,
}
impl Routes {
    /// Status, headers and body. A tag must be the hash of the body, so recording it pins the
    /// exact bytes as well.
    pub(super) async fn answer(&self, path: &str) -> Value {
        let path = format!("{}{path}", self.prefix);
        let (status, headers, body) = conditional_get(&self.app, &path, self.token, None).await;
        let body: Value = serde_json::from_slice(&body).map_or_else(
            |_| json!(String::from_utf8(body.clone()).unwrap()),
            |value: Value| {
                if let Some(etag) = headers.get("etag") {
                    let digest = sirius_core::digest::digest(&body);
                    assert_eq!(etag.to_str().unwrap(), format!("\"{digest}\""), "{path}");
                }
                value
            },
        );
        if status != 200 {
            return json!({"status": status, "code": body["code"]});
        }
        let mut answer = Map::from_iter([("status".into(), status.into()), ("body".into(), body)]);
        for name in ["cache-control", "content-type", "etag", "x-master-version"] {
            if let Some(value) = headers.get(name) {
                answer.insert(name.into(), value.to_str().unwrap().into());
            }
        }
        answer.into()
    }
    pub(super) async fn answers<P: AsRef<str>>(&self, paths: &[P]) -> Value {
        let mut answers = Map::new();
        for path in paths {
            answers.insert(path.as_ref().into(), self.answer(path.as_ref()).await);
        }
        answers.into()
    }
    /// The answers with a free table gate and with every permit taken. Only a request that
    /// waits for admission changes its answer.
    async fn admission<P: AsRef<str>>(&self, paths: &[P]) -> Value {
        let free = self.answers(paths).await;
        let _held = self.gate.admit().await.unwrap();
        let busy = self.answers(paths).await;
        json!({"free": free, "busy": busy})
    }
}

/// The four sets of routes. The API serves files and database side by side.
pub(super) struct Services {
    pub(super) api_files: Routes,
    pub(super) api_database: Routes,
    pub(super) registry_files: Routes,
    pub(super) registry_postgres: Routes,
    _store: tempfile::TempDir,
    _game: Fixture,
}
pub(super) async fn services(connection: sirius_master_db::Config) -> Services {
    let store = master_store();
    let game = fixture(vec![]).await;
    let gate = || Gate::new(1, Duration::from_millis(20));

    let mut cfg = config();
    cfg.environment = contract_scope().environment;
    cfg.master_directory = Some(store.path().to_owned());
    cfg.master_database = Some(database_stage::Config {
        connection: connection.clone(),
        interval_seconds: 3600,
    });
    let api_gate = gate();
    let proxy = region_with_gate(&cfg, client(&game, cfg.clone()), api_gate.clone());
    let app = json_client_errors(service_routes(&proxy));
    let api = |name, prefix| Routes {
        name,
        app: app.clone(),
        token: "api",
        prefix,
        gate: api_gate.clone(),
    };
    let registry = |name, backend| {
        let mut cfg = standalone_registry_config(store.path().to_owned());
        cfg.scope = contract_scope();
        cfg.backend = backend;
        let gate = gate();
        let prepared = prepare_registry_with(&cfg, gate.clone());
        Routes {
            name,
            app: json_client_errors(prepared.router),
            token: "owner-read",
            prefix: "/api/v1/master-data",
            gate,
        }
    };
    Services {
        api_files: api("api_files", "/api/v1/master-data"),
        api_database: api("api_database", "/api/v1/master-data/database"),
        registry_files: registry(
            "registry_files",
            sirius_registry::Backend::Files {
                directory: store.path().to_owned(),
            },
        ),
        registry_postgres: registry(
            "registry_postgres",
            sirius_registry::Backend::Postgres { connection },
        ),
        _store: store,
        _game: game,
    }
}
/// A database that nothing listens for: a request that reaches it answers 503.
pub(super) fn unreachable_database() -> sirius_master_db::Config {
    let mut connection = master_database_config();
    connection.port = 1;
    connection.timeout_seconds = 1;
    connection.password_env = format!("SIRIUS_CONTRACT_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&connection.password_env, "synthetic");
    connection
}

fn snapshot_table_paths(snapshot: &str, hash: &str) -> [String; 3] {
    [
        format!("/snapshots/other-1/tables/MasterSkill/{hash}"),
        format!("/snapshots/{snapshot}/tables/Master.Skill/{hash}"),
        format!("/snapshots/{snapshot}/tables/MasterSkill/ABC"),
    ]
}

/// The API file routes admit first and answer 404; the others answer 400 without queueing.
#[tokio::test]
async fn malformed_table_paths_keep_their_answer_and_their_place_before_admission() {
    let s = services(unreachable_database()).await;
    let virtual_snapshot = format!("master-{CONTENT_SHA256}");
    let mut row = Map::new();
    for (routes, paths) in [
        (
            &s.api_files,
            snapshot_table_paths(SNAPSHOT, TABLE_SHA256).to_vec(),
        ),
        (
            &s.api_database,
            vec![
                "/by-hash/ABC/tables/MasterSkill".to_owned(),
                format!("/by-hash/{CONTENT_SHA256}/tables/Master.Skill"),
            ],
        ),
        (
            &s.registry_files,
            snapshot_table_paths(SNAPSHOT, TABLE_SHA256).to_vec(),
        ),
        (
            &s.registry_postgres,
            snapshot_table_paths(&virtual_snapshot, TABLE_SHA256).to_vec(),
        ),
    ] {
        row.insert(routes.name.into(), routes.admission(&paths).await);
    }
    assert_recorded(RECORD, "malformed_table_path", &row.into());
}

/// `master-1` is a valid name of a directory, but not of a snapshot in the database.
#[tokio::test]
async fn malformed_snapshot_names_in_manifest_paths_keep_their_answer() {
    let s = services(unreachable_database()).await;
    let paths = [
        "/snapshots/other-1/manifest",
        "/snapshots/master-1/manifest",
    ];
    let mut row = Map::new();
    for routes in [
        &s.api_files,
        &s.api_database,
        &s.registry_files,
        &s.registry_postgres,
    ] {
        row.insert(routes.name.into(), routes.answers(&paths).await);
    }
    assert_recorded(RECORD, "malformed_manifest_path", &row.into());
}

/// The path of the API database route names no table hash.
#[tokio::test]
async fn table_hash_mismatch_keeps_its_answer_on_the_file_routes() {
    let s = services(unreachable_database()).await;
    let path = format!("/snapshots/{SNAPSHOT}/tables/MasterSkill/{OTHER_SHA256}");
    let mut row = Map::new();
    for routes in [&s.api_files, &s.registry_files] {
        row.insert(routes.name.into(), routes.answers(&[&path]).await);
    }
    assert_recorded(RECORD, "table_hash_mismatch", &row.into());
}

/// Bare on the API, wrapped with the name of the backend on the registry.
#[tokio::test]
async fn file_history_keeps_its_envelope() {
    let s = services(unreachable_database()).await;
    let mut row = Map::new();
    for routes in [&s.api_files, &s.registry_files] {
        row.insert(
            routes.name.into(),
            routes.answers(&["/history", "/history?limit=1"]).await,
        );
    }
    assert_recorded(RECORD, "history", &row.into());
}

/// Rejections come before any read, so the database routes need no database here.
#[tokio::test]
async fn history_page_bounds_and_cursors_keep_their_limits() {
    let s = services(unreachable_database()).await;
    let snapshot_cursor = format!("/history?before={SNAPSHOT}");
    let rejected = [
        "/history?limit=0",
        "/history?limit=101",
        "/history?limit=201",
        "/history?before=0",
        "/history?before=-1",
        "/history?before=other-1",
        "/history?after=1",
    ];
    let mut row = Map::new();
    for (routes, paths) in [
        (
            &s.api_files,
            vec!["/history?before=1", "/history?limit=100", &snapshot_cursor],
        ),
        (&s.api_database, vec![snapshot_cursor.as_str()]),
        (
            &s.registry_files,
            vec!["/history?before=1", "/history?limit=100", &snapshot_cursor],
        ),
        (&s.registry_postgres, vec![snapshot_cursor.as_str()]),
    ] {
        let mut statuses = Map::new();
        for path in rejected.into_iter().chain(paths) {
            // A database route that accepts the page then fails on the missing database.
            statuses.insert(path.into(), routes.answer(path).await["status"].take());
        }
        row.insert(routes.name.into(), statuses.into());
    }
    assert_recorded(RECORD, "history_bounds", &row.into());
}

/// Both services serve the same documents from a directory, with the names on disk.
#[tokio::test]
async fn file_documents_keep_their_bodies_and_headers() {
    let s = services(unreachable_database()).await;
    let paths = [
        "/manifest".to_owned(),
        "/snapshots/master-00000000000000000000000000000001/manifest".to_owned(),
        format!("/by-hash/{CONTENT_SHA256}/manifest"),
        format!("/snapshots/{SNAPSHOT}/tables/MasterSkill/{TABLE_SHA256}"),
    ];
    let api = s.api_files.answers(&paths).await;
    assert_eq!(api, s.registry_files.answers(&paths).await);
    assert_recorded(RECORD, "file_documents", &api);
    let current = s.api_files.answers(&["", "/tables/MasterSkill"]).await;
    assert_recorded(RECORD, "api_current_documents", &current);
}

/// The only public route that names the service.
#[tokio::test]
async fn health_names_the_service() {
    let s = services(unreachable_database()).await;
    let mut row = Map::new();
    for routes in [&s.api_files, &s.registry_files, &s.registry_postgres] {
        let (status, _, body) = conditional_get(&routes.app, "/health", "", None).await;
        let body: Value = serde_json::from_slice(&body).unwrap();
        row.insert(
            routes.name.into(),
            json!({"status": status, "service": body["service"]}),
        );
    }
    assert_recorded(RECORD, "health", &row.into());
}
