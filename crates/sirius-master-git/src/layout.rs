//! What a publication looks like in Git: its commit message, the names and the formatting of its
//! files. Adoption recognizes publications by the same rules.
use serde::Deserialize;

/// What the subject of every publication commit starts with; region and version follow.
pub(crate) const SUBJECT: &str = "Sirius Master ";
/// Trailer linking a new commit to its scoped content identity. Informational only: written
/// on newly created commits and never read back by Sirius.
pub(crate) const CONTENT_TRAILER: &str = "Sirius-Content-SHA256";
/// The scope, version and content identity beside the tables of the native layout.
pub(crate) const PUBLICATION_FILE: &str = "sirius-publication.json";
/// The versions beside the tables of the indented layout.
pub(crate) const VERSION_FILE: &str = "version.json";

/// Repository tree layout of a publication commit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// Exact plaintext table bytes plus `sirius-publication.json` (1.2.0 layout).
    #[default]
    Native,
    /// Every table re-indented (whitespace only) at the root plus `version.json`.
    IndentedRoot,
}
/// Root `version.json` of the indented layout.
pub fn version_document(data_version: &str, asset_version: &str) -> Vec<u8> {
    format!(
        "{{\n  \"dataVersion\": {},\n  \"assetVersion\": {}\n}}\n",
        serde_json::Value::from(data_version),
        serde_json::Value::from(asset_version)
    )
    .into_bytes()
}
/// Re-indent JSON with two spaces and a trailing newline, changing insignificant whitespace
/// only. Tokens (key order, duplicate keys, number spellings, string escapes) are copied from
/// the original bytes. Input must already be valid JSON; unbalanced input returns `None`.
pub(crate) fn reindent(input: &[u8]) -> Option<Vec<u8>> {
    fn newline(out: &mut Vec<u8>, depth: usize) {
        out.push(b'\n');
        out.resize(out.len() + 2 * depth, b' ');
    }
    let whitespace = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let mut out = Vec::with_capacity(input.len() + input.len() / 2 + 1);
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(&byte) = input.get(i) {
        match byte {
            b if whitespace(b) => i += 1,
            b'"' => {
                let start = i;
                i += 1;
                loop {
                    match *input.get(i)? {
                        b'\\' => i += 2,
                        b'"' => break,
                        _ => i += 1,
                    }
                }
                i += 1;
                out.extend_from_slice(&input[start..i]);
            }
            b'{' | b'[' => {
                let close = if byte == b'{' { b'}' } else { b']' };
                let mut next = i + 1;
                while input.get(next).is_some_and(|b| whitespace(*b)) {
                    next += 1;
                }
                out.push(byte);
                if input.get(next) == Some(&close) {
                    out.push(close);
                    i = next + 1;
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                    i += 1;
                }
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                newline(&mut out, depth);
                out.push(byte);
                i += 1;
            }
            b',' => {
                out.push(b',');
                newline(&mut out, depth);
                i += 1;
            }
            b':' => {
                out.extend_from_slice(b": ");
                i += 1;
            }
            _ => {
                out.push(byte);
                i += 1;
            }
        }
    }
    if depth != 0 || out.is_empty() {
        return None;
    }
    out.push(b'\n');
    Some(out)
}
