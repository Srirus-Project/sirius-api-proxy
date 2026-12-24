//! Which fields of an event and of the spans around it are written, and how. Every other field is left
//! out, whatever a call site or a macro adds.
use serde::Serialize;
use std::{collections::BTreeMap, fmt};
use tracing::field::{Field, Visit};

#[derive(Clone, Serialize)]
#[serde(untagged)]
enum Value {
    Text(String),
    Signed(i64),
    Unsigned(u64),
    Boolean(bool),
}
/// The permitted fields of one event or span in the order of their names. A name that is recorded again
/// gets the later value.
#[derive(Default, Serialize)]
#[serde(transparent)]
pub(crate) struct Fields(BTreeMap<String, Value>);
impl Fields {
    pub(crate) fn extend(&mut self, other: &Self) {
        let others = other.0.iter();
        self.0
            .extend(others.map(|(name, value)| (name.clone(), value.clone())));
    }
}
/// The fields that may be written. A call site that uses another name loses it without a word, so
/// `tests/log_fields.rs` compares this list with every event and span of the program.
pub const FIELDS: &[&str] = &[
    "account",
    "attempt",
    "bytes",
    "cache_hits",
    "completed",
    "cooldown_ms",
    "definition",
    "error_code",
    "event",
    "failed",
    "failover",
    "job_id",
    "listen",
    "message",
    "new_player",
    "node",
    "number",
    "operation",
    "profile",
    "region",
    "request_id",
    "route",
    "sdk_code",
    "setting",
    "stage",
    "status",
    "target",
    "total",
    "wire_type",
    "worker",
];
fn permitted(name: &str) -> bool {
    FIELDS.contains(&name)
}
fn bounded(value: &str) -> String {
    let mut end = value.len().min(1024);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}
impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if permitted(field.name()) {
            self.0.insert(
                field.name().into(),
                Value::Text(bounded(&format!("{value:?}"))),
            );
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if permitted(field.name()) {
            self.0
                .insert(field.name().into(), Value::Text(bounded(value)));
        }
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        if permitted(field.name()) {
            self.0.insert(field.name().into(), Value::Unsigned(value));
        }
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        if permitted(field.name()) {
            self.0.insert(field.name().into(), Value::Signed(value));
        }
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        if permitted(field.name()) {
            self.0.insert(field.name().into(), Value::Boolean(value));
        }
    }
}
