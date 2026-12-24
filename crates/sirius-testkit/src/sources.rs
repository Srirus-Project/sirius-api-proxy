//! The Rust sources of the workspace as words with their lines, for tests that check a rule of the
//! code itself. Comments are no words, so a rule may be explained where it applies.
//!
//! Files are found as the compiler finds them: from the roots of the packages along their `mod`
//! declarations. So it is known what only tests compile, wherever the file is.

use crate::paths::workspace_root;
use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// What of the sources a test wants to see.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Without what is compiled only for tests or behind a feature for them. The testkit is not part
    /// of the program.
    Program,
    Everything,
}

pub struct Word {
    /// An identifier, a literal as it is written, a bracket, or punctuation as long as it belongs
    /// together, like `::` and `==`.
    pub text: String,
    pub line: usize,
}
impl Word {
    /// The content of a string literal without escapes.
    pub fn string(&self) -> Option<&str> {
        self.text.strip_prefix('"')?.strip_suffix('"')
    }
}

pub struct Source {
    /// From the root of the workspace, with `/` on every platform.
    pub path: String,
    pub words: Vec<Word>,
    /// Lines of the file without those that were left out.
    pub lines: usize,
}
impl Source {
    /// The part of `text` that belongs to the program, as if it were the content of `path`.
    pub fn of_program(path: &str, text: &str) -> Self {
        Self::new(path.into(), text, Scan::new(text, Part::Program)).0
    }

    fn new(path: String, text: &str, scan: Scan) -> (Self, Vec<Module>) {
        let lines = text.lines().count() - scan.skipped;
        let words = scan.words;
        (Self { path, words, lines }, scan.modules)
    }
}

/// Every file that the packages compile, except build output and the binaries in their `tests/`.
pub fn sources(part: Part) -> Vec<Source> {
    let crates = fs::read_dir(workspace_root().join("crates")).unwrap();
    let crates = crates.map(|entry| entry.unwrap().path());
    let mut packages: Vec<_> = crates
        .filter(|path| part == Part::Everything || !path.ends_with("sirius-testkit"))
        .collect();
    packages.sort();
    packages.push(workspace_root().to_path_buf());

    let mut found = Vec::new();
    for package in packages {
        for root in ["build.rs", "src/lib.rs", "src/main.rs"] {
            let root = package.join(root);
            if root.exists() {
                follow(&root, root.parent().unwrap(), part, &mut found);
            }
        }
    }
    found
}

/// Reads `file` and the modules below it, which are in `directory`.
fn follow(file: &Path, directory: &Path, part: Part, found: &mut Vec<Source>) {
    let text = fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let path = file.strip_prefix(workspace_root()).unwrap();
    let path = path.to_str().unwrap().replace('\\', "/");
    // `build.rs` compiles a file of the library a second time.
    if found.iter().any(|source| source.path == path) {
        return;
    }
    let (source, modules) = Source::new(path, &text, Scan::new(&text, part));
    found.push(source);
    for module in modules {
        let (file, below) = match module.path {
            Some(path) => {
                let file = file.parent().unwrap().join(path);
                let below = file.parent().unwrap().to_path_buf();
                (file, below)
            }
            None => {
                let below = directory.join(&module.name);
                let files = [below.with_extension("rs"), below.join("mod.rs")];
                let file = files.into_iter().find(|file| file.exists());
                (file.unwrap_or_else(|| below.with_extension("rs")), below)
            }
        };
        follow(&file, &below, part, found);
    }
}

/// `mod name;`, perhaps with a `path` attribute.
struct Module {
    name: String,
    path: Option<PathBuf>,
}

/// One file while its words are collected.
struct Scan {
    part: Part,
    words: Vec<Word>,
    modules: Vec<Module>,
    skipped: usize,
}
impl Scan {
    fn new(text: &str, part: Part) -> Self {
        let mut scan = Self {
            part,
            words: Vec::new(),
            modules: Vec::new(),
            skipped: 0,
        };
        let tokens: TokenStream = text.parse().unwrap();
        scan.block(tokens);
        scan
    }

    fn block(&mut self, tokens: TokenStream) {
        let tokens: Vec<_> = tokens.into_iter().collect();
        let mut at = 0;
        // The `path` of the item that begins next.
        let mut path = None;
        while at < tokens.len() {
            let rest = &tokens[at..];
            if self.part == Part::Program && attributes(rest).any(|a| only_for_tests(&a)) {
                let item = &rest[..item_length(rest)];
                let (first, last) = (item[0].span().start(), item[item.len() - 1].span().end());
                self.skipped += last.line + 1 - first.line;
                at += item.len();
                continue;
            }
            if let Some(attribute) = attributes(rest).next() {
                if is_word(attribute.first(), "doc") {
                    at += 2;
                    continue;
                }
                path = path_value(&attribute).or(path);
            } else if let Some(name) = module_name(rest) {
                let path = path.take();
                self.modules.push(Module { name, path });
            }
            self.word(&tokens[at], at.checked_sub(1).map(|before| &tokens[before]));
            at += 1;
        }
    }

    fn word(&mut self, token: &TokenTree, before: Option<&TokenTree>) {
        let line = token.span().start().line;
        let text = match token {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                self.push(open, line);
                self.block(group.stream());
                self.push(close, group.span_close().end().line);
                return;
            }
            TokenTree::Punct(punctuation) => {
                let joined = matches!(before,
                    Some(TokenTree::Punct(before)) if before.spacing() == Spacing::Joint);
                if joined {
                    let word = self.words.last_mut().unwrap();
                    word.text.push(punctuation.as_char());
                    return;
                }
                punctuation.to_string()
            }
            TokenTree::Ident(_) | TokenTree::Literal(_) => token.to_string(),
        };
        self.push(&text, line);
    }

    fn push(&mut self, text: &str, line: usize) {
        self.words.push(Word {
            text: text.into(),
            line,
        });
    }
}

fn is_punctuation(token: &TokenTree, wanted: char) -> bool {
    matches!(token, TokenTree::Punct(punctuation) if punctuation.as_char() == wanted)
}

fn is_word(token: Option<&TokenTree>, wanted: &str) -> bool {
    matches!(token, Some(TokenTree::Ident(word)) if word == wanted)
}

/// What is in the brackets of each outer attribute that `tokens` begins with.
fn attributes(tokens: &[TokenTree]) -> impl Iterator<Item = Vec<TokenTree>> + '_ {
    tokens.chunks(2).map_while(|pair| match pair {
        [hash, TokenTree::Group(group)]
            if is_punctuation(hash, '#') && group.delimiter() == Delimiter::Bracket =>
        {
            Some(group.stream().into_iter().collect())
        }
        _ => None,
    })
}

/// Whether the item of an attribute like `cfg(test)`, or the condition itself, needs a test.
fn only_for_tests(condition: &[TokenTree]) -> bool {
    match condition {
        [TokenTree::Ident(name)] => name == "test",
        [TokenTree::Ident(name), _, TokenTree::Literal(value)] => {
            name == "feature" && value.to_string() == "\"test-support\""
        }
        [TokenTree::Ident(name), TokenTree::Group(group)] => {
            let parts: Vec<_> = group.stream().into_iter().collect();
            let mut parts = parts.split(|token| is_punctuation(token, ','));
            match name.to_string().as_str() {
                "cfg" | "all" => parts.any(only_for_tests),
                "any" => parts.all(only_for_tests),
                _ => false,
            }
        }
        _ => false,
    }
}

fn path_value(attribute: &[TokenTree]) -> Option<PathBuf> {
    match attribute {
        [TokenTree::Ident(name), _, TokenTree::Literal(value)] if name == "path" => {
            Some(value.to_string().trim_matches('"').into())
        }
        _ => None,
    }
}

fn module_name(tokens: &[TokenTree]) -> Option<String> {
    match tokens {
        [TokenTree::Ident(word), TokenTree::Ident(name), end, ..]
            if word == "mod" && is_punctuation(end, ';') =>
        {
            Some(name.to_string())
        }
        _ => None,
    }
}

const ITEMS: [&str; 15] = [
    "async", "const", "enum", "extern", "fn", "impl", "let", "mod", "static", "struct", "trait",
    "type", "union", "unsafe", "use",
];

/// How many tokens the item has that begins here, with its attributes. An item ends with a
/// semicolon or a block, and a field, a variant or an arm of a `match` also with a comma.
fn item_length(tokens: &[TokenTree]) -> usize {
    let mut start = 2 * attributes(tokens).count();
    if is_word(tokens.get(start), "pub") {
        let restricted = matches!(tokens.get(start + 1), Some(TokenTree::Group(_)));
        start += if restricted { 2 } else { 1 };
    }
    let item = ITEMS.iter().any(|word| is_word(tokens.get(start), word));
    let end = tokens[start..].iter().position(|token| match token {
        TokenTree::Group(group) => group.delimiter() == Delimiter::Brace,
        token => is_punctuation(token, ';') || !item && is_punctuation(token, ','),
    });
    end.map_or(tokens.len(), |end| start + end + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str, part: Part) -> (String, usize) {
        let scan = Scan::new(text, part);
        let words: Vec<_> = scan.words.iter().map(|word| &*word.text).collect();
        (words.join(" "), text.lines().count() - scan.skipped)
    }

    #[test]
    fn what_only_tests_compile_is_no_part_of_the_program() {
        let kept = "a :: b ( 1 == 2 , \"x\" ) ;";
        for (removed, lines) in [
            ("#[cfg(test)]\nmod tests;\n", 2),
            ("#[cfg(test)]\nmod tests {\n    fn x() {}\n}\n", 4),
            (
                "#[cfg(any(test, feature = \"test-support\"))]\npub mod x;\n",
                2,
            ),
            (
                "#[cfg(all(unix, test))]\n#[allow(unused)]\npub fn x<A, B>(a: A) -> u8 {\n}\n",
                4,
            ),
            ("#[cfg(test)]\nstatic X: [u8; 2] = [1, 2];\n", 2),
            ("#[cfg(test)]\n{\n    x();\n}\n", 4),
            ("/// About it.\n#[cfg(test)]\nfn x() {}\n", 3),
            ("#[test]\nfn x() {}\n", 2),
        ] {
            let text = format!("{removed}a::b(1 == 2, \"x\"); // a comment");
            assert_eq!(words(&text, Part::Program), (kept.into(), 1), "{removed}");
            assert_eq!(words(&text, Part::Everything).1, lines + 1, "{removed}");
        }
        for (text, expected) in [
            (
                "struct X { a: u8, #[cfg(test)] b: Vec<u8>, c: u8 }",
                "struct X { a : u8 , c : u8 }",
            ),
            (
                "struct X { a: u8, #[cfg(test)] pub(super) b: u8, c: u8 }",
                "struct X { a : u8 , c : u8 }",
            ),
            ("X { a, #[cfg(test)] b: 1, c }", "X { a , c }"),
            ("X { a, #[cfg(test)] b, c }", "X { a , c }"),
            (
                "match x { #[cfg(test)] A => 1, B => 2 }",
                "match x { B => 2 }",
            ),
        ] {
            assert_eq!(words(text, Part::Program).0, expected);
        }
        for text in [
            "#[cfg(not(test))] mod x;",
            "#[cfg(unix)] mod x;",
            "#[cfg(any(unix, test))] mod x;",
        ] {
            assert!(words(text, Part::Program).0.contains('x'), "{text}");
        }
    }

    #[test]
    fn the_program_is_found_along_its_modules() {
        let paths = |part| -> Vec<String> {
            let sources = sources(part).into_iter();
            sources.map(|source| source.path).collect()
        };
        let program = paths(Part::Program);
        for path in [
            "src/main.rs",
            "src/cli/mod.rs",
            "src/config/region.rs",
            "crates/sirius-protocol/build.rs",
            "crates/sirius-protocol/src/source.rs",
            "crates/sirius-master-git/src/process/windows.rs",
        ] {
            assert_eq!(
                program.iter().filter(|found| *found == path).count(),
                1,
                "{path}"
            );
        }
        let here = "crates/sirius-testkit/src/sources.rs";
        let test = "crates/sirius-protocol/src/tests.rs";
        let everything = paths(Part::Everything);
        for path in [here, test] {
            assert!(!program.iter().any(|found| found == path), "{path}");
            assert!(everything.iter().any(|found| found == path), "{path}");
        }
    }

    #[test]
    fn a_string_is_told_apart_from_a_name() {
        let scan = Scan::new("\"hk\" hk", Part::Everything);
        let strings: Vec<_> = scan.words.iter().map(Word::string).collect();
        assert_eq!(strings, [Some("hk"), None]);
    }
}
