//! The application log leaves out every field that is not on its list, and says nothing about it. So
//! each name that the program gives to a field of an event or a span has to be on the list.
use sirius_telemetry::FIELDS;
use sirius_testkit::{
    paths::workspace_root,
    sources::{sources, Part, Source, Word},
};
use std::fs;

const EVENTS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "event"];
const SPANS: [&str; 6] = [
    "trace_span",
    "debug_span",
    "info_span",
    "warn_span",
    "error_span",
    "span",
];
/// What tells the macros where an event belongs. These are no fields.
const SETTINGS: [&str; 3] = ["target", "parent", "name"];

/// The words in the bracket that `words` begins with.
fn inside(words: &[Word]) -> &[Word] {
    let mut depth = 0;
    let end = words.iter().position(|word| {
        match &*word.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            _ => {}
        }
        depth == 0
    });
    &words[1..end.unwrap()]
}
/// `words` at the commas that are in no further bracket.
fn arguments(words: &[Word]) -> Vec<&[Word]> {
    let mut depth = 0;
    let arguments = words.split(|word| {
        match &*word.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            _ => {}
        }
        depth == 0 && word.text == ","
    });
    arguments.filter(|argument| !argument.is_empty()).collect()
}
/// The fields of a macro with these words between its brackets, each with its line.
fn fields(name: &str, words: &[Word]) -> Vec<(String, usize)> {
    let mut arguments = arguments(words).into_iter().peekable();
    while arguments
        .next_if(|a| SETTINGS.contains(&&*a[0].text) && a.get(1).is_some_and(|w| w.text == ":"))
        .is_some()
    {}
    if ["event", "span"].contains(&name) {
        arguments.next(); // The level.
    }
    if SPANS.contains(&name) {
        arguments.next(); // The name of the span.
    }
    let mut fields = Vec::new();
    for argument in arguments {
        let value = argument.iter().position(|word| word.text.starts_with('='));
        if value.is_none() && argument[0].string().is_some() {
            break; // The message, and after it what is written into it.
        }
        // `field = value`, or a variable that is a field itself.
        let words = argument[..value.unwrap_or(argument.len())].iter();
        let name: String = words.map(|word| &*word.text).collect();
        let name = name.trim_start_matches(['%', '?']).trim_matches('"');
        fields.push((name.to_owned(), argument[0].line));
    }
    fields
}
fn unknown_fields(source: &Source) -> Vec<String> {
    let mut problems = Vec::new();
    for (at, word) in source.words.iter().enumerate() {
        let following = |n: usize| source.words.get(at + n).map(|word| &*word.text);
        let before = at.checked_sub(1).map(|before| &*source.words[before].text);
        if word.text == "instrument" && matches!(before, Some("[" | "::")) {
            let why = "makes fields of all arguments; open a span with info_span! instead";
            problems.push(format!("{}:{}: {why}", source.path, word.line));
        }
        let name = &*word.text;
        let logs = EVENTS.contains(&name) || SPANS.contains(&name);
        if !logs || following(1) != Some("!") || !matches!(following(2), Some("(" | "[" | "{")) {
            continue;
        }
        for (field, line) in fields(name, inside(&source.words[at + 2..])) {
            if !FIELDS.contains(&&*field) {
                problems.push(format!(
                    "{}:{line}: `{field}` would never be written; use a field of \
                     crates/sirius-telemetry/src/fields.rs or permit this one there",
                    source.path
                ));
            }
        }
    }
    problems
}

#[test]
fn every_field_of_the_program_is_written_to_the_log() {
    let sources = sources(Part::Program);
    let problems: Vec<_> = sources.iter().flat_map(unknown_fields).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// An operator has to know what a log can contain.
#[test]
fn every_permitted_field_is_described() {
    let text = fs::read_to_string(workspace_root().join("docs/APPLICATION_LOG.md")).unwrap();
    let missing = FIELDS
        .iter()
        .filter(|f| !text.contains(&format!("| `{f}` |")));
    assert_eq!(missing.collect::<Vec<_>>(), [&""; 0]);
}

/// The check above must notice what it is there for, in every form that the macros take.
#[test]
fn a_field_that_is_not_permitted_is_reported_with_file_and_line() {
    let path = "src/config/region.rs";
    for (code, expected) in [
        ("tracing::info!(region = name, \"text\");", &[][..]),
        (
            "tracing::warn!(\n    region,\n    target_name = %name,\n    \"text\"\n);",
            &[(3, "target_name")],
        ),
        ("warn!(target = %name, other = ?name)", &[(1, "other")]),
        ("info!(%region, ?secret)", &[(1, "secret")]),
        (
            "info!(a.b = 1, \"quoted\" = 2)",
            &[(1, "a.b"), (1, "quoted")],
        ),
        (
            "error!(target: \"x\", parent: &span, secret, status = f(a, b), \"text\")",
            &[(1, "secret")],
        ),
        // What is written into the message is no field.
        ("info!(\"{} {secret}\", self.name, secret = 1)", &[]),
        (
            "event!(target: \"x\", Level::INFO, secret = 1)",
            &[(1, "secret")],
        ),
        (
            "tracing::info_span!(\"name\", worker = name, secret = Empty)",
            &[(1, "secret")],
        ),
        ("span!(Level::INFO, \"name\", secret)", &[(1, "secret")]),
        ("if error != (secret) { info(secret); }", &[]),
        ("#[cfg(test)]\nfn f() { info!(secret = 1) }", &[]),
    ] {
        let reported = unknown_fields(&Source::of_program(path, code));
        let start = |(line, field): &(usize, &str)| {
            format!("{path}:{line}: `{field}` would never be written")
        };
        let expected: Vec<_> = expected.iter().map(start).collect();
        assert_eq!(reported.len(), expected.len(), "{code}: {reported:?}");
        for (reported, expected) in reported.iter().zip(expected) {
            assert!(reported.starts_with(&expected), "{code}: {reported}");
        }
    }
    let code = "#[tracing::instrument]\nfn f(secret: &str) { work.instrument(span) }";
    assert_eq!(unknown_fields(&Source::of_program(path, code)).len(), 1);
}
