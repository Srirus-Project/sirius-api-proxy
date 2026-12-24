//! Addresses of HTTP proxies. The configuration names environment variables; their values never
//! appear in an error.
use http::Uri;
use sirius_core::{error::AppError, header::header_value};

const INVALID: AppError =
    AppError::Config("proxy URL must be an HTTP(S) origin without credentials");

/// The address of a proxy. Its credential has a setting of its own and is refused here.
pub fn proxy_uri(value: &str) -> Result<Uri, AppError> {
    let url = url::Url::parse(value).map_err(|_| INVALID)?;
    if value.len() > 4096
        || value
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        || !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || value.contains('@')
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || value.contains('\\')
    {
        return Err(INVALID);
    }
    url.as_str().parse().map_err(|_| INVALID)
}
/// The proxy at `url` for every request of a client, with an optional value for its
/// `Proxy-Authorization` header.
pub fn http_proxy(url: &str, authorization: Option<&str>) -> Result<reqwest::Proxy, AppError> {
    let proxy = reqwest::Proxy::all(proxy_uri(url)?.to_string()).map_err(|_| INVALID)?;
    let Some(authorization) = authorization else {
        return Ok(proxy);
    };
    let mut value =
        header_value(authorization).ok_or(AppError::Config("invalid proxy authorization"))?;
    value.set_sensitive(true);
    Ok(proxy.custom_http_auth(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_is_an_origin_without_credentials() {
        for (value, uri) in [
            ("http://proxy.example:8080", "http://proxy.example:8080/"),
            ("https://proxy.example/", "https://proxy.example/"),
            ("http://127.0.0.1", "http://127.0.0.1/"),
        ] {
            assert_eq!(proxy_uri(value).unwrap(), uri);
        }
        for value in [
            "",
            "proxy.example:8080",
            "socks5://proxy.example",
            "http://user:proxy-secret@proxy.example",
            "http://@proxy.example",
            "http://proxy.example/path",
            "http://proxy.example?token=proxy-secret",
            "http://proxy.example#x",
            " http://proxy.example",
            "http://proxy.example\u{b}",
            "http:\\\\proxy.example",
        ] {
            for error in [
                proxy_uri(value).unwrap_err(),
                http_proxy(value, None).unwrap_err(),
            ] {
                assert_eq!(
                    error.to_string(),
                    "invalid configuration: proxy URL must be an HTTP(S) origin without credentials"
                );
            }
        }
    }

    #[test]
    fn a_proxy_credential_is_not_printed() {
        for credential in ["Basic proxy-secret", "Bearer proxy-secr\u{e9}t"] {
            let proxy = http_proxy("http://proxy.example", Some(credential)).unwrap();
            assert!(!format!("{proxy:?}").contains("proxy-secr"));
        }
        let error = http_proxy("http://proxy.example", Some("proxy-\nsecret")).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("secret"));
    }
}
