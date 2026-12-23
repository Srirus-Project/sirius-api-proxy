//! What Master data belongs to: one region of one environment on one platform.
use crate::region::{Platform, Region};
use serde::{Deserialize, Serialize};

/// The order of the fields is part of content hashes and database keys.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub region: Region,
    pub environment: String,
    pub platform: Platform,
}
/// `deserialize_with` for configuration scopes (`registry-serve`, `master-db-*`): like
/// [`Scope`], but the region also accepts the deprecated alias of `hk`.
pub fn config_scope<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Scope, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ConfigScope {
        #[serde(deserialize_with = "crate::region::config_region")]
        region: Region,
        environment: String,
        platform: Platform,
    }
    let scope = ConfigScope::deserialize(deserializer)?;
    Ok(Scope {
        region: scope.region,
        environment: scope.environment,
        platform: scope.platform,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scope_keeps_its_field_order_and_only_configuration_accepts_the_alias() {
        let scope: Scope = serde_json::from_value(
            json!({"platform": "Android", "environment": "release", "region": "hk"}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&scope).unwrap(),
            r#"{"region":"hk","environment":"release","platform":"Android"}"#
        );
        let alias = json!({"region": "tw", "environment": "release", "platform": "Android"});
        assert!(serde_json::from_value::<Scope>(alias.clone()).is_err());
        assert!(config_scope(alias).unwrap() == scope);
        let extra = json!({"region": "hk", "environment": "release", "platform": "Android",
            "extra": 1});
        assert!(serde_json::from_value::<Scope>(extra.clone()).is_err());
        assert!(config_scope(extra).is_err());
    }
}
