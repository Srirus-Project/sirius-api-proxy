//! What an answer contains although the bundle does not define it: the fields and enum numbers of a
//! newer client. The JSON has no such field and shows no name for such a number, so nobody would
//! hear of them otherwise.
use prost::encoding::WireType;
use prost_reflect::{DynamicMessage, Kind, ReflectMessage, Value};
use serde::Serialize;
use std::collections::BTreeSet;

/// One of them. Names and numbers only, because every value may be data of a player.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Unknown {
    /// A field that the message `definition` does not have.
    Field {
        definition: String,
        number: u32,
        wire_type: &'static str,
    },
    /// A number to which the enum `definition` gives no name.
    EnumValue { definition: String, number: i32 },
}

/// Different ones in a fixed order, at most [`Self::LIMIT`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Unknowns(BTreeSet<Unknown>);
impl Unknowns {
    /// Neighbouring versions differ in far less. A broken answer must not fill the memory.
    const LIMIT: usize = 64;

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Takes over what is not here yet, as long as there is room, and returns it.
    pub fn add(&mut self, found: Self) -> Vec<Unknown> {
        let room = Self::LIMIT - self.0.len();
        let new = found.0.difference(&self.0).take(room).cloned();
        let new: Vec<_> = new.collect();
        self.0.extend(new.iter().cloned());
        new
    }
    /// Those of a whole message.
    pub(crate) fn of(message: &DynamicMessage) -> Self {
        let mut found = Self::default();
        found.message(message);
        found
    }
    fn insert(&mut self, unknown: Unknown) {
        if self.0.len() < Self::LIMIT {
            self.0.insert(unknown);
        }
    }
    /// The decoder has limited how deeply messages are nested.
    fn message(&mut self, message: &DynamicMessage) {
        for field in message.unknown_fields() {
            self.insert(Unknown::Field {
                definition: message.descriptor().full_name().to_owned(),
                number: field.number(),
                wire_type: match field.wire_type() {
                    WireType::Varint => "varint",
                    WireType::SixtyFourBit => "fixed64",
                    WireType::LengthDelimited => "length_delimited",
                    WireType::StartGroup | WireType::EndGroup => "group",
                    WireType::ThirtyTwoBit => "fixed32",
                },
            });
        }
        for (field, value) in message.fields() {
            self.value(&field.kind(), value);
        }
    }
    /// `kind` is what the bundle says about the value, or about each one of a list or map.
    fn value(&mut self, kind: &Kind, value: &Value) {
        match (value, kind) {
            (Value::Message(message), _) => self.message(message),
            (Value::EnumNumber(number), Kind::Enum(names))
                if names.get_value(*number).is_none() =>
            {
                self.insert(Unknown::EnumValue {
                    definition: names.full_name().to_owned(),
                    number: *number,
                });
            }
            (Value::List(values), _) => {
                for value in values {
                    self.value(kind, value);
                }
            }
            (Value::Map(values), Kind::Message(entry)) => {
                let kind = entry.map_entry_value_field().kind();
                for value in values.values() {
                    self.value(&kind, value);
                }
            }
            _ => {}
        }
    }
}
