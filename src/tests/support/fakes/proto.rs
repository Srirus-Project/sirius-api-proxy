//! Messages with every field set.

use serde_json::{json, Value};

// Exercise every exposed response tree, including optional presence, enum names /
// unknown enum numbers, repeated messages and 64-bit values beyond JS precision.
pub(crate) fn populated_proto(
    desc: prost_reflect::MessageDescriptor,
    depth: usize,
    unknown: bool,
) -> Value {
    use prost_reflect::Kind;
    let mut object = serde_json::Map::new();
    if depth == 0 {
        return Value::Object(object);
    }
    for field in desc.fields() {
        assert!(
            !field.is_map(),
            "add map fixture when the exposed schema gains maps"
        );
        let value = match field.kind() {
            Kind::Message(child) => populated_proto(child, depth - 1, unknown),
            Kind::Enum(e) => {
                if unknown {
                    json!(123456)
                } else {
                    json!(e.values().last().unwrap().name())
                }
            }
            Kind::Bool => json!(true),
            Kind::String => json!("fixture 中文"),
            Kind::Bytes => json!("AAH+/w=="),
            Kind::Double | Kind::Float => json!(1.5),
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => json!("-9007199254740993"),
            Kind::Uint64 | Kind::Fixed64 => json!("18446744073709551615"),
            _ => json!(123),
        };
        object.insert(
            field.json_name().into(),
            if field.is_list() {
                json!([value])
            } else {
                value
            },
        );
    }
    Value::Object(object)
}
