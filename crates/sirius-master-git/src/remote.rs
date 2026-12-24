//! The remote repository of a publication and the Git options that reach it.
use serde::Deserialize;
use sirius_core::problems::{collect, ConfigProblems, Problems};
use std::ffi::OsString;
use url::Url;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    pub url: String,
    pub authorization_env: Option<String>,
    pub proxy_url_env: Option<String>,
    #[serde(default)]
    pub allow_http: bool,
    #[serde(default)]
    pub allow_file: bool,
}
impl Remote {
    /// Checks the settings and the content of the variables that they name.
    pub fn validate(&self) -> Result<(), ConfigProblems> {
        collect(|problems| self.check(problems))?;
        collect(|problems| self.check_environment(problems))
    }
    /// Reports settings that cannot be used. No variable is read.
    pub fn check(&self, problems: &mut Problems) {
        let url = Url::parse(&self.url).ok().filter(|url| {
            self.url.len() <= 2048
                && !self.url.contains('\\')
                && !self.url.bytes().any(|b| b.is_ascii_whitespace())
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && match url.scheme() {
                    "https" => url.host_str().is_some(),
                    "http" => self.allow_http && url.host_str().is_some(),
                    "file" => self.allow_file && url.to_file_path().is_ok(),
                    _ => false,
                }
        });
        problems.unless(
            url.is_some(),
            "url",
            "must be an HTTPS address of at most 2048 characters without credentials and query; \
             HTTP needs allow_http and a file needs allow_file",
        );
        let file = url.is_some_and(|url| url.scheme() == "file");
        let proxies = ["http_proxy", "https_proxy", "all_proxy", "no_proxy"];
        for (setting, name) in [
            ("proxy_url_env", &self.proxy_url_env),
            ("authorization_env", &self.authorization_env),
        ] {
            let Some(name) = name else { continue };
            problems.unless(!file, setting, "must be absent for the address of a file");
            problems.variable(setting, name, 256);
            // Git obeys what these hold, whatever the options say.
            problems.unless(
                !name.starts_with("GIT_")
                    && (setting != "proxy_url_env"
                        || !proxies.contains(&name.to_ascii_lowercase().as_str())),
                setting,
                "must not name a variable that Git or its transport reads itself",
            );
        }
    }
    /// Reports variables that Git, which reads them itself through `--config-env`, cannot use.
    pub fn check_environment(&self, problems: &mut Problems) {
        const PROXY: &str = "must hold the address of an HTTP, HTTPS or SOCKS5H proxy, \
                             with a user and a password or with neither";
        const HEADER: &str =
            "must hold a whole header: Authorization: Basic or Bearer and one word";
        let mut usable = |setting, name: &Option<String>, usable: fn(&str) -> bool, rule| {
            let Some(name) = name else { return };
            if let Some(value) = problems.secret(setting, name) {
                problems.holds(usable(&value), setting, name, rule);
            }
        };
        usable("proxy_url_env", &self.proxy_url_env, usable_proxy, PROXY);
        let header = &self.authorization_env;
        usable("authorization_env", header, usable_authorization, HEADER);
    }
    /// Options of Git itself, before the name of a network command. Credentials and the proxy are
    /// passed by the name of their variable only.
    pub(crate) fn options(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        for option in [
            "protocol.allow=never",
            "protocol.https.allow=always",
            "http.followRedirects=false",
            "http.sslVerify=true",
            "http.proxySSLVerify=true",
            "http.proxy=",
            "credential.helper=",
            "http.extraHeader=",
            "core.hooksPath=/dev/null",
            // Abort an HTTP(S) transfer stalled below 1000 B/s for 30 s inside the budget.
            "http.lowSpeedLimit=1000",
            "http.lowSpeedTime=30",
        ] {
            args.extend(["-c".into(), option.into()]);
        }
        if let Some(name) = &self.proxy_url_env {
            args.push(format!("--config-env=http.proxy={name}").into());
        }
        if self.allow_http {
            args.extend(["-c".into(), "protocol.http.allow=always".into()]);
        }
        if self.allow_file {
            args.extend(["-c".into(), "protocol.file.allow=always".into()]);
        }
        if let Some(name) = &self.authorization_env {
            args.push(format!("--config-env=http.{}.extraHeader={name}", self.url).into());
        }
        args
    }
}
fn usable_proxy(value: &str) -> bool {
    let Ok(proxy) = Url::parse(value) else {
        return false;
    };
    value.len() <= 4096
        && !value.contains(|c: char| c.is_control() || c.is_whitespace() || c == '\\')
        && matches!(proxy.scheme(), "http" | "https" | "socks5h")
        && proxy.host_str().is_some()
        && matches!(proxy.path(), "" | "/")
        && proxy.query().is_none()
        && proxy.fragment().is_none()
        && proxy.password() != Some("")
        && proxy.username().is_empty() == proxy.password().is_none()
}
/// A complete Basic or Bearer header line.
fn usable_authorization(value: &str) -> bool {
    let token = value
        .strip_prefix("Authorization: Basic ")
        .or_else(|| value.strip_prefix("Authorization: Bearer "));
    value.len() <= 8192
        && token.is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
}
