//! Messages and the protocol bundles they come from.

use crate::{files::copy_tree, paths::protocol_directory};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// The JP messages of the recorded descriptors, which stay as they are when the bundle changes.
pub fn pool() -> DescriptorPool {
    DescriptorPool::decode(
        include_bytes!("../../../tests/fixtures/proxy-descriptors.pb").as_slice(),
    )
    .unwrap()
}

/// The JP message `name` with the fields of `value`.
pub fn message(name: &str, value: Value) -> Vec<u8> {
    DynamicMessage::deserialize(pool().get_message_by_name(name).unwrap(), value)
        .unwrap()
        .encode_to_vec()
}

/// The messages of the Global bundle.
pub fn global_pool() -> &'static DescriptorPool {
    static POOL: OnceLock<DescriptorPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let root = protocol_directory("global").join("proto");
        let mut files = Vec::new();
        proto_files(&root, &mut files);
        let compiled = protox::compile(files, [root]).unwrap();
        DescriptorPool::from_file_descriptor_set(compiled).unwrap()
    })
}

fn proto_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            proto_files(&path, files);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "proto")
        {
            files.push(path);
        }
    }
}

/// A copy of the JP bundle that a test may change.
pub fn copy_protocol_bundle() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let bundle = protocol_directory("jp");
    copy_tree(&bundle.join("proto"), &temp.path().join("proto"));
    std::fs::copy(bundle.join("bundle.json"), temp.path().join("bundle.json")).unwrap();
    temp
}

pub fn edit_version_proto(bundle: &Path, old: &str, new: &str) {
    let file = bundle.join("proto/app/masterdata/masterdata_service.proto");
    let source = std::fs::read_to_string(&file).unwrap();
    assert!(source.contains(old));
    std::fs::write(file, source.replace(old, new)).unwrap();
}

/// Exercises every exposed response tree, including optional presence, enum names /
/// unknown enum numbers, repeated messages and 64-bit values beyond JS precision.
pub fn populated_proto(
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
