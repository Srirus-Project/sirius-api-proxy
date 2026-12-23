//! What the sections hold that the API and the registry share.

use serde_json::{json, Value};

/// The fields of a structure as a document. It names every field, so a field that is added to
/// the structure has to be added here and to the YAML file. `field = value` replaces a field
/// that cannot be written as it is.
macro_rules! fields {
    (@ $field:ident) => { serde_json::json!($field) };
    (@ $field:ident = $value:expr) => { serde_json::json!($value) };
    ($structure:expr, $type:path { $($field:ident $(= $value:expr)?),* $(,)? }) => {{
        let $type { $($field),* } = $structure;
        let mut document = serde_json::Map::new();
        $(document.insert(stringify!($field).into(), fields!(@ $field $(= $value)?));)*
        serde_json::Value::Object(document)
    }};
}
pub(super) use fields;

pub(super) fn tls(c: &crate::server::TlsConfig) -> Value {
    fields!(
        c,
        crate::server::TlsConfig {
            certificate_file,
            private_key_file,
            handshake_timeout_ms
        }
    )
}
pub(super) fn http_compression(c: &crate::http_compression::Config) -> Value {
    fields!(c, crate::http_compression::Config { enabled })
}
pub(super) fn logging(c: &crate::application_log::Config) -> Value {
    use crate::application_log::Level;
    fields!(c, crate::application_log::Config {
        level = match level {
            Level::Off => "off",
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
            Level::Debug => "debug",
            Level::Trace => "trace",
        },
        format = log_format(format),
        output = log_output(output),
        queue_capacity,
    })
}
pub(super) fn access_log(c: &crate::access_log::Config) -> Value {
    fields!(c, crate::access_log::Config {
        format = log_format(format),
        output = log_output(output),
        queue_capacity,
        trusted_proxies,
        proxy_header,
    })
}
fn log_format(format: &crate::access_log::Format) -> &'static str {
    use crate::access_log::Format;
    match format {
        Format::Json => "json",
        Format::Text => "text",
    }
}
fn log_output(output: &crate::access_log::Output) -> Value {
    use crate::access_log::{Output, Rotation};
    match output {
        Output::Stdout {} => json!({"type": "stdout"}),
        Output::Stderr {} => json!({"type": "stderr"}),
        Output::File {
            path,
            rotation,
            max_files,
        } => json!({
            "type": "file",
            "path": path,
            "rotation": match rotation {
                Rotation::Never => "never",
                Rotation::Hourly => "hourly",
                Rotation::Daily => "daily",
            },
            "max_files": max_files,
        }),
    }
}
pub(super) fn database(c: &crate::master_database::Config) -> Value {
    fields!(
        c,
        crate::master_database::Config {
            host,
            port,
            database,
            username,
            password_env,
            root_certificate,
            plaintext_loopback,
            timeout_seconds,
            read_timeout_seconds,
            keep_snapshots,
            max_read_connections,
        }
    )
}
pub(super) fn master_sync(c: &crate::master_sync::Config) -> Value {
    fields!(
        c,
        crate::master_sync::Config {
            origin,
            token_env,
            regional_paths,
            allow_http,
            interval_seconds,
            timeout_seconds,
            request_timeout_ms,
        }
    )
}
pub(super) fn master_notify(c: &crate::master_notify::Config) -> Value {
    fields!(c, crate::master_notify::Config {
        targets = targets
            .iter()
            .map(|target| fields!(target, crate::master_notify::TargetConfig {
                name, origin, token_env, regional_paths, allow_http,
            }))
            .collect::<Vec<_>>(),
        interval_seconds,
        request_timeout_ms,
    })
}
pub(super) fn retention(c: &crate::master_registry::Retention) -> Value {
    fields!(c, crate::master_registry::Retention { keep_snapshots })
}
