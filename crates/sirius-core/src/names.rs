//! Names and URLs that come from outside and end up in paths or requests.

/// A Master table, snapshot or similar name that is safe as one path component.
pub fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
// Master versions may contain a version/hash pair, but never arbitrary paths.
pub fn safe_version(value: &str) -> bool {
    let mut parts = value.split('/');
    let version = parts.next().unwrap_or_default();
    let hash = parts.next();
    !version.is_empty()
        && version.len() <= 128
        && value.len() <= 256
        && !matches!(version, "." | "..")
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && hash.is_none_or(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        && parts.next().is_none()
}
/// An HTTPS origin: no path, query, fragment or user information and no trailing slash.
pub fn https_root(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.path() == "/"
            && !value.ends_with('/')
    })
}
/// An HTTPS base URL that other paths are appended to: like [`https_root`], with plain path
/// components allowed.
pub fn cdn_root(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && !value.ends_with('/')
            && !value.contains('%')
            && !value.contains('\\')
            && !value.split('/').any(|s| matches!(s, "." | ".."))
            && u.path().split('/').all(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_ .".contains(&b))
                    && !s.contains(' ')
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_and_versions_cannot_leave_their_directory() {
        for good in ["MasterEvent", "master-0f", "a_b"] {
            assert!(safe_component(good), "{good}");
        }
        let long = "a".repeat(129);
        for bad in ["", ".", "..", "a/b", "a.b", "a b", "a\\b", "\u{e9}", &long] {
            assert!(!safe_component(bad), "{bad}");
        }
        let hash = "0123456789abcdefABCDEF0123456789";
        for good in ["1.2.3", "v_1-2", &format!("1.2.3/{hash}")] {
            assert!(safe_version(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "a b",
            "../a",
            &long,
            "1.2.3/",
            "1.2.3/short",
            &format!("1.2.3/{hash}/"),
            &format!("/{hash}"),
        ] {
            assert!(!safe_version(bad), "{bad}");
        }
    }

    #[test]
    fn roots_are_plain_https_urls_without_a_trailing_slash() {
        for origin in ["https://cdn.example", "https://cdn.example:8443"] {
            assert!(https_root(origin) && cdn_root(origin), "{origin}");
        }
        assert!(cdn_root("https://cdn.example/prod/en_fixture"));
        assert!(!https_root("https://cdn.example/prod/en_fixture"));
        for bad in [
            "",
            "cdn.example",
            "http://cdn.example",
            "https://cdn.example/",
            "https://user@cdn.example",
            "https://user:password@cdn.example",
            "https://cdn.example?token=x",
            "https://cdn.example#x",
        ] {
            assert!(!https_root(bad) && !cdn_root(bad), "{bad}");
        }
        for bad in [
            "https://cdn.example/prod/../en",
            "https://cdn.example/prod/./en",
            "https://cdn.example/prod/%2e%2e/en",
            "https://cdn.example/prod/a b",
            "https://cdn.example/prod/en/",
            "https://cdn.example/a\\b",
        ] {
            assert!(!cdn_root(bad), "{bad}");
        }
    }
}
