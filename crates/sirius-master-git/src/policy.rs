//! Who a commit names and who signs it.
use crate::error::Error;
use serde::Deserialize;
use sirius_core::problems::{collect, Problems};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub name: String,
    pub email: String,
}
impl Default for Identity {
    fn default() -> Self {
        Self {
            name: "Sirius Master Publisher".into(),
            email: "sirius-master@localhost".into(),
        }
    }
}
impl Identity {
    fn check(&self, problems: &mut Problems) {
        let plain = |v: &str| !v.chars().any(|c| c.is_control() || matches!(c, '<' | '>'));
        problems.unless(
            !self.name.trim().is_empty() && self.name.len() <= 256 && plain(&self.name),
            "name",
            "must have 1 to 256 characters without control characters, < and >",
        );
        problems.unless(
            (1..=320).contains(&self.email.len())
                && self.email.contains('@')
                && !self.email.contains(char::is_whitespace)
                && plain(&self.email),
            "email",
            "must be an address with @ of at most 320 characters without spaces, < and >",
        );
    }
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningFormat {
    #[serde(alias = "gpg")]
    Openpgp,
    Ssh,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signing {
    pub format: SigningFormat,
    /// OpenPGP fingerprint or absolute SSH key path, never private key material.
    pub key: String,
    pub program: Option<PathBuf>,
}
impl Signing {
    fn check(&self, problems: &mut Problems) {
        match self.format {
            SigningFormat::Openpgp => problems.unless(
                (16..=64).contains(&self.key.len())
                    && self.key.bytes().all(|b| b.is_ascii_hexdigit()),
                "key",
                "must be the fingerprint of an OpenPGP key: 16 to 64 hexadecimal digits",
            ),
            SigningFormat::Ssh => problems.unless(
                self.key.len() <= 1024
                    && !self.key.contains(char::is_control)
                    && Path::new(&self.key).is_absolute(),
                "key",
                "must be the absolute path of an SSH key, at most 1024 characters",
            ),
        }
        // Git may shell-interpret a custom signing program; permit one executable path only.
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"/._-".contains(&b);
        problems.unless(
            self.program.as_ref().is_none_or(|program| {
                let text = program.to_str();
                program.is_absolute()
                    && text.is_some_and(|p| p.len() <= 1024 && p.bytes().all(plain))
            }),
            "program",
            "must be an absolute path of letters, digits, dots, underscores, hyphens and slashes",
        );
    }
}
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitPolicy {
    #[serde(default)]
    pub author: Identity,
    pub committer: Option<Identity>,
    pub signing: Option<Signing>,
}
impl CommitPolicy {
    pub fn validate(&self) -> Result<(), Error> {
        collect(|problems| self.check(problems)).map_err(|_| Error::CommitConfig)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.within("author", |problems| self.author.check(problems));
        if let Some(committer) = &self.committer {
            problems.within("committer", |problems| committer.check(problems));
        }
        if let Some(signing) = &self.signing {
            problems.within("signing", |problems| signing.check(problems));
        }
    }
    /// The `-c` options that carry this policy into every Git command.
    pub(crate) fn arguments(&self) -> Vec<OsString> {
        let committer = self.committer.as_ref().unwrap_or(&self.author);
        let mut values = vec![
            format!("author.name={}", self.author.name),
            format!("author.email={}", self.author.email),
            format!("committer.name={}", committer.name),
            format!("committer.email={}", committer.email),
        ];
        if let Some(signing) = &self.signing {
            let (format, program_key) = match signing.format {
                SigningFormat::Openpgp => ("openpgp", "gpg.openpgp.program"),
                SigningFormat::Ssh => ("ssh", "gpg.ssh.program"),
            };
            values.push(format!("gpg.format={format}"));
            values.push(format!("user.signingkey={}", signing.key));
            if let Some(program) = &signing.program {
                values.push(format!("{program_key}={}", program.display()));
            }
        }
        values
            .into_iter()
            .flat_map(|v| [OsString::from("-c"), v.into()])
            .collect()
    }
}
