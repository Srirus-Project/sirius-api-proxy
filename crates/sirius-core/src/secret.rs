//! Secrets: configuration names environment variables, never the values themselves.
use crate::error::AppError;
use sha2::{Digest, Sha256};

/// The secret in the environment variable `name`. It must be usable as a header value; the error
/// never names the variable or its content.
pub fn secret(name: &str) -> Result<String, AppError> {
    let value =
        std::env::var(name).map_err(|_| AppError::Config("missing secret environment variable"))?;
    if value.is_empty() || value.parse::<http::HeaderValue>().is_err() {
        return Err(AppError::Config(
            "empty or invalid secret environment variable",
        ));
    }
    Ok(value)
}
/// Whether a presented token is the configured one. Both sides are hashed first, so the time
/// taken tells neither the content nor the length. An empty configured token matches nothing.
pub fn token_matches(presented: &str, configured: &str) -> bool {
    let difference = Sha256::digest(presented)
        .iter()
        .zip(Sha256::digest(configured))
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
        for value in ["", "line\nbreak"] {
            variable.set(value);
            let error = secret(variable.name()).unwrap_err().to_string();
            assert!(error.contains("empty or invalid"), "{error}");
            assert!(
                !error.contains(variable.name()) && !error.contains("line"),
                "{error}"
            );
        }
        let unset = variable.name().to_owned();
        drop(variable);
        assert!(matches!(
            secret(&unset),
            Err(AppError::Config("missing secret environment variable"))
        ));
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
