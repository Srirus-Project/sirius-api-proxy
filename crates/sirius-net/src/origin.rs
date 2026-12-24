//! Addresses of other Sirius services.
use url::Url;

#[derive(Debug, thiserror::Error)]
#[error("a service origin must be HTTPS, or permitted HTTP, without credentials, path or query")]
pub struct InvalidOrigin;

/// Scheme, host and port of another service.
pub struct Origin {
    url: Url,
    repaired: bool,
}
impl Origin {
    /// Plain HTTP needs `allow_http`. The value must be written plainly: no whitespace, no
    /// backslash and at most 2,048 characters.
    pub fn parse(value: &str, allow_http: bool) -> Result<Self, InvalidOrigin> {
        match Self::parse_lenient(value, allow_http) {
            Ok(origin) if !origin.repaired => Ok(origin),
            _ => Err(InvalidOrigin),
        }
    }
    /// Like [`Origin::parse`], but the URL parser may repair the spelling: it drops spaces around
    /// the value and every tab and line break, and reads a backslash as a slash.
    pub fn parse_lenient(value: &str, allow_http: bool) -> Result<Self, InvalidOrigin> {
        let url = Url::parse(value).map_err(|_| InvalidOrigin)?;
        if url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || !(url.scheme() == "https" || (allow_http && url.scheme() == "http"))
        {
            return Err(InvalidOrigin);
        }
        let repaired = value.len() > 2048
            || value.bytes().any(|b| b.is_ascii_whitespace())
            || value.contains('\\');
        Ok(Self { url, repaired })
    }
    /// Whether [`Origin::parse`] would refuse how the value was written.
    pub fn repaired(&self) -> bool {
        self.repaired
    }
    /// The parsed URL as text. Identities on disk are hashes of it, so it must stay what
    /// [`Url::as_str`] answers, with the slash at the end.
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }
    /// The URL of an absolute path at this origin.
    pub fn at(&self, path: &str) -> Url {
        let mut url = self.url.clone();
        url.set_path(path);
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spellings that callers accept or refuse are pinned with the callers.
    #[test]
    fn a_repaired_spelling_is_only_accepted_leniently() {
        for plain in ["https://node.example", "http://127.0.0.1:8080/"] {
            assert!(!Origin::parse(plain, true).unwrap().repaired());
        }
        for repaired in [" https://node.example", "https:\\\\node.example\\"] {
            assert!(Origin::parse(repaired, false).is_err(), "{repaired:?}");
            let origin = Origin::parse_lenient(repaired, false).unwrap();
            assert!(origin.repaired());
            assert_eq!(origin.as_str(), "https://node.example/");
        }
        for refused in ["http://node.example", "https://node.example/path", "node"] {
            assert!(Origin::parse_lenient(refused, false).is_err(), "{refused}");
        }
    }

    /// The key of a dispatched asset job contains the hash of this text.
    #[test]
    fn the_text_of_an_origin_is_the_one_of_its_url() {
        for (value, text) in [
            ("https://updater.example", "https://updater.example/"),
            ("https://updater.example/", "https://updater.example/"),
            ("HTTPS://Updater.EXAMPLE:443", "https://updater.example/"),
            (
                "https://updater.example:8443",
                "https://updater.example:8443/",
            ),
            ("http://127.1:80", "http://127.0.0.1/"),
            ("https://[0:0::1]:8443", "https://[::1]:8443/"),
            (
                "https://b\u{fc}cher.example",
                "https://xn--bcher-kva.example/",
            ),
            ("\thttps://updater.example\n", "https://updater.example/"),
        ] {
            let origin = Origin::parse_lenient(value, true).unwrap();
            assert_eq!(origin.as_str(), text);
            assert_eq!(origin.as_str(), Url::parse(value).unwrap().as_str());
        }
    }

    #[test]
    fn paths_replace_the_root_and_leave_the_origin_alone() {
        let origin = Origin::parse("https://node.example:8443", false).unwrap();
        assert_eq!(
            origin.at("/internal/v1/peer/query").as_str(),
            "https://node.example:8443/internal/v1/peer/query"
        );
        assert_eq!(origin.as_str(), "https://node.example:8443/");
    }
}
