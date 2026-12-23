//! Which fields of an event are written, and how. Every other field is left out, whatever a call site
//! or a macro adds.
use serde::Serialize;
use std::{collections::BTreeMap, fmt};
use tracing::field::{Field, Visit};

#[derive(Serialize)]
#[serde(untagged)]
enum Value {
    Text(String),
    Signed(i64),
    Unsigned(u64),
    Boolean(bool),
}
/// The permitted fields of one event in the order of their names.
#[derive(Default, Serialize)]
#[serde(transparent)]
pub(crate) struct Fields(BTreeMap<String, Value>);
fn permitted(name: &str) -> bool {
    matches!(
        name,
        "message"
            | "event"
            | "stage"
            | "region"
            | "job_id"
            | "status"
            | "error_code"
            | "completed"
            | "failed"
            | "total"
            | "bytes"
            | "cache_hits"
            | "listen"
            | "operation"
            | "attempt"
            | "profile"
            | "target"
            | "node"
            | "sdk_code"
            | "cooldown_ms"
            | "failover"
    )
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
