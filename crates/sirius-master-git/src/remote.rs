//! The remote repository of a publication and the Git options that reach it.
use crate::error::Error;
use serde::Deserialize;
use sirius_core::secret::secret;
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
    pub fn validate(&self) -> Result<(), Error> {
        self.validate_settings()?;
        if let Some(name) = &self.proxy_url_env {
            validate_proxy(&variable(name)?)?;
        }
        if let Some(name) = &self.authorization_env {
            validate_authorization(&variable(name)?)?;
        }
        Ok(())
    }
    /// Checks the settings alone. No variable is read.
    pub fn validate_settings(&self) -> Result<(), Error> {
        let url = Url::parse(&self.url).map_err(|_| Error::RemoteConfig)?;
        if self.url.len() > 2048
            || self.url.bytes().any(|b| b.is_ascii_whitespace())
            || self.url.contains('\\')
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !(url.scheme() == "https"
                || (self.allow_http && url.scheme() == "http")
                || (self.allow_file && url.scheme() == "file"))
            || (url.scheme() != "file" && url.host_str().is_none())
            || (url.scheme() == "file"
                && (url.to_file_path().is_err()
                    || self.authorization_env.is_some()
                    || self.proxy_url_env.is_some()))
        {
            return Err(Error::RemoteConfig);
        }
        if let Some(name) = &self.proxy_url_env {
            if ["http_proxy", "https_proxy", "all_proxy", "no_proxy"]
                .contains(&name.to_ascii_lowercase().as_str())
            {
                return Err(Error::RemoteConfig);
            }
        }
        let names = [&self.proxy_url_env, &self.authorization_env];
        if !names.into_iter().flatten().all(|name| usable_name(name)) {
            return Err(Error::RemoteConfig);
        }
        Ok(())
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
fn usable_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && !name.starts_with("GIT_")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
/// The secret in the variable `name`, which Git reads itself through `--config-env`.
fn variable(name: &str) -> Result<String, Error> {
    secret(name).map_err(|_| Error::RemoteConfig)
}
fn validate_proxy(value: &str) -> Result<(), Error> {
    let proxy = Url::parse(value).map_err(|_| Error::RemoteConfig)?;
    if value.len() > 4096
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.contains('\\')
        || !matches!(proxy.scheme(), "http" | "https" | "socks5h")
        || proxy.host_str().is_none()
        || !matches!(proxy.path(), "" | "/")
        || proxy.query().is_some()
        || proxy.fragment().is_some()
        || proxy.password() == Some("")
        || (proxy.username().is_empty() != proxy.password().is_none())
    {
        return Err(Error::RemoteConfig);
    }
    Ok(())
}
/// A complete Basic or Bearer header line.
fn validate_authorization(value: &str) -> Result<(), Error> {
    if value.len() > 8192
        || !value.bytes().all(|b| (32..=126).contains(&b))
        || value
            .strip_prefix("Authorization: Basic ")
            .or_else(|| value.strip_prefix("Authorization: Bearer "))
            .is_none_or(|token| token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()))
    {
        return Err(Error::RemoteConfig);
    }
    Ok(())
}
