//! Which keys a configuration accepts, which ones a document names and what a missing key means.
//!
//! The accepted keys are taken from the refusal of an unknown key, so a new key that the
//! documents do not name fails here without a list to maintain.

use serde_json::{Map, Value};
use sirius_testkit::contracts::recorded;
use std::collections::{BTreeMap, BTreeSet};

const PROBE: &str = "contract_probe";
/// The keys that select the variant of a section.
const TAGS: [&str; 3] = ["type", "backend", "kind"];
/// Its keys are CDN roots.
const DATA: &str = "cdn_credential_env";
pub(super) const REQUIRED: &str = "<required>";

/// One YAML document and the way this build reads it.
pub(super) struct Document {
    /// The name of its keys in the recorded defaults.
    pub(super) section: &'static str,
    /// The document itself, before a configuration type has seen it.
    pub(super) value: Value,
    /// Parses a document and names what every field holds.
    pub(super) read: fn(Value) -> Result<Value, String>,
}
/// The documents of a file, in the text of the file.
pub(in crate::config::tests) fn documents(file: &str) -> Vec<String> {
    recorded(file).split("\n---\n").map(str::to_owned).collect()
}

struct Mapping<'a> {
    section: &'static str,
    path: String,
    pointer: String,
    fields: &'a Map<String, Value>,
}
impl Mapping<'_> {
    fn path_of(&self, key: &str) -> String {
        match self.path.as_str() {
            "" => key.to_owned(),
            path => format!("{path}.{key}"),
        }
    }
    fn tag(&self) -> Option<(&'static str, &str)> {
        TAGS.iter()
            .find_map(|tag| Some((*tag, self.fields.get(*tag)?.as_str()?)))
    }
}

impl Document {
    fn mappings(&self) -> Vec<Mapping<'_>> {
        let mut found = Vec::new();
        walk(
            &self.value,
            self.section,
            String::new(),
            String::new(),
            &mut found,
        );
        found
    }
    /// The answer to the document with one mapping changed.
    fn read_with(
        &self,
        mapping: &Mapping<'_>,
        change: impl FnOnce(&mut Map<String, Value>),
    ) -> Result<Value, String> {
        let mut value = self.value.clone();
        change(
            value
                .pointer_mut(&mapping.pointer)
                .unwrap()
                .as_object_mut()
                .unwrap(),
        );
        (self.read)(value)
    }
}
fn walk<'a>(
    value: &'a Value,
    section: &'static str,
    path: String,
    pointer: String,
    found: &mut Vec<Mapping<'a>>,
) {
    match value {
        Value::Object(regions) if section == "deployment" && path == "regions" => {
            for (name, region) in regions {
                walk(
                    region,
                    "profile",
                    String::new(),
                    format!("{pointer}/{name}"),
                    found,
                );
            }
        }
        Value::Object(fields) if path != DATA => {
            let mapping = Mapping {
                section,
                path,
                pointer,
                fields,
            };
            for (key, value) in fields {
                let pointer = format!("{}/{key}", mapping.pointer);
                walk(value, section, mapping.path_of(key), pointer, found);
            }
            found.push(mapping);
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                walk(
                    item,
                    section,
                    format!("{path}[]"),
                    format!("{pointer}/{index}"),
                    found,
                );
            }
        }
        _ => {}
    }
}
/// The names a refusal offers instead of the probe.
fn offered(refusal: &str) -> BTreeSet<String> {
    let (_, names) = refusal
        .split_once(&format!("`{PROBE}`"))
        .unwrap_or_else(|| panic!("not a refusal of the probe: {refusal}"));
    names
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}
fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

/// Requires that the documents together name every accepted key and every variant. Returns the
/// sections that accept any key.
pub(super) fn assert_every_key_is_named(documents: &[Document]) -> BTreeSet<String> {
    let mut keys = BTreeMap::<_, (BTreeSet<String>, BTreeSet<String>)>::new();
    let mut variants = BTreeMap::<_, (BTreeSet<String>, BTreeSet<String>)>::new();
    let mut open = BTreeSet::new();
    for document in documents {
        for mapping in document.mappings() {
            let variant = mapping.tag().map(|(_, variant)| variant.to_owned());
            let place = (mapping.section, mapping.path.clone(), variant.clone());
            let (accepted, named) = keys.entry(place).or_default();
            named.extend(
                mapping
                    .fields
                    .iter()
                    .filter(|(_, value)| !is_empty(value))
                    .map(|(key, _)| key.clone()),
            );
            match document.read_with(&mapping, |f| drop(f.insert(PROBE.into(), 1.into()))) {
                Err(refusal) => accepted.extend(offered(&refusal)),
                Ok(_) => {
                    open.insert(format!("{} {variant:?}", mapping.path));
                }
            }
            if let Some((tag, variant)) = mapping.tag() {
                accepted.insert(tag.into());
                let refusal = document
                    .read_with(&mapping, |f| drop(f.insert(tag.into(), PROBE.into())))
                    .unwrap_err();
                let kind = mapping.path.rsplit('.').next().unwrap().to_owned();
                let (accepted, named) = variants.entry(kind).or_default();
                accepted.extend(offered(&refusal));
                named.insert(variant.into());
            }
        }
    }
    for (place, (accepted, named)) in &keys {
        assert_eq!(accepted, named, "accepted and named keys of {place:?}");
    }
    for (kind, (accepted, named)) in &variants {
        assert_eq!(accepted, named, "accepted and named variants of {kind:?}");
    }
    open
}

/// What every key means when it is left out, by section and path.
pub(super) fn defaults(documents: &[Document]) -> BTreeMap<&'static str, Map<String, Value>> {
    let mut sections = BTreeMap::<_, Map<String, Value>>::new();
    for document in documents {
        for mapping in document.mappings() {
            for key in mapping.fields.keys() {
                let default = match document.read_with(&mapping, |f| drop(f.remove(key))) {
                    Ok(read) => read
                        .pointer(&format!("{}/{key}", mapping.pointer))
                        .cloned()
                        .unwrap_or_default(),
                    Err(refusal) => {
                        assert!(refusal.contains("missing field"), "{key}: {refusal}");
                        REQUIRED.into()
                    }
                };
                let path = mapping.path_of(key);
                let section = sections.entry(mapping.section).or_default();
                if let Some(previous) = section.insert(path.clone(), default.clone()) {
                    assert_eq!(previous, default, "two defaults of {path}");
                }
            }
        }
    }
    sections
}
/// The keys with a default that no document sets to another value.
pub(super) fn never_changed(documents: &[Document]) -> Vec<String> {
    let defaults = defaults(documents);
    let mut unchanged = BTreeMap::new();
    for document in documents {
        for mapping in document.mappings() {
            for (key, value) in mapping.fields {
                let path = mapping.path_of(key);
                let same = defaults[mapping.section][&path] == *value;
                *unchanged.entry((mapping.section, path)).or_insert(true) &= same;
            }
        }
    }
    unchanged
        .into_iter()
        .filter(|(_, same)| *same)
        .map(|((_, path), _)| path)
        .collect()
}

/// Requires that every value of the document is the value of its field.
#[track_caller]
pub(super) fn assert_read(document: &Value, read: &Value, at: &str) {
    match (document, read) {
        (Value::Object(document), Value::Object(read)) => {
            for (key, value) in document {
                let at = format!("{at}/{key}");
                assert_read(value, read.get(key).unwrap_or(&Value::Null), &at);
            }
        }
        (Value::Array(document), Value::Array(read)) if document.len() == read.len() => {
            for (index, (value, read)) in document.iter().zip(read).enumerate() {
                assert_read(value, read, &format!("{at}/{index}"));
            }
        }
        _ => assert_eq!(document, read, "value of {at}"),
    }
}
