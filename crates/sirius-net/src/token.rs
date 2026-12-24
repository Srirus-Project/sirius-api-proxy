//! Credentials between Sirius services.
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    RequestBuilder,
};
use std::fmt;

/// The error names neither the token nor the variable it came from.
#[derive(Debug, thiserror::Error)]
#[error("a service token must be 1 to 4096 printable ASCII characters without spaces")]
pub struct InvalidToken;

/// The token that this process shows to one other service. Neither this type nor the header it
/// sets can be printed.
pub struct ServiceToken(HeaderValue);
impl ServiceToken {
    pub fn new(token: &str) -> Result<Self, InvalidToken> {
        if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(InvalidToken);
        }
        let mut header =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| InvalidToken)?;
        header.set_sensitive(true);
        Ok(Self(header))
    }
    pub fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        request.header(AUTHORIZATION, self.0.clone())
    }
}
impl fmt::Debug for ServiceToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceToken(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_sent_and_never_printed() {
        let token = ServiceToken::new("service-secret").unwrap();
        assert_eq!(format!("{token:?}"), "ServiceToken(..)");
        let request = token
            .authorize(reqwest::Client::new().get("https://node.example/"))
            .build()
            .unwrap();
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer service-secret");
        assert!(!format!("{request:?}").contains("secret"));
        let error = ServiceToken::new("two secrets").unwrap_err();
        assert!(!format!("{error} {error:?}").contains("two"));
    }
}
