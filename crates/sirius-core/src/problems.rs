//! What is wrong with a configuration. Every finding names its setting and says what is allowed;
//! none repeats the value, which may be a secret in the wrong place.
use crate::secret::{is_variable_name, secret, SecretError};
use std::{borrow::Cow, fmt, ops::RangeInclusive};

/// One setting that cannot be used, such as `regions.hk.upstream.timeout_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    path: String,
    message: Cow<'static, str>,
}
impl ConfigProblem {
    /// An empty path stands for the whole document or section.
    pub fn new(path: impl Into<String>, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl fmt::Display for ConfigProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.path.as_str() {
            "" => f.write_str(&self.message),
            path => write!(f, "{path}: {}", self.message),
        }
    }
}
/// At least one problem, in the order in which the settings are checked. The text has one line for
/// each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblems(Vec<ConfigProblem>);
impl ConfigProblems {
    pub fn iter(&self) -> std::slice::Iter<'_, ConfigProblem> {
        self.0.iter()
    }
    /// The same problems of a section that is `section` in a larger document.
    pub fn under(self, section: &str) -> Self {
        let join = |problem: ConfigProblem| ConfigProblem {
            path: joined(section, &problem.path),
            ..problem
        };
        Self(self.0.into_iter().map(join).collect())
    }
    /// The text behind a heading: one problem stays on its line.
    pub fn under_heading(&self) -> String {
        let separator = if self.0.len() == 1 { " " } else { "\n" };
        format!("{separator}{self}")
    }
}
impl fmt::Display for ConfigProblems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, problem) in self.0.iter().enumerate() {
            let line = if index == 0 { "" } else { "\n" };
            write!(f, "{line}{problem}")?;
        }
        Ok(())
    }
}
impl std::error::Error for ConfigProblems {}
impl From<ConfigProblem> for ConfigProblems {
    fn from(problem: ConfigProblem) -> Self {
        Self(vec![problem])
    }
}

/// `section.key`, or what there is of it.
fn joined(section: &str, key: &str) -> String {
    match (section, key) {
        ("", key) => key.into(),
        (section, "") => section.into(),
        (section, key) => format!("{section}.{key}"),
    }
}

/// Collects the problems of one check, so an operator sees all of them at once.
#[derive(Default)]
pub struct Problems {
    section: String,
    found: Vec<ConfigProblem>,
}
impl Problems {
    /// An empty `key` stands for the section itself.
    pub fn push(&mut self, key: &str, message: impl Into<Cow<'static, str>>) {
        let path = joined(&self.section, key);
        self.found.push(ConfigProblem::new(path, message));
    }
    pub fn unless(&mut self, valid: bool, key: &str, message: &'static str) {
        if !valid {
            self.push(key, message);
        }
    }
    pub fn present(&mut self, key: &str, value: &str) {
        self.unless(!value.is_empty(), key, "must not be empty");
    }
    pub fn range<T: PartialOrd + fmt::Display>(
        &mut self,
        key: &str,
        value: T,
        allowed: RangeInclusive<T>,
    ) {
        if !allowed.contains(&value) {
            let (least, most) = allowed.into_inner();
            self.push(key, format!("must be {least} to {most}"));
        }
    }
    /// `value` is a name that other places repeat: in a log, in a status document or in a key.
    pub fn identifier(&mut self, key: &str, value: &str) {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"_-".contains(&b);
        self.unless(
            (1..=64).contains(&value.len()) && value.bytes().all(plain),
            key,
            "must have 1 to 64 letters, digits, underscores and hyphens",
        );
    }
    /// The setting `key` names an environment variable, in a name of at most `longest` characters.
    pub fn variable(&mut self, key: &str, name: &str, longest: usize) {
        if !is_variable_name(name, longest) {
            let rule = "must name an environment variable: letters, digits and underscores";
            self.push(key, format!("{rule}, at most {longest} characters"));
        }
    }
    /// Reads the secret in the variable that the setting `key` names.
    pub fn secret(&mut self, key: &str, name: &str) -> Option<String> {
        secret(name)
            .map_err(|error| self.push(key, error.to_string()))
            .ok()
    }
    /// Reports that the variable `name`, which the setting `key` names, breaks a rule. That is such as
    /// `must hold 64 hexadecimal digits`.
    pub fn holds(&mut self, valid: bool, key: &str, name: &str, rule: &'static str) {
        if !valid {
            self.push(key, SecretError::refused(name, rule).to_string());
        }
    }
    /// Checks the section `key` of this one.
    pub fn within<R>(&mut self, key: &str, check: impl FnOnce(&mut Self) -> R) -> R {
        let inner = joined(&self.section, key);
        let outer = std::mem::replace(&mut self.section, inner);
        let result = check(self);
        self.section = outer;
        result
    }
    /// Checks every entry of the list `key`; the path of an entry is `key[0]`.
    pub fn each<T>(
        &mut self,
        key: &str,
        items: impl IntoIterator<Item = T>,
        mut check: impl FnMut(&mut Self, T),
    ) {
        for (index, item) in items.into_iter().enumerate() {
            self.within(&format!("{key}[{index}]"), |problems| check(problems, item));
        }
    }
    /// Whether the setting `key` has a problem already.
    pub fn concerns(&self, key: &str) -> bool {
        let path = joined(&self.section, key);
        self.found.iter().any(|problem| problem.path == path)
    }
    /// The value of `result`, or its problems as those of the section `key`.
    pub fn keep<T>(
        &mut self,
        key: &str,
        result: Result<T, impl Into<ConfigProblems>>,
    ) -> Option<T> {
        let found = match result {
            Ok(value) => return Some(value),
            Err(found) => found.into(),
        };
        self.within(key, |problems| {
            for problem in found.0 {
                problems.push(&problem.path, problem.message);
            }
        });
        None
    }
    pub fn finish(self) -> Result<(), ConfigProblems> {
        if self.found.is_empty() {
            Ok(())
        } else {
            Err(ConfigProblems(self.found))
        }
    }
}

/// Runs one check and answers with everything that it found.
pub fn collect(check: impl FnOnce(&mut Problems)) -> Result<(), ConfigProblems> {
    let mut problems = Problems::default();
    check(&mut problems);
    problems.finish()
}
/// Makes a value of parts that may be unusable. [`None`] goes with a problem.
pub fn gather<T>(make: impl FnOnce(&mut Problems) -> Option<T>) -> Result<T, ConfigProblems> {
    let mut problems = Problems::default();
    let made = make(&mut problems);
    problems.finish()?;
    made.ok_or_else(|| ConfigProblem::new("", "is incomplete").into())
}
/// The secret in the variable that the setting `path` names.
pub fn setting_secret(path: &str, name: &str) -> Result<String, ConfigProblem> {
    secret(name).map_err(|error: SecretError| ConfigProblem::new(path, error.to_string()))
}
/// The secrets of a `targets` list, whose entries name them in `token_env`. In the order of the list.
pub fn target_secrets<'a>(
    names: impl IntoIterator<Item = &'a String>,
) -> Result<Vec<String>, ConfigProblems> {
    gather(|problems| {
        let mut secrets = Vec::new();
        problems.each("targets", names, |problems, name| {
            secrets.extend(problems.secret("token_env", name));
        });
        Some(secrets)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_testkit::env::TempEnv;

    #[test]
    fn every_problem_is_reported_with_its_path_in_the_order_of_the_checks() {
        let problems = collect(|problems| {
            problems.range("interval_seconds", 9, 10..=86_400);
            problems.within("targets[0]", |problems| {
                problems.unless(true, "origin", "is fine");
                problems.variable("token_env", "not a name", 256);
            });
            problems.each("nodes", ["good", "", "good"], |problems, name| {
                problems.unless(!name.is_empty(), "name", "must not be empty");
            });
            problems.range("history", 10, 10..=20);
            problems.push("", "names nothing");
        })
        .unwrap_err();
        assert_eq!(
            problems.to_string(),
            "interval_seconds: must be 10 to 86400\n\
             targets[0].token_env: must name an environment variable: letters, digits and \
             underscores, at most 256 characters\n\
             nodes[1].name: must not be empty\n\
             names nothing"
        );
        let paths: Vec<_> = problems.iter().map(ConfigProblem::path).collect();
        assert_eq!(
            paths,
            [
                "interval_seconds",
                "targets[0].token_env",
                "nodes[1].name",
                ""
            ]
        );
        let mut outer = Problems::default();
        assert_eq!(outer.keep("regions", Ok::<_, ConfigProblems>(1)), Some(1));
        assert_eq!(outer.keep::<()>("regions", Err(problems.under("hk"))), None);
        let outer = outer.finish().unwrap_err();
        let paths: Vec<_> = outer.iter().map(ConfigProblem::path).collect();
        assert_eq!(
            paths,
            [
                "regions.hk.interval_seconds",
                "regions.hk.targets[0].token_env",
                "regions.hk.nodes[1].name",
                "regions.hk"
            ]
        );
        assert_eq!(collect(|_| {}), Ok(()));
    }

    #[test]
    fn a_missing_secret_is_a_problem_of_the_setting_that_names_it() {
        let problem = setting_secret("accounts[1].credential_env", "SIRIUS_CORE_NOT_SET");
        assert_eq!(
            problem.unwrap_err().to_string(),
            "accounts[1].credential_env: environment variable SIRIUS_CORE_NOT_SET is not set"
        );
        let mut problems = Problems::default();
        let read = problems.within("tls", |problems| problems.secret("key_env", ""));
        assert_eq!(read, None);
        let problems = problems.finish().unwrap_err();
        assert_eq!(problems.iter().next().unwrap().path(), "tls.key_env");
    }

    #[test]
    fn every_target_without_its_secret_is_named() {
        let first = TempEnv::new("SIRIUS_CORE_TARGET", "first");
        let names = [first.name(), "SIRIUS_CORE_UNSET", "SIRIUS_CORE_MISSING"].map(String::from);
        assert_eq!(target_secrets(&names[..1]).unwrap(), ["first"]);
        assert_eq!(
            target_secrets(&names).unwrap_err().to_string(),
            "targets[1].token_env: environment variable SIRIUS_CORE_UNSET is not set\n\
             targets[2].token_env: environment variable SIRIUS_CORE_MISSING is not set"
        );
    }
}
