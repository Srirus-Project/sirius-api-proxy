//! All consumers of one scope.
use super::{config::bad_config, Config, Error, Target};
use serde_json::{json, Value};
use sirius_core::{error::AppError, scope::Scope};

/// Configured consumers for one scope. Holds no publication state of its own:
/// callers supply the committed content hash they actually serve.
pub struct Targets(Vec<(String, Target)>);
impl Targets {
    /// `tokens` has one for every target of `policy`.
    pub fn new(policy: &Config, tokens: &[String], scope: Scope) -> Result<Self, AppError> {
        policy.validate_policy(&scope)?;
        if tokens.len() != policy.targets.len() {
            return Err(bad_config());
        }
        let mut targets = Vec::new();
        for (target, token) in policy.targets.iter().zip(tokens) {
            targets.push((
                target.name.clone(),
                Target::new(
                    &target.origin,
                    token,
                    scope.clone(),
                    target.regional_paths,
                    target.allow_http,
                    policy.request_timeout_ms,
                )
                .map_err(|_| {
                    AppError::Config("invalid Master notification destination or token")
                })?,
            ));
        }
        Ok(Self(targets))
    }
    /// Try every target even if another target fails. Successful targets deduplicate.
    pub async fn deliver(&mut self, hash: &str) -> Result<usize, Error> {
        let mut delivered = 0;
        let mut failed = false;
        for (name, target) in &mut self.0 {
            match target.deliver(hash).await {
                Ok(sent) => delivered += usize::from(sent),
                Err(_) => {
                    failed = true;
                    tracing::warn!(target_name = %name, "Master notification was not accepted");
                }
            }
        }
        if failed {
            Err(Error::Delivery)
        } else {
            Ok(delivered)
        }
    }
    /// Names and acknowledged content only; origins and credentials stay private.
    pub fn status(&self) -> Vec<Value> {
        self.0
            .iter()
            .map(|(name, target)| json!({"name":name,"accepted_content_sha256":target.accepted()}))
            .collect()
    }
}
