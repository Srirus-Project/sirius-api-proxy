//! JSON checks that keep nothing of the document.
use serde::{
    de::{Deserializer, MapAccess, SeqAccess, Visitor},
    Deserialize,
};
use std::fmt;

/// Walks one JSON value through `deserialize_any` and keeps nothing. Unlike `IgnoredAny`,
/// which skips strings and numbers by scanning them, it runs the same checks as parsing into
/// `Value`: the recursion limit, UTF-8 and escapes in strings and keys, and number range.
/// Duplicate keys stay accepted, as with `Value`.
struct JsonShape;
impl<'de> Deserialize<'de> for JsonShape {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(JsonShape)
    }
}
impl<'de> Visitor<'de> for JsonShape {
    type Value = JsonShape;
    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<JsonShape>()?.is_some() {}
        Ok(self)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        while map.next_key::<JsonShape>()?.is_some() {
            map.next_value::<JsonShape>()?;
        }
        Ok(self)
    }
}
/// Accepts and rejects exactly what `serde_json::from_slice::<Value>` does (trailing bytes
/// included) without building the document. Callers map the error; it is never logged.
pub fn validate_json(bytes: &[u8]) -> Result<(), serde_json::Error> {
    serde_json::from_slice::<JsonShape>(bytes).map(|_| ())
}
