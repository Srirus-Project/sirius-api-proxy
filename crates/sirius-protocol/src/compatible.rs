//! Whether a new bundle can replace the one of a running client.
use crate::{
    contract::{method, place},
    error::ProtocolError,
};
use prost::Message;
use prost_reflect::{
    Cardinality, DescriptorPool, EnumDescriptor, FieldDescriptor, Kind, MethodDescriptor,
};
use sirius_core::{family::Family, rpc};
use std::collections::HashSet;

fn incompatible<T>(place: impl Into<String>) -> Result<T, ProtocolError> {
    Err(ProtocolError::Incompatible(place.into()))
}
/// Conservative additive compatibility for every type reachable from exposed RPCs.
/// Business routes and auth policy remain Rust code, never inferred from a new service.
pub fn compatible(old: &DescriptorPool, new: &DescriptorPool) -> Result<(), ProtocolError> {
    let family = if method(old, rpc::SERVER_LIST).is_ok() {
        Family::Global
    } else {
        Family::Jp
    };
    let mut pending = Vec::new();
    let mut visited = HashSet::new();
    for route in rpc::contract_for_family(family) {
        let a = method(old, route)?;
        let b = method(new, route)?;
        if !same_call(&a, &b) {
            return incompatible(*route);
        }
        pending.extend([a.input(), a.output()]);
    }
    while let Some(a) = pending.pop() {
        if !visited.insert(a.full_name().to_owned()) {
            continue;
        }
        let Some(b) = new.get_message_by_name(a.full_name()) else {
            return incompatible(a.full_name());
        };
        if a.is_map_entry() != b.is_map_entry() {
            return incompatible(a.full_name());
        }
        for added in b.fields() {
            if added.cardinality() == Cardinality::Required && a.get_field(added.number()).is_none()
            {
                return incompatible(place(&b, added.json_name()));
            }
        }
        for x in a.fields() {
            let y = b.get_field(x.number());
            if !y.is_some_and(|y| same_field(&x, &y)) {
                return incompatible(place(&a, x.json_name()));
            }
            if let Kind::Message(m) = x.kind() {
                pending.push(m);
            }
        }
    }
    Ok(())
}
fn same_call(a: &MethodDescriptor, b: &MethodDescriptor) -> bool {
    a.input().full_name() == b.input().full_name()
        && a.output().full_name() == b.output().full_name()
        && a.options().encode_to_vec() == b.options().encode_to_vec()
        && !b.is_client_streaming()
        && !b.is_server_streaming()
}
/// Everything but the content of a message type, which is compared on its own.
fn same_field(x: &FieldDescriptor, y: &FieldDescriptor) -> bool {
    let oneof = |f: &FieldDescriptor| f.containing_oneof().map(|o| o.name().to_owned());
    let (p, q) = (x.field_descriptor_proto(), y.field_descriptor_proto());
    x.name() == y.name()
        && x.json_name() == y.json_name()
        && x.cardinality() == y.cardinality()
        && x.is_map() == y.is_map()
        && x.is_packed() == y.is_packed()
        && x.supports_presence() == y.supports_presence()
        && p.proto3_optional() == q.proto3_optional()
        && oneof(x) == oneof(y)
        && p.default_value == q.default_value
        && match (x.kind(), y.kind()) {
            (Kind::Message(m), Kind::Message(n)) => m.full_name() == n.full_name(),
            (Kind::Enum(m), Kind::Enum(n)) => m.full_name() == n.full_name() && same_values(&m, &n),
            (m, n) => m == n,
        }
}
/// `n` keeps the default and every name and number of `m`.
fn same_values(m: &EnumDescriptor, n: &EnumDescriptor) -> bool {
    let name = |e: &EnumDescriptor, number| e.get_value(number).map(|v| v.name().to_owned());
    m.default_value().number() == n.default_value().number()
        && m.default_value().name() == n.default_value().name()
        && m.values().all(|value| {
            n.get_value_by_name(value.name())
                .is_some_and(|v| v.number() == value.number())
                && name(n, value.number()) == name(m, value.number())
        })
}
