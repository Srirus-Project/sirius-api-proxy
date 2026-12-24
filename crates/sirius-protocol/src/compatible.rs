//! Whether a new bundle can replace the one of a running client.
use crate::contract::method;
use prost::Message;
use prost_reflect::{Cardinality, DescriptorPool, Kind};
use sirius_core::{error::AppError, family::Family, rpc};
use std::collections::HashSet;

fn invalid<T>() -> Result<T, AppError> {
    Err(AppError::ProtocolDefinition)
}
/// Conservative additive compatibility for every type reachable from exposed RPCs.
/// Business routes and auth policy remain Rust code, never inferred from a new service.
pub fn compatible(old: &DescriptorPool, new: &DescriptorPool) -> Result<(), AppError> {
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
        if a.input().full_name() != b.input().full_name()
            || a.output().full_name() != b.output().full_name()
            || a.options().encode_to_vec() != b.options().encode_to_vec()
            || b.is_client_streaming()
            || b.is_server_streaming()
        {
            return invalid();
        }
        pending.extend([a.input(), a.output()]);
    }
    while let Some(a) = pending.pop() {
        if !visited.insert(a.full_name().to_owned()) {
            continue;
        }
        let b = new
            .get_message_by_name(a.full_name())
            .ok_or(AppError::ProtocolDefinition)?;
        if a.is_map_entry() != b.is_map_entry() {
            return invalid();
        }
        for added in b.fields() {
            if added.cardinality() == Cardinality::Required && a.get_field(added.number()).is_none()
            {
                return invalid();
            }
        }
        for x in a.fields() {
            let y = b
                .get_field(x.number())
                .ok_or(AppError::ProtocolDefinition)?;
            if x.name() != y.name()
                || x.json_name() != y.json_name()
                || x.cardinality() != y.cardinality()
                || x.is_map() != y.is_map()
                || x.is_packed() != y.is_packed()
                || x.supports_presence() != y.supports_presence()
                || x.field_descriptor_proto().proto3_optional()
                    != y.field_descriptor_proto().proto3_optional()
                || x.containing_oneof().map(|o| o.name().to_owned())
                    != y.containing_oneof().map(|o| o.name().to_owned())
                || x.field_descriptor_proto().default_value
                    != y.field_descriptor_proto().default_value
            {
                return invalid();
            }
            match (x.kind(), y.kind()) {
                (Kind::Message(m), Kind::Message(n)) if m.full_name() == n.full_name() => {
                    pending.push(m)
                }
                (Kind::Enum(m), Kind::Enum(n)) if m.full_name() == n.full_name() => {
                    if m.default_value().number() != n.default_value().number()
                        || m.default_value().name() != n.default_value().name()
                    {
                        return invalid();
                    }
                    for value in m.values() {
                        if n.get_value_by_name(value.name())
                            .is_none_or(|v| v.number() != value.number())
                            || n.get_value(value.number()).map(|v| v.name().to_owned())
                                != m.get_value(value.number()).map(|v| v.name().to_owned())
                        {
                            return invalid();
                        }
                    }
                }
                (m, n) if m == n => {}
                _ => return invalid(),
            }
        }
    }
    Ok(())
}
