//! Who a commit names and who signs it.
use crate::error::Error;
use serde::Deserialize;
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
        for identity in [
            &self.author,
            self.committer.as_ref().unwrap_or(&self.author),
        ] {
            if identity.name.trim().is_empty()
                || identity.name.len() > 256
                || identity.email.is_empty()
                || identity.email.len() > 320
                || !identity.email.contains('@')
                || identity.email.chars().any(char::is_whitespace)
                || [&identity.name, &identity.email]
                    .iter()
                    .any(|v| v.chars().any(|c| c.is_control() || matches!(c, '<' | '>')))
            {
                return Err(Error::CommitConfig);
            }
        }
        if let Some(signing) = &self.signing {
            if signing.key.is_empty()
                || signing.key.len() > 1024
                || signing.key.chars().any(char::is_control)
            {
                return Err(Error::CommitConfig);
            }
            match signing.format {
                SigningFormat::Openpgp
                    if !(16..=64).contains(&signing.key.len())
                        || !signing.key.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    return Err(Error::CommitConfig)
                }
                SigningFormat::Ssh if !Path::new(&signing.key).is_absolute() => {
                    return Err(Error::CommitConfig)
                }
                _ => {}
            }
            if let Some(program) = &signing.program {
                // Git may shell-interpret a custom signing program; permit one executable path only.
                if !program.is_absolute()
                    || program.to_str().is_none_or(|p| {
                        p.len() > 1024
                            || !p
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
                    })
                {
                    return Err(Error::CommitConfig);
                }
            }
        }
        Ok(())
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
