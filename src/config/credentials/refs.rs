//! Every credential that a configuration names, with the setting that names it. A setting that is
//! missing here is missing in every rule, so a test compares this list with the documents that have
//! all keys.
use super::narrow;
use crate::config::{Config, Profile};
use sirius_core::region::Region;
use sirius_http::metrics;
use sirius_internal::capability::Capability;
use sirius_registry::Backend;

/// What a credential is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Opens the public routes.
    Public,
    /// Opens the internal routes, and in a registry those of the owner.
    Internal,
    /// Opens one of the internal routes.
    Narrow(Capability),
    /// Opens the routes for other nodes.
    Peer,
    /// Opens `/metrics`.
    Metrics,
    /// Verifies the tokens of clients.
    ClientKey,
    /// The database with the clients.
    ClientDatabase,
    /// Sent to another node.
    Node,
    /// Sent to an asset updater.
    Updater,
    /// Sent to the owner of the Master data.
    Owner,
    /// Sent to a consumer of the Master data.
    Consumer,
    /// The header line for the Git remote.
    Git,
    /// The address of the Git proxy, which can hold a password.
    GitProxy,
    /// The database with the Master data.
    Database,
    /// The password for a CDN root.
    Cdn,
    CdnUser,
    CdnProxy,
    SnapshotUser,
    SnapshotProxy,
    MasterKey,
    MasterIv,
    /// Says who an account is. No secret, and any two may be equal.
    PlayerId,
    /// The credential of a game account.
    Account,
    SdkKey,
    /// The header for the proxy in front of the game.
    GameProxy,
    /// The address of an HTTP proxy, which cannot hold a credential.
    ProxyAddress,
    /// The address of the cache, which can hold a password.
    Cache,
}
/// When the service cannot do without the variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Need {
    Start,
    /// Something fails later, or works without it.
    Later,
    /// Nothing in this configuration reads it.
    Never,
}
/// One variable that a configuration names.
pub(crate) struct SecretRef {
    /// The setting, such as `regions.hk.api_token_env`. Entries for CDN roots share one, because
    /// the log takes no URLs.
    pub path: String,
    /// None for what the whole process has once.
    pub region: Option<Region>,
    pub kind: Kind,
    pub variable: String,
    pub need: Need,
}

/// Collects the credentials of one region, or those without one.
struct Refs<'a> {
    path: &'a str,
    region: Option<Region>,
    found: Vec<SecretRef>,
}
impl<'a> Refs<'a> {
    fn new(path: &'a str, region: Option<Region>) -> Self {
        Self {
            path,
            region,
            found: Vec::new(),
        }
    }
    fn add(&mut self, setting: &str, kind: Kind, variable: &str, need: Need) {
        let separator = if self.path.is_empty() { "" } else { "." };
        let path = format!("{}{separator}{setting}", self.path);
        // Several CDN roots may have one credential.
        let mut found = self.found.iter();
        if found.any(|r| r.path == path && r.variable == variable) {
            return;
        }
        self.found.push(SecretRef {
            path,
            region: self.region,
            kind,
            variable: variable.into(),
            need,
        });
    }
    fn start(&mut self, setting: &str, kind: Kind, variable: &str) {
        self.add(setting, kind, variable, Need::Start);
    }
    fn optional(&mut self, setting: &str, kind: Kind, variable: &Option<String>) {
        if let Some(variable) = variable {
            self.start(setting, kind, variable);
        }
    }
    fn tokens<'b>(
        &mut self,
        section: &str,
        kind: Kind,
        variables: impl IntoIterator<Item = &'b String>,
    ) {
        for (index, variable) in variables.into_iter().enumerate() {
            let setting = format!("{section}.targets[{index}].token_env");
            self.start(&setting, kind, variable);
        }
    }
    /// The variables of the proxy that `section` names, with the kind of the header for it.
    fn proxy(
        &mut self,
        section: &str,
        address: &Option<String>,
        header: &Option<String>,
        kind: Kind,
    ) {
        let setting = format!("{section}.proxy_url_env");
        self.optional(&setting, Kind::ProxyAddress, address);
        let setting = format!("{section}.proxy_authorization_env");
        self.optional(&setting, kind, header);
    }
    fn finish(self) -> Vec<SecretRef> {
        self.found
    }
}

/// The credentials of a service with these regions, whose `metrics` are at the root.
pub(crate) fn of_deployment(
    profiles: &[Profile<'_>],
    metrics: Option<&metrics::Config>,
) -> Vec<SecretRef> {
    let regions = profiles.iter();
    let mut found: Vec<_> = regions.flat_map(|p| of_region(&p.path, p.config)).collect();
    if let Some(metrics) = metrics {
        let mut process = Refs::new("", None);
        process.start("metrics.token_env", Kind::Metrics, &metrics.token_env);
        found.extend(process.finish());
    }
    found
}
/// The credentials of a region whose settings are at `path`.
pub(crate) fn of_region(path: &str, c: &Config) -> Vec<SecretRef> {
    let mut refs = Refs::new(path, Some(c.region));
    refs.start("api_token_env", Kind::Public, &c.api_token_env);
    refs.start("internal_token_env", Kind::Internal, &c.internal_token_env);
    for (capability, variable) in c.internal_token_envs.named() {
        refs.start(&narrow(capability), Kind::Narrow(capability), variable);
    }
    refs.optional("peer_token_env", Kind::Peer, &c.peer_token_env);
    let variables = c.asset_dispatch.iter().flat_map(|d| &d.targets);
    let variables = variables.map(|t| &t.token_env);
    refs.tokens("asset_dispatch", Kind::Updater, variables);
    let variables = c.node_routing.iter().flat_map(|r| &r.targets);
    let variables = variables.map(|t| &t.token_env);
    refs.tokens("node_routing", Kind::Node, variables);
    if let Some(sync) = &c.master_sync {
        refs.start("master_sync.token_env", Kind::Owner, &sync.token_env);
    }
    let variables = c.master_notify.iter().flat_map(|n| &n.targets);
    let variables = variables.map(|t| &t.token_env);
    refs.tokens("master_notify", Kind::Consumer, variables);
    if let Some(remote) = c.master_git.as_ref().and_then(|git| git.remote.as_ref()) {
        let header = "master_git.remote.authorization_env";
        refs.optional(header, Kind::Git, &remote.authorization_env);
        let address = "master_git.remote.proxy_url_env";
        refs.optional(address, Kind::GitProxy, &remote.proxy_url_env);
    }
    if let Some(database) = &c.master_database {
        let variable = &database.connection.password_env;
        let setting = "master_database.connection.password_env";
        refs.start(setting, Kind::Database, variable);
    }
    if let Some(auth) = &c.client_auth {
        let key = &auth.signing_key_env;
        refs.start("client_auth.signing_key_env", Kind::ClientKey, key);
        let password = &auth.database.password_env;
        let setting = "client_auth.database.password_env";
        refs.start(setting, Kind::ClientDatabase, password);
    }
    game(&mut refs, c);
    refs.finish()
}
/// What the game, its accounts and its CDN take.
fn game(refs: &mut Refs<'_>, c: &Config) {
    refs.optional("player_id_env", Kind::PlayerId, &c.player_id_env);
    let credential = &c.player_credential_env;
    refs.optional("player_credential_env", Kind::Account, credential);
    for (index, account) in c.accounts.iter().enumerate() {
        let setting = |key| format!("accounts[{index}].{key}");
        refs.optional(
            &setting("player_id_env"),
            Kind::PlayerId,
            &account.player_id_env,
        );
        refs.optional(
            &setting("credential_env"),
            Kind::Account,
            &account.credential_env,
        );
    }
    if let Some(login) = &c.global_login {
        // The accounts alone decide whether there is a client for the SDK.
        let mut accounts = c.accounts.iter();
        let need = match accounts.any(|a| a.global_identity_file.is_some()) {
            true => Need::Start,
            false => Need::Never,
        };
        let variable = &login.sdk_app_key_env;
        refs.add("global_login.sdk_app_key_env", Kind::SdkKey, variable, need);
    }
    let (url, header) = (
        &c.upstream.proxy_url_env,
        &c.upstream.proxy_authorization_env,
    );
    refs.proxy("upstream", url, header, Kind::GameProxy);
    if let sirius_cache::Config::Redis { url_env, .. } = &c.response_cache {
        refs.start("response_cache.url_env", Kind::Cache, url_env);
    }
    for variable in c.cdn_credential_env.values() {
        refs.add("cdn_credential_env", Kind::Cdn, variable, Need::Later);
    }
    if let Some(update) = &c.master_update {
        let user = &update.username_env;
        refs.optional("master_update.username_env", Kind::CdnUser, user);
        let key = &update.key_hex_env;
        refs.start("master_update.key_hex_env", Kind::MasterKey, key);
        let iv = &update.iv_hex_env;
        refs.start("master_update.iv_hex_env", Kind::MasterIv, iv);
        let (url, header) = (
            &update.network.proxy_url_env,
            &update.network.proxy_authorization_env,
        );
        refs.proxy("master_update.network", url, header, Kind::CdnProxy);
    }
    if let Some(snapshot) = &c.resource_snapshot {
        if let Some(variable) = &snapshot.username_env {
            let setting = "resource_snapshot.username_env";
            refs.add(setting, Kind::SnapshotUser, variable, Need::Later);
        }
        let (url, header) = (
            &snapshot.network.proxy_url_env,
            &snapshot.network.proxy_authorization_env,
        );
        let section = "resource_snapshot.network";
        refs.proxy(section, url, header, Kind::SnapshotProxy);
    }
}

/// The credentials of a standalone registry.
pub(crate) fn of_registry(c: &sirius_registry::Config) -> Vec<SecretRef> {
    let mut refs = Refs::new("", None);
    refs.start("token_env", Kind::Public, &c.token_env);
    if let Some(owner) = &c.owner {
        let variable = &owner.internal_token_env;
        refs.start("owner.internal_token_env", Kind::Internal, variable);
        let capability = Capability::MasterNotify;
        let setting = format!("owner.{}", narrow(capability));
        let variable = &owner.internal_token_envs.master_notify;
        refs.optional(&setting, Kind::Narrow(capability), variable);
        if let Some(source) = &owner.source {
            refs.start("owner.source.token_env", Kind::Owner, &source.token_env);
        }
    }
    let variables = c.notify.iter().flat_map(|n| &n.targets);
    let variables = variables.map(|t| &t.token_env);
    refs.tokens("notify", Kind::Consumer, variables);
    if let Some(metrics) = &c.metrics {
        refs.start("metrics.token_env", Kind::Metrics, &metrics.token_env);
    }
    if let Backend::Postgres { connection } = &c.backend {
        let setting = "backend.connection.password_env";
        refs.start(setting, Kind::Database, &connection.password_env);
    }
    refs.finish()
}
