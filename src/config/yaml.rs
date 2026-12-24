//! What the YAML reader says about a document, without what stands in the document: a secret may
//! have been pasted into the wrong place.
use sirius_core::region::Region;
use std::fmt;

/// Where a document is wrong, and why.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Fault {
    /// The setting, as far as it consists of plain keys. Empty for the whole document.
    path: String,
    reason: String,
    place: Option<Place>,
}
/// Line and column, from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    At(usize, usize),
    /// The section around the setting begins there.
    Inside(usize, usize),
}
impl Place {
    fn at((line, column): (usize, usize)) -> Self {
        Self::At(line, column)
    }
}
impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.path.is_empty() {
            write!(f, "{}: ", self.path)?;
        }
        f.write_str(&self.reason)?;
        match self.place {
            Some(Place::At(line, column)) => write!(f, " (line {line}, column {column})"),
            Some(Place::Inside(line, column)) => {
                write!(f, " (in the section at line {line}, column {column})")
            }
            None => Ok(()),
        }
    }
}

/// How the messages begin that Serde writes for a value, and what is kept of each.
const MESSAGES: [(&str, Keep); 8] = [
    ("invalid type: ", Keep::Kind),
    ("invalid value: ", Keep::Kind),
    ("invalid length ", Keep::Everything),
    ("unknown field `", Keep::Choice("unknown setting")),
    ("unknown variant `", Keep::Choice("unknown value")),
    ("missing field `", Keep::Everything),
    ("duplicate field `", Keep::Everything),
    (
        "duplicate entry with ",
        Keep::Nothing("the same key is there twice"),
    ),
];
/// Messages of the types of this program that hold no value.
const OWN: [&str; 2] = [
    "configure the hk region once; its deprecated alias duplicates it",
    "invalid socket address syntax",
];
#[derive(Clone, Copy)]
enum Keep {
    /// It only names settings and numbers of this program.
    Everything,
    /// What kind of value was found, and what was expected.
    Kind,
    /// What would be possible instead.
    Choice(&'static str),
    /// Nothing but this text.
    Nothing(&'static str),
}
/// How Serde names the kinds of values. What follows such a word is the value.
const KINDS: [&str; 9] = [
    "boolean",
    "integer",
    "floating point",
    "character",
    "string",
    "unit value",
    "sequence",
    "map",
    "enum",
];

const UNKNOWN: &str = "is not valid";

/// The message of a document that is no YAML. It comes from the parser, whose texts are fixed, with
/// one exception: a key that is there twice.
pub(super) fn syntax(error: &yaml_serde::Error) -> Fault {
    let fault = section(error);
    if fault.reason != UNKNOWN {
        return fault;
    }
    let text = error.to_string();
    let place = error.location().map(|at| (at.line(), at.column()));
    // Some texts tell two places, and then in the middle.
    let (reason, place) = match without_place(&text) {
        Some((reason, at)) if Some(at) == place => (reason, place),
        _ => (&*text, place.filter(|_| !text.contains(" at line "))),
    };
    Fault {
        path: String::new(),
        reason: reason.to_owned(),
        place: place.map(Place::at),
    }
}

/// The message of a document whose content does not fit.
pub(super) fn section(error: &yaml_serde::Error) -> Fault {
    let text = error.to_string();
    let mut text = &*text;
    // The place at the end is that of the error. It is left out for the beginning of the document. One
    // before it is in the text of a section that names itself, and more exact.
    let place = error.location().map(|at| (at.line(), at.column()));
    let mut inner = None;
    while let Some((rest, at)) = without_place(text) {
        text = rest;
        inner = Some(at).filter(|at| Some(*at) != place);
    }
    let starts = MESSAGES.iter().filter_map(|(start, keep)| {
        let mut all = text.match_indices(start).map(|(at, _)| at);
        let at = all.find(|at| *at == 0 || text[..*at].ends_with(": "))?;
        Some((at, *start, *keep))
    });
    let own = OWN.iter().find(|own| text.ends_with(*own));
    let (path, reason) = match starts.min_by_key(|(at, ..)| *at) {
        Some((at, start, keep)) => (&text[..at], kept(&text[at..], start, keep)),
        None => match own {
            Some(own) => (&text[..text.len() - own.len()], (*own).to_owned()),
            None => ("", UNKNOWN.to_owned()),
        },
    };
    let path: Vec<_> = path.split(": ").filter(|part| !part.is_empty()).collect();
    let (path, place) = match (inner, path.as_slice()) {
        (Some(inner), path) => (
            path.last().copied().unwrap_or_default().to_owned(),
            Some(Place::at(inner)),
        ),
        (None, [] | [_]) => (path.concat(), place.map(Place::at)),
        (None, path) => (path.join("."), place.map(|(l, c)| Place::Inside(l, c))),
    };
    Fault {
        path: plain(&path),
        reason,
        place,
    }
}
/// `text` without the place at its end, and that.
fn without_place(text: &str) -> Option<(&str, (usize, usize))> {
    let (text, place) = text.rsplit_once(" at line ")?;
    let (line, column) = place.split_once(" column ")?;
    Some((text, (line.parse().ok()?, column.parse().ok()?)))
}
fn kept(message: &str, start: &str, keep: Keep) -> String {
    let expected = message.rsplit_once(", expected ").map(|(_, e)| e);
    let expected = expected.map(|e| format!(", expected {e}"));
    let expected = expected.unwrap_or_default();
    match keep {
        Keep::Everything => message.to_owned(),
        Keep::Nothing(text) => text.to_owned(),
        Keep::Choice(text) => format!("{text}{expected}"),
        Keep::Kind => {
            let found = &message[start.len()..];
            let kind = KINDS.iter().find(|kind| found.starts_with(**kind));
            let kind = kind.unwrap_or(&"another value");
            format!("found {kind}{expected}")
        }
    }
}
/// The part of a path that names settings of this program. What follows is the text of an operator: a
/// key of the CDN credentials or a region that does not exist.
fn plain(path: &str) -> String {
    let named = |c: char| c.is_ascii_alphanumeric() || "_[]".contains(c);
    let mut plain: Vec<&str> = Vec::new();
    for key in path.split('.') {
        let own = match plain.last() {
            Some(&"cdn_credential_env") => false,
            Some(&"regions") => Region::from_name(key).is_some(),
            _ => !key.is_empty() && key.chars().all(named),
        };
        if !own {
            break;
        }
        plain.push(key);
    }
    plain.join(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::{collections::BTreeMap, net::SocketAddr};

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Section {
        name: Option<String>,
        limit: Option<u8>,
        listen: Option<SocketAddr>,
        level: Option<Level>,
        cdn_credential_env: Option<BTreeMap<String, u8>>,
        inner: Option<Vec<Section>>,
    }
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Level {
        High,
        Low,
    }
    fn read(text: &str) -> String {
        section(&yaml_serde::from_str::<Section>(text).unwrap_err()).to_string()
    }

    #[test]
    fn a_wrong_value_is_named_by_its_place_and_kind_alone() {
        for (text, expected) in [
            (
                "inner:\n  - limit: PASTED\n",
                "inner[0].limit: found string, expected u8 (line 2, column 12)",
            ),
            (
                "limit: 'PASTED, expected nothing'\n",
                "limit: found string, expected u8 (line 1, column 8)",
            ),
            (
                "limit: 777\n",
                "limit: found integer, expected u8 (line 1, column 8)",
            ),
            (
                "limit: [PASTED]\n",
                "limit: found sequence, expected u8 (line 1, column 8)",
            ),
            (
                "level: PASTED\n",
                "level: unknown value, expected `high` or `low` (line 1, column 8)",
            ),
            (
                "listen: PASTED\n",
                "listen: invalid socket address syntax (line 1, column 9)",
            ),
            (
                "cdn_credential_env: {'https://PASTED/x': PASTED}\n",
                "cdn_credential_env: found string, expected u8 (line 1, column 42)",
            ),
            (
                "cdn_credential_env:\n  PASTED: ~\n",
                "cdn_credential_env: found unit value, expected u8 (line 2, column 11)",
            ),
            (
                "cdn_credential_env: {'a: invalid type: PASTED': PASTED}\n",
                "cdn_credential_env: found another value, expected u8 (line 1, column 49)",
            ),
        ] {
            let fault = read(text);
            assert_eq!(fault, expected);
            assert!(!fault.contains("PASTED"), "{fault}");
        }
    }

    #[test]
    fn a_key_is_never_repeated_but_the_possible_ones_are() {
        let fault = read("inner:\n- name: x\n  PASTED: 1\n");
        assert!(!fault.contains("PASTED"), "{fault}");
        assert!(
            fault.starts_with("inner[0]: unknown setting, expected one of `name`, `limit`"),
            "{fault}"
        );
        assert!(fault.contains("(line 3, column 3)"), "{fault}");
        let fault = read("limit: 1\nlimit: 2\n");
        assert_eq!(fault, "duplicate field `limit` (line 1, column 1)");
    }

    #[test]
    fn only_settings_and_regions_of_the_program_stand_in_a_path() {
        for (path, expected) in [
            (
                "regions.hk.upstream.timeout_ms",
                "regions.hk.upstream.timeout_ms",
            ),
            ("regions.PASTED.upstream", "regions"),
            ("a.cdn_credential_env.PASTED", "a.cdn_credential_env"),
            ("accounts[1].name", "accounts[1].name"),
            ("a.b c.d", "a"),
            ("a.?", "a"),
            ("https://PASTED", ""),
            ("", ""),
        ] {
            assert_eq!(plain(path), expected);
        }
    }

    #[test]
    fn the_parser_tells_the_place_of_what_is_no_yaml() {
        let read = |text: &str| {
            let error = yaml_serde::from_str::<yaml_serde::Value>(text).unwrap_err();
            syntax(&error).to_string()
        };
        let fault = read("name: [PASTED\nlimit: 1\n");
        assert!(
            fault.contains("line 2") && !fault.contains("PASTED"),
            "{fault}"
        );
        assert_eq!(
            read("a: 1\nregions:\n  PASTED: 1\n  PASTED: 2\n"),
            "regions: the same key is there twice (line 3, column 3)"
        );
        let fault = read("name: \"PASTED\n");
        assert!(
            fault.contains("line") && !fault.contains("PASTED"),
            "{fault}"
        );
    }
}
