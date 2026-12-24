//! The `resource_snapshot` section.
use serde::Deserialize;
use sirius_core::{family::Family, problems::Problems};
use sirius_net::{authorization::CdnAuthorization, download::Network};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSnapshotConfig {
    /// `none` (anonymous) or `basic`, validated like `master_update.cdn_authorization`.
    #[serde(default)]
    pub cdn_authorization: CdnAuthorization,
    /// Required for `basic`; must be absent for `none`.
    #[serde(default)]
    pub username_env: Option<String>,
    /// Reuse a fetched catalog `.hash` for the same root and resource version for this long.
    #[serde(default = "default_catalog_hash_ttl")]
    pub catalog_hash_ttl_seconds: u64,
    /// Connect/request timeouts, attempts and optional proxy for the `.hash` request.
    #[serde(default)]
    pub network: Network,
}
fn default_catalog_hash_ttl() -> u64 {
    60
}
impl ResourceSnapshotConfig {
    /// `credential` says whether the default CDN root has one.
    pub(super) fn check(&self, problems: &mut Problems, family: Family, credential: bool) {
        problems.unless(
            family.builds_snapshots_from_catalog(),
            "",
            "is only for HK/EN/KR; JP resource snapshots come from x-asset-version",
        );
        problems.within("network", |problems| self.network.check(problems));
        problems.range(
            "catalog_hash_ttl_seconds",
            self.catalog_hash_ttl_seconds,
            10..=300,
        );
        let (user, access) = match self.cdn_authorization {
            CdnAuthorization::Basic => (
                self.username_env.as_ref().is_some_and(|s| !s.is_empty()),
                credential,
            ),
            CdnAuthorization::None => (self.username_env.is_none(), !credential),
        };
        problems.unless(
            user,
            "username_env",
            "is needed for basic authorization and must be absent without one",
        );
        problems.unless(
            access,
            "cdn_authorization",
            "basic needs an entry of cdn_credential_env for the default CDN; none needs that there \
             is no such entry",
        );
    }
}
