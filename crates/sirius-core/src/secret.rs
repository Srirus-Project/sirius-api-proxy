//! Secrets: configuration names environment variables, never the values themselves.
use crate::{digest::sha256, header::header_value};
use std::fmt;

/// Why the content of a variable is not used. Never says what that is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretError {
    /// Only what looks like a name, because a secret itself may stand in its place.
    variable: Option<String>,
    reason: Reason,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Unset,
    Empty,
    /// The content is no text.
    Unreadable,
    /// The content could not stand in a header.
    Unusable,
    /// What it should be, such as `must hold 64 hexadecimal digits`.
    Refused(&'static str),
}
impl SecretError {
    /// For a content that is a secret, but not one of the kind that is needed.
    pub fn refused(name: &str, rule: &'static str) -> Self {
        Self::new(name, Reason::Refused(rule))
    }
    fn new(name: &str, reason: Reason) -> Self {
        Self {
            variable: shown(name).then(|| name.into()),
            reason,
        }
    }
}
impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self.reason {
            Reason::Unset => "is not set",
            Reason::Empty => "is empty",
            Reason::Unreadable => "does not hold UTF-8 text",
            Reason::Unusable => "cannot be used in an HTTP header",
            Reason::Refused(rule) => rule,
        };
        match &self.variable {
            Some(variable) => write!(f, "environment variable {variable} {reason}"),
            None => write!(
                f,
                "the environment variable {reason}; what the setting names is not shown because \
                 it does not look like the name of a variable"
            ),
        }
    }
}
impl std::error::Error for SecretError {}

/// The secret in the environment variable `name`. It must be usable as a header value.
pub fn secret(name: &str) -> Result<String, SecretError> {
    let value = password(name)?;
    if header_value(&value).is_none() {
        return Err(SecretError::new(name, Reason::Unusable));
    }
    Ok(value)
}
/// The same for a secret that goes into no header, such as the password of a database. Any text is one.
pub fn password(name: &str) -> Result<String, SecretError> {
    match std::env::var(name) {
        Ok(value) if value.is_empty() => Err(SecretError::new(name, Reason::Empty)),
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Err(SecretError::new(name, Reason::Unset)),
        Err(std::env::VarError::NotUnicode(_)) => Err(SecretError::new(name, Reason::Unreadable)),
    }
}
/// Letters, digits and underscores, at most `longest` of them.
pub fn is_variable_name(name: &str, longest: usize) -> bool {
    (1..=longest).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
/// Whether an error may repeat `name`. A long word without an underscore or with a digit in front
/// is more likely a key that was pasted in place of a name.
fn shown(name: &str) -> bool {
    is_variable_name(name, 128)
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && (name.len() <= 24 || name.contains('_'))
}
/// Whether a presented token is the configured one. Both sides are hashed first, so the time
/// taken tells neither the content nor the length. An empty configured token matches nothing.
pub fn token_matches(presented: &str, configured: &str) -> bool {
    let difference = sha256(presented.as_bytes())
        .iter()
        .zip(sha256(configured.as_bytes()))
        .fold(0u8, |difference, (a, b)| difference | (a ^ b));
    !configured.is_empty() && difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_testkit::env::TempEnv;

    #[test]
    fn secrets_come_from_usable_environment_variables_only() {
        let variable = TempEnv::new("SIRIUS_CORE_SECRET", "value");
        assert_eq!(secret(variable.name()).unwrap(), "value");
        for (value, reason) in [
            ("", "is empty"),
            ("line\nbreak", "cannot be used in an HTTP header"),
        ] {
            variable.set(value);
            let error = secret(variable.name()).unwrap_err().to_string();
            let name = variable.name();
            assert_eq!(error, format!("environment variable {name} {reason}"));
        }
        assert_eq!(password(variable.name()).unwrap(), "line\nbreak");
        variable.set("");
        assert!(password(variable.name()).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            variable.set(std::ffi::OsStr::from_bytes(b"\xff"));
            let error = secret(variable.name()).unwrap_err().to_string();
            assert!(error.ends_with(" does not hold UTF-8 text"), "{error}");
        }
        let unset = variable.name().to_owned();
        drop(variable);
        assert_eq!(
            secret(&unset).unwrap_err().to_string(),
            format!("environment variable {unset} is not set")
        );
    }

    #[test]
    fn what_does_not_look_like_a_name_is_not_repeated() {
        for name in [
            "Bearer pasted",
            "pasted-token",
            "0123456789abcdef",
            "abcdef0123456789abcdef0123456789",
            "",
        ] {
            let error = secret(name).unwrap_err();
            assert_eq!(error.variable, None, "{name}");
            let text = error.to_string();
            assert!(text.contains("is not set"), "{text}");
            assert!(name.is_empty() || !text.contains(name), "{text}");
        }
        let refused = |name| SecretError::refused(name, "must hold 64 digits").to_string();
        assert_eq!(
            refused("A_KEY"),
            "environment variable A_KEY must hold 64 digits"
        );
        assert!(
            refused("pasted-token").starts_with("the environment variable must hold 64 digits;")
        );
        assert!(shown("SIRIUS_HK_PLAYER_CREDENTIAL_OF_ACCOUNT_12"));
        assert!(is_variable_name("A_1", 3) && !is_variable_name("A_12", 3));
        assert!(!is_variable_name("", 3) && !is_variable_name("A-1", 3));
    }

    #[test]
    fn only_the_configured_token_matches() {
        assert!(token_matches("token", "token"));
        for other in ["tokeN", "toke", "token ", "Token", ""] {
            assert!(!token_matches(other, "token"), "{other}");
        }
        assert!(!token_matches("", ""));
        assert!(!token_matches("token", ""));
    }
}
