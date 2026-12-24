//! What a variable holds: whether the service can use it, and which credentials are in it.
use super::refs::Kind;
use sirius_master::decoder::key_from_hex;

/// Why the service cannot use `content`, which a variable of this kind holds. The parts refuse the
/// same on their own; here an operator reads about all of them at once.
pub(super) fn fault(kind: Kind, content: &str) -> Option<&'static str> {
    let short = content.len() <= 4096;
    let (usable, rule) = match kind {
        Kind::Public | Kind::Internal => (!content.trim().is_empty(), "must not hold spaces alone"),
        Kind::Peer => (
            !content.bytes().any(|b| b.is_ascii_whitespace()),
            "must hold a token without spaces",
        ),
        Kind::Narrow(_)
        | Kind::Metrics
        | Kind::Node
        | Kind::Updater
        | Kind::Owner
        | Kind::Consumer => (
            short && content.bytes().all(|b| b.is_ascii_graphic()),
            "must hold 1 to 4096 visible ASCII characters without spaces",
        ),
        Kind::Git => (
            authorization(content).is_some(),
            "must hold a whole header: Authorization: Basic with a user and a password, \
             or Authorization: Bearer",
        ),
        Kind::ClientKey => (short && content.len() >= 32, "must hold 32 to 4096 bytes"),
        Kind::MasterKey | Kind::MasterIv => (
            key_from_hex(content).is_ok(),
            "must hold 64 hexadecimal digits",
        ),
        Kind::ClientDatabase => (short, "must hold at most 4096 bytes"),
        Kind::CdnUser | Kind::SnapshotUser => (
            !content.contains(':'),
            "must hold a user name without a colon",
        ),
        // The parts look at the proxies and the Master database, and nobody asks more of the rest.
        Kind::GameProxy
        | Kind::CdnProxy
        | Kind::SnapshotProxy
        | Kind::ProxyAddress
        | Kind::Database
        | Kind::GitProxy
        | Kind::Cdn
        | Kind::PlayerId
        | Kind::Account
        | Kind::SdkKey => (true, ""),
        Kind::Cache => (
            url::Url::parse(content).is_ok_and(|url| {
                matches!(url.scheme(), "redis" | "rediss")
                    && url.host_str().is_some()
                    && url.query().is_none()
                    && url.fragment().is_none()
            }),
            "must hold a redis or rediss URL without query and fragment",
        ),
    };
    (!usable).then_some(rule)
}

/// A credential with everything in it that is a credential by itself. Deliberately not Debug.
pub(super) struct Secret {
    /// The credential, and for the header line of Git what is in it.
    lines: Vec<String>,
    /// The same, with what is in any of them if it is the value of an `Authorization` header.
    all: Vec<String>,
}
impl Secret {
    /// None if the content is no secret: a name, an address without a password, or a header that
    /// nobody could read.
    pub(super) fn new(kind: Kind, content: String) -> Option<Self> {
        let lines = match kind {
            Kind::PlayerId | Kind::ProxyAddress => return None,
            Kind::Git => authorization(&content)?,
            Kind::GitProxy | Kind::Cache => vec![url_password(&content)?],
            _ => vec![content],
        };
        let mut all = lines.clone();
        for line in &lines {
            let whole = line.starts_with("Authorization: ");
            let header = if whole { "" } else { "Authorization: " };
            all.extend(authorization(&format!("{header}{line}")).unwrap_or_default());
        }
        Some(Self { lines, all })
    }
    pub(super) fn value(&self) -> &str {
        self.lines.first().map_or("", String::as_str)
    }
    pub(super) fn lines(&self) -> &[String] {
        &self.lines
    }
    pub(super) fn all(&self) -> &[String] {
        &self.all
    }
}

/// An `Authorization` header line, first as it is, with everything in it that is a credential by
/// itself.
fn authorization(line: &str) -> Option<Vec<String>> {
    let mut parts = vec![line.to_owned()];
    if let Some(token) = line.strip_prefix("Authorization: Bearer ") {
        parts.push(token.into());
        return Some(parts);
    }
    use base64::Engine;
    let token = line.strip_prefix("Authorization: Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(token);
    let decoded = String::from_utf8(decoded.ok()?).ok()?;
    let (_, password) = decoded.split_once(':')?;
    if password.is_empty() {
        return None;
    }
    parts.extend([token.into(), password.into(), decoded.clone()]);
    Some(parts)
}
/// The password in a URL, as the service behind it receives it.
fn url_password(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let password = url.password()?;
    let encoded = password.replace('+', "%2B").replace('&', "%26");
    let encoded = format!("password={encoded}");
    let (_, decoded) = url::form_urlencoded::parse(encoded.as_bytes()).next()?;
    Some(decoded.into_owned())
}
