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

    #[test]
    fn secrets_come_from_usable_environment_variables_only() {
        let read = |name: &str, value: &str| {
            std::env::set_var(name, value);
            secret(name)
        };
        assert_eq!(read("SIRIUS_CORE_SECRET_A", "value").unwrap(), "value");
        for (name, value) in [
            ("SIRIUS_CORE_SECRET_B", ""),
            ("SIRIUS_CORE_SECRET_C", "line\nbreak"),
        ] {
            let error = read(name, value).unwrap_err().to_string();
            assert!(error.contains("empty or invalid"), "{error}");
            assert!(!error.contains(name) && !error.contains("line"), "{error}");
        }
        assert!(matches!(
            secret("SIRIUS_CORE_SECRET_UNSET"),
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
