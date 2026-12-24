//! Which credentials may be the same, and what is wrong with the variables that hold them.
//!
//! A credential that opens two doors turns a leak of one into a leak of the other. Every rule
//! against that is in `rules`, and `refs` lists the credentials that a configuration names. A
//! component does not know what it must not share: it receives its own secrets, after these rules have
//! accepted them.
//!
//! A rule compares the contents of the variables. No message has one: it names the settings.
pub(super) mod refs;
mod rules;
mod secret;

use super::{Config, Profile};
use refs::{Kind, Need, SecretRef};
use rules::{Rules, Verdict};
use secret::Secret;
use sirius_core::{
    problems::{collect, gather, ConfigProblems, Problems},
    region::Region,
    secret::SecretError,
};
use sirius_http::metrics;
use sirius_internal::capability::{Capability, InternalTokens};
use sirius_registry::Backend;

/// The tokens that callers of one region present.
pub(crate) struct Inbound {
    pub public: String,
    pub internal: InternalTokens,
    /// Absent when the region answers no other node.
    pub peer: Option<String>,
}
/// The tokens that callers of a deployment present.
pub(crate) struct Accepted {
    /// In the order of the regions.
    pub regions: Vec<Inbound>,
    /// Absent when the service shows no metrics.
    pub metrics: Option<String>,
}

/// The setting that names the variable of the token for `capability` alone.
pub(crate) fn narrow(capability: Capability) -> String {
    format!("internal_token_envs.{}", capability.name())
}
/// The narrow internal tokens, the peer token and the secrets of the client authorization have
/// variables of their own.
pub(super) fn check_references(problems: &mut Problems, config: &Config) {
    const OWN: &str = "must name a variable of its own";
    let mut tokens = vec![&config.api_token_env, &config.internal_token_env];
    for (capability, variable) in config.internal_token_envs.named() {
        let setting = narrow(capability);
        problems.present(&setting, variable);
        problems.unless(!tokens.contains(&variable), &setting, OWN);
        tokens.push(variable);
    }
    if let Some(peer) = &config.peer_token_env {
        problems.present("peer_token_env", peer);
        problems.unless(!tokens.contains(&peer), "peer_token_env", OWN);
    }
    if let Some(auth) = &config.client_auth {
        let password = "client_auth.database.password_env";
        for (setting, name) in [
            ("client_auth.signing_key_env", &auth.signing_key_env),
            (password, &auth.database.password_env),
        ] {
            let shared = tokens.contains(&name) || config.peer_token_env.as_ref() == Some(name);
            problems.unless(!shared, setting, OWN);
        }
    }
}
/// Whether Git can use the variables that the remotes name. It reads them itself when it pushes,
/// so this tells an operator early.
pub(super) fn git_remotes(profiles: &[Profile<'_>]) -> Result<(), ConfigProblems> {
    collect(|problems| check_git(problems, profiles))
}
fn check_git(problems: &mut Problems, profiles: &[Profile<'_>]) {
    for Profile { path, config } in profiles {
        let git = config.master_git.as_ref();
        if let Some(remote) = git.and_then(|git| git.remote.as_ref()) {
            problems.within(path, |problems| {
                problems.within("master_git.remote", |problems| {
                    remote.check_environment(problems);
                });
            });
        }
    }
}

/// Reads every credential of a deployment, applies the rules to them and returns the inbound tokens.
/// Nothing may send a credential before this has succeeded.
pub(crate) fn separate(
    profiles: &[Profile<'_>],
    metrics: Option<&metrics::Config>,
) -> Result<Accepted, ConfigProblems> {
    let refs = refs::of_deployment(profiles, metrics);
    gather(|problems| {
        check_git(problems, profiles);
        for Profile { path, config } in profiles {
            problems.within(path, |problems| {
                check_parts(problems, config);
                if let Some(update) = &config.master_update {
                    let network = "master_update.network";
                    problems.within(network, |p| update.network.check_environment(p));
                }
            });
        }
        let secrets = read(problems, &refs);
        compare(problems, &rules::DEPLOYMENT, &refs, &secrets);
        let token = |region: Option<Region>, kind: Kind| {
            let mut all = refs.iter().zip(&secrets);
            let (_, secret) = all.find(|(r, _)| r.region == region && r.kind == kind)?;
            Some(secret.as_ref()?.value().to_owned())
        };
        let regions = profiles.iter().map(|Profile { config, .. }| {
            let region = Some(config.region);
            let narrow = config.internal_token_envs.named();
            let narrow = narrow.map(|(c, _)| Some((c, token(region, Kind::Narrow(c))?)));
            let full = token(region, Kind::Internal)?;
            Some(Inbound {
                public: token(region, Kind::Public)?,
                internal: InternalTokens::new(full, narrow.collect::<Option<_>>()?),
                peer: token(region, Kind::Peer),
            })
        });
        Some(Accepted {
            regions: regions.collect::<Option<_>>()?,
            metrics: token(None, Kind::Metrics),
        })
    })
}
/// What a command for one region reads of its credentials, beside those of the task itself.
pub(crate) fn readable(profile: &Profile<'_>) -> Result<(), ConfigProblems> {
    // The proxies and the Master database are looked at with the parts that use them.
    const READ: [Kind; 9] = [
        Kind::PlayerId,
        Kind::Account,
        Kind::SdkKey,
        Kind::SnapshotUser,
        Kind::Cache,
        Kind::Cdn,
        Kind::Node,
        Kind::ClientKey,
        Kind::ClientDatabase,
    ];
    let mut refs = refs::of_region(&profile.path, profile.config);
    refs.retain(|r| READ.contains(&r.kind));
    collect(|problems| {
        problems.within(&profile.path, |problems| {
            check_parts(problems, profile.config);
        });
        read(problems, &refs);
    })
}
/// The rules of the standalone registry, which has a configuration of its own: its tokens, the one for
/// its source and the database password all differ, and no consumer gets any of them.
pub(crate) fn registry(
    config: &sirius_registry::Config,
) -> Result<sirius_registry::Secrets, ConfigProblems> {
    let refs = refs::of_registry(config);
    gather(|problems| {
        let tokens = problems.keep("", config.secrets());
        if let Backend::Postgres { connection } = &config.backend {
            problems.within("backend.connection", |problems| {
                connection.check_environment(problems);
            });
        }
        let secrets = read(problems, &refs);
        compare(problems, &rules::REGISTRY, &refs, &secrets);
        tokens
    })
}
/// The credentials that the client authorization of the region must not have. It compares them itself.
pub(super) fn protected(config: &Config) -> Vec<String> {
    let refs = refs::of_region("", config).into_iter();
    refs.filter(|r| rules::PROTECTED.contains(&r.kind))
        .filter_map(|r| std::env::var(r.variable).ok())
        .collect()
}

/// What the client of the game and the databases ask of their variables and of the process.
fn check_parts(problems: &mut Problems, config: &Config) {
    problems.within("upstream", |problems| {
        config.upstream.check_environment(problems);
    });
    if let Some(snapshot) = &config.resource_snapshot {
        problems.within("resource_snapshot.network", |problems| {
            snapshot.network.check_environment(problems);
        });
    }
    if let Some(database) = &config.master_database {
        problems.within("master_database.connection", |problems| {
            database.connection.check_environment(problems);
        });
    }
    if let Some(auth) = &config.client_auth {
        problems.within("client_auth.database", |problems| {
            auth.database.check_environment(problems);
        });
    }
}
/// The secrets behind `refs`, in their order. Whatever the service needs at its start is a problem when
/// it is not there; the rest is only told.
fn read(problems: &mut Problems, refs: &[SecretRef]) -> Vec<Option<Secret>> {
    let contents = refs.iter().map(|r| {
        let content = sirius_core::secret::secret(&r.variable);
        let fault = match &content {
            Ok(content) => secret::fault(r.kind, content)
                .map(|rule| SecretError::refused(&r.variable, rule).to_string()),
            Err(error) => Some(error.to_string()),
        };
        match (fault, r.need) {
            // Whoever looked at it before has said so.
            (Some(_), Need::Start) if problems.concerns(&r.path) => {}
            (Some(fault), Need::Start) => problems.push(&r.path, fault),
            (Some(fault), Need::Later) => tracing::warn!(
                error_code = "credential_unavailable",
                region = r.region.map(Region::name),
                setting = r.path,
                "{fault}; what needs it will fail"
            ),
            (_, Need::Never) | (None, _) => {}
        }
        Secret::new(r.kind, content.ok()?)
    });
    contents.collect()
}
fn compare(problems: &mut Problems, rules: &Rules, refs: &[SecretRef], secrets: &[Option<Secret>]) {
    let known = refs.iter().zip(secrets);
    let known: Vec<_> = known.filter_map(|(r, s)| Some((r, s.as_ref()?))).collect();
    for (index, one) in known.iter().enumerate() {
        for other in &known[..index] {
            let (setting, same) = (&one.0.path, &other.0.path);
            match rules.judge(*one, *other) {
                Verdict::Fine => {}
                Verdict::Reused => tracing::warn!(
                    error_code = "credential_reused",
                    region = one.0.region.map(Region::name),
                    setting,
                    "holds the same credential as {same}; a leak of one is a leak of both"
                ),
                Verdict::Refused => {
                    problems.push(
                        setting,
                        format!("must not hold the same credential as {same}"),
                    );
                }
            }
        }
    }
}
