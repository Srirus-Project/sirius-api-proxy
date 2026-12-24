//! Which credentials may be the same.
//!
//! A credential that opens two doors turns a leak of one into a leak of the other. Every rule
//! against that is here, together with the error that an operator sees. A component does not know
//! what it must not share: it receives its own secrets, after these rules have accepted them.
//!
//! A rule compares the contents of the variables. Of the credentials that belong to somebody else
//! an unset one is passed over: whoever needs it reports it.
use super::Config;
use sirius_core::{error::AppError, region::Region, secret::secret};
use sirius_http::metrics;

/// The tokens that callers of one region present.
pub(crate) struct Inbound {
    pub public: String,
    pub internal: String,
    /// Absent when the region answers no other node.
    pub peer: Option<String>,
}

/// The peer token has a variable of its own.
pub(super) fn peer_reference(config: &Config) -> Result<(), AppError> {
    if config.peer_token_env.as_ref().is_some_and(|v| {
        v.is_empty() || v == &config.api_token_env || v == &config.internal_token_env
    }) {
        return Err(AppError::Config(
            "peer token must have an independent environment reference",
        ));
    }
    Ok(())
}
/// So do the secrets of the client authorization.
pub(super) fn client_references(
    config: &Config,
    auth: &sirius_client_auth::Config,
) -> Result<(), AppError> {
    if [&config.api_token_env, &config.internal_token_env]
        .into_iter()
        .chain(&config.peer_token_env)
        .any(|name| name == &auth.signing_key_env || name == &auth.database.password_env)
    {
        return Err(AppError::Config(
            "client authorization secrets need independent environment references",
        ));
    }
    Ok(())
}
/// Whether Git can use the variables that the remotes name. It reads them itself when it pushes,
/// so this tells an operator early.
pub(crate) fn git_remotes(configs: &[&Config]) -> Result<(), AppError> {
    let remotes = configs
        .iter()
        .filter_map(|c| c.master_git.as_ref()?.remote.as_ref());
    for remote in remotes {
        remote
            .validate()
            .map_err(|_| AppError::Config("invalid Master Git remote configuration"))?;
    }
    Ok(())
}

/// The tokens that callers of a deployment present.
pub(crate) struct Accepted {
    /// In the order of the regions.
    pub regions: Vec<Inbound>,
    /// Absent when the service shows no metrics.
    pub metrics: Option<String>,
}

/// Applies every rule to all regions of a deployment and returns the inbound tokens. Nothing may send
/// a credential before this has succeeded.
pub(crate) fn separate(
    configs: &[&Config],
    metrics: Option<&metrics::Config>,
) -> Result<Accepted, AppError> {
    let mut inbound = administrative(configs)?;
    peers(configs, &mut inbound)?;
    updaters(configs, &inbound)?;
    let nodes = other_nodes(configs, &inbound)?;
    owners(configs, &inbound, &nodes)?;
    notifications(configs)?;
    git(configs)?;
    databases(configs)?;
    let metrics = metrics.map(|c| scraper(c, configs)).transpose()?;
    Ok(Accepted {
        regions: inbound,
        metrics,
    })
}

/// An API bearer must not acquire internal privileges in any configured region.
fn administrative(configs: &[&Config]) -> Result<Vec<Inbound>, AppError> {
    let mut inbound = Vec::new();
    for c in configs {
        let public = secret(&c.api_token_env)?;
        let internal = secret(&c.internal_token_env)?;
        if public.trim().is_empty() || internal.trim().is_empty() {
            return Err(AppError::Config("tokens must not be blank"));
        }
        inbound.push(Inbound {
            public,
            internal,
            peer: None,
        });
    }
    if inbound
        .iter()
        .any(|a| inbound.iter().any(|b| a.public == b.internal))
    {
        return Err(AppError::Config(
            "API and internal tokens must be distinct across all regions",
        ));
    }
    Ok(inbound)
}
/// Reads the peer tokens into `inbound`. Each is for one region and for nothing else.
fn peers(configs: &[&Config], inbound: &mut [Inbound]) -> Result<(), AppError> {
    for (c, tokens) in configs.iter().zip(inbound.iter_mut()) {
        tokens.peer = c.peer_token_env.as_ref().map(|n| secret(n)).transpose()?;
    }
    for (index, token) in inbound
        .iter()
        .enumerate()
        .filter_map(|(i, t)| Some((i, t.peer.as_ref()?)))
    {
        if token.bytes().any(|b| b.is_ascii_whitespace())
            || opens_api(inbound, token)
            || inbound
                .iter()
                .enumerate()
                .any(|(i, other)| i != index && other.peer.as_ref() == Some(token))
            || configs.iter().any(|c| held(cdn(c).chain(game(c)), token))
        {
            return Err(AppError::Config("peer tokens must be region-scoped and distinct from API/internal/game/CDN credentials"));
        }
    }
    Ok(())
}
/// What this service sends to the asset updaters. All of them may have the same token.
fn updaters(configs: &[&Config], inbound: &[Inbound]) -> Result<(), AppError> {
    for name in configs.iter().flat_map(|c| updater(c)) {
        let token = secret(name)?;
        if opens_peer(inbound, &token)
            || opens_api(inbound, &token)
            || configs.iter().any(|c| held(cdn(c), &token))
        {
            return Err(AppError::Config(
                "asset updater token must be distinct from API/internal/CDN credentials",
            ));
        }
    }
    Ok(())
}
/// What this node sends to others that serve the same region. Within a region they may all take
/// the token that this node takes itself. Returns the tokens.
fn other_nodes(configs: &[&Config], inbound: &[Inbound]) -> Result<Vec<String>, AppError> {
    let mut outgoing: Vec<(Region, String)> = Vec::new();
    for c in configs {
        for name in nodes(c) {
            let token = secret(name)?;
            if opens_api(inbound, &token)
                || configs.iter().zip(inbound).any(|(other, tokens)| {
                    other.region != c.region && tokens.peer.as_ref() == Some(&token)
                })
                || outgoing
                    .iter()
                    .any(|(region, value)| *region != c.region && value == &token)
                || configs
                    .iter()
                    .any(|other| held(cdn(other).chain(game(other)).chain(updater(other)), &token))
            {
                return Err(AppError::Config("outgoing peer tokens must be region scoped and distinct from administrative/game/CDN/updater credentials"));
            }
            outgoing.push((c.region, token));
        }
    }
    Ok(outgoing.into_iter().map(|(_, token)| token).collect())
}
/// What this service sends to the owner of the Master data. That may be the API token: the owner
/// takes it on its public routes.
fn owners(configs: &[&Config], inbound: &[Inbound], nodes: &[String]) -> Result<(), AppError> {
    for sync in configs.iter().filter_map(|c| c.master_sync.as_ref()) {
        let token = secret(&sync.token_env)?;
        if inbound.iter().any(|t| token == t.internal)
            || opens_peer(inbound, &token)
            || nodes.contains(&token)
            || configs
                .iter()
                .any(|c| held(cdn(c).chain(game(c)).chain(updater(c)), &token))
        {
            return Err(AppError::Config("Master owner read token must be distinct from administrative/peer/game/CDN/updater credentials"));
        }
    }
    Ok(())
}
/// What this service sends to the consumers of the Master data.
pub(crate) fn notifications(configs: &[&Config]) -> Result<(), AppError> {
    let protected = protected(configs);
    let mut outgoing: Vec<(Region, String)> = Vec::new();
    for c in configs {
        for name in consumers(c) {
            let token = secret(name)?;
            if protected.contains(&token)
                || outgoing
                    .iter()
                    .any(|(region, value)| *region != c.region && value == &token)
            {
                return Err(AppError::Config("Master notification tokens must be region-scoped and distinct from local API/internal/peer/game/CDN/sync/updater credentials"));
            }
            outgoing.push((c.region, token));
        }
    }
    Ok(())
}
/// What Git sends to its remote. The rule sees the token or the password inside the header, not
/// just the header.
pub(crate) fn git(configs: &[&Config]) -> Result<(), AppError> {
    let mut protected = protected(configs);
    for name in configs.iter().flat_map(|c| consumers(c)) {
        protected.push(secret(name)?);
    }
    let mut seen: Vec<(Region, Vec<String>)> = Vec::new();
    for c in configs {
        let Some(name) = git_authorization(c) else {
            continue;
        };
        let parts = authorization_parts(&secret(name)?)?;
        if parts.iter().any(|p| protected.contains(p))
            || seen.iter().any(|(region, previous)| {
                *region != c.region && parts.iter().any(|p| previous.contains(p))
            })
        {
            return Err(AppError::Config(
                "Master Git credentials must be distinct from all other service scopes",
            ));
        }
        seen.push((c.region, parts));
    }
    Ok(())
}
/// The password of the publishing database. The regions may share one.
pub(crate) fn databases(configs: &[&Config]) -> Result<(), AppError> {
    let protected = known_to_others(configs)?;
    for database in configs.iter().filter_map(|c| c.master_database.as_ref()) {
        database.connection.options().map_err(|_| {
            AppError::Config("Master database credentials or transport configuration unavailable")
        })?;
        if protected.contains(&secret(&database.connection.password_env)?) {
            return Err(AppError::Config("Master database password must be distinct from API/game/CDN/peer/notification/Git credentials"));
        }
    }
    Ok(())
}
/// The token of whoever collects the metrics. It opens nothing else, and no other credential opens
/// the metrics, also none of those that the rules above leave alone.
fn scraper(config: &metrics::Config, configs: &[&Config]) -> Result<String, AppError> {
    let token = config.token()?;
    let mut others = Vec::new();
    for c in configs {
        let mut names: Vec<&String> = Vec::new();
        names.extend(c.master_database.iter().map(|d| &d.connection.password_env));
        if let Some(auth) = &c.client_auth {
            names.extend([&auth.signing_key_env, &auth.database.password_env]);
        }
        names.extend(c.global_login.iter().map(|login| &login.sdk_app_key_env));
        if let Some(snapshot) = &c.resource_snapshot {
            names.extend(&snapshot.username_env);
            names.extend(&snapshot.network.proxy_authorization_env);
        }
        others.extend(names.into_iter().filter_map(|n| std::env::var(n).ok()));
        if let sirius_cache::Config::Redis { url_env, .. } = &c.response_cache {
            let url = std::env::var(url_env).ok();
            others.extend(url.and_then(|url| url_password(&url).ok().flatten()));
        }
    }
    if known_to_others(configs)?.contains(&token) || with_parts(others).contains(&token) {
        return Err(AppError::Config(
            "the metrics token must be distinct from every other credential of the service",
        ));
    }
    Ok(token)
}
/// What no password of a database may be: [`protected`] and the credentials for consumers and Git, with
/// their parts.
fn known_to_others(configs: &[&Config]) -> Result<Vec<String>, AppError> {
    let mut protected = protected(configs);
    for c in configs {
        for name in consumers(c) {
            protected.push(secret(name)?);
        }
        if let Some(name) = git_authorization(c) {
            protected.extend(authorization_parts(&secret(name)?)?);
        }
        if let Some(name) = git_proxy(c) {
            protected.extend(url_password(&secret(name)?)?);
        }
    }
    Ok(with_parts(protected))
}
/// Adds what is a credential by itself inside those of `values` that are for an `Authorization` header.
fn with_parts(mut values: Vec<String>) -> Vec<String> {
    for value in values.clone() {
        let header = if value.starts_with("Authorization: ") {
            value
        } else {
            format!("Authorization: {value}")
        };
        if let Ok(parts) = authorization_parts(&header) {
            values.extend(parts);
        }
    }
    values
}
/// The credentials of `configs` that are for one purpose each: neither a consumer, nor a Git
/// remote, a database or the client authorization may have one of them.
pub(super) fn protected(configs: &[&Config]) -> Vec<String> {
    let mut protected = Vec::new();
    for c in configs {
        let mut names: Vec<&String> = vec![&c.api_token_env, &c.internal_token_env];
        names.extend(&c.peer_token_env);
        names.extend(cdn(c).chain(game(c)));
        names.extend(c.master_sync.iter().map(|s| &s.token_env));
        names.extend(updater(c).chain(nodes(c)));
        names.extend(&c.upstream.proxy_authorization_env);
        if let Some(update) = &c.master_update {
            names.extend(&update.username_env);
            names.extend([&update.key_hex_env, &update.iv_hex_env]);
            names.extend(&update.network.proxy_authorization_env);
        }
        protected.extend(names.into_iter().filter_map(|n| std::env::var(n).ok()));
    }
    protected
}

/// The rules of the standalone registry, which has a configuration of its own: its tokens, the one for
/// its source and the database password all differ, and no consumer gets any of them.
pub(crate) fn registry(
    config: &sirius_registry::Config,
    secrets: &sirius_registry::Secrets,
) -> Result<(), AppError> {
    let mut own = vec![secrets.token.clone()];
    own.extend(secrets.internal.clone());
    own.extend(secrets.source.clone());
    own.extend(secrets.metrics.clone());
    if let sirius_registry::Backend::Postgres { connection } = &config.backend {
        own.push(secret(&connection.password_env)?);
    }
    if !distinct(&own) || secrets.consumers.iter().any(|token| own.contains(token)) {
        return Err(AppError::Config(
            "invalid standalone registry configuration",
        ));
    }
    Ok(())
}

pub(crate) fn distinct<T: PartialEq>(values: &[T]) -> bool {
    values
        .iter()
        .enumerate()
        .all(|(i, v)| !values[..i].contains(v))
}

fn opens_api(inbound: &[Inbound], token: &str) -> bool {
    inbound
        .iter()
        .any(|t| token == t.public || token == t.internal)
}
fn opens_peer(inbound: &[Inbound], token: &str) -> bool {
    inbound.iter().any(|t| t.peer.as_deref() == Some(token))
}
/// Whether one of the variables holds `token`.
fn held<'a>(mut names: impl Iterator<Item = &'a String>, token: &str) -> bool {
    names.any(|name| std::env::var(name).is_ok_and(|value| value == token))
}

// The variables of one region by purpose.
fn cdn(config: &Config) -> impl Iterator<Item = &String> {
    config.cdn_credential_env.values()
}
fn game(config: &Config) -> impl Iterator<Item = &String> {
    let accounts = config.accounts.iter();
    config
        .player_credential_env
        .iter()
        .chain(accounts.filter_map(|a| a.credential_env.as_ref()))
}
fn updater(config: &Config) -> impl Iterator<Item = &String> {
    let targets = config.asset_dispatch.iter().flat_map(|d| &d.targets);
    targets.map(|t| &t.token_env)
}
fn nodes(config: &Config) -> impl Iterator<Item = &String> {
    let targets = config.node_routing.iter().flat_map(|r| &r.targets);
    targets.map(|t| &t.token_env)
}
fn consumers(config: &Config) -> impl Iterator<Item = &String> {
    let targets = config.master_notify.iter().flat_map(|n| &n.targets);
    targets.map(|t| &t.token_env)
}
fn git_authorization(config: &Config) -> Option<&String> {
    let remote = config.master_git.as_ref()?.remote.as_ref()?;
    remote.authorization_env.as_ref()
}
fn git_proxy(config: &Config) -> Option<&String> {
    let remote = config.master_git.as_ref()?.remote.as_ref()?;
    remote.proxy_url_env.as_ref()
}

/// An `Authorization` header line with everything in it that is a credential by itself.
fn authorization_parts(value: &str) -> Result<Vec<String>, AppError> {
    let bad = || AppError::Config("invalid Master Git authorization");
    let mut parts = vec![value.to_owned()];
    if let Some(token) = value.strip_prefix("Authorization: Bearer ") {
        parts.push(token.into());
    } else if let Some(token) = value.strip_prefix("Authorization: Basic ") {
        use base64::Engine;
        parts.push(token.into());
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(token)
            .map_err(|_| bad())?;
        let decoded = String::from_utf8(decoded).map_err(|_| bad())?;
        let (_, password) = decoded.split_once(':').ok_or_else(bad)?;
        if password.is_empty() {
            return Err(bad());
        }
        parts.push(password.into());
        parts.push(decoded);
    } else {
        return Err(bad());
    }
    Ok(parts)
}
/// The password in a URL, as the service behind it receives it.
fn url_password(url: &str) -> Result<Option<String>, AppError> {
    let bad = || AppError::Config("invalid Git proxy configuration");
    let url = url::Url::parse(url).map_err(|_| bad())?;
    let Some(password) = url.password() else {
        return Ok(None);
    };
    let encoded = format!(
        "password={}",
        password.replace('+', "%2B").replace('&', "%26")
    );
    let (_, decoded) = url::form_urlencoded::parse(encoded.as_bytes())
        .next()
        .ok_or_else(bad)?;
    Ok(Some(decoded.into_owned()))
}
