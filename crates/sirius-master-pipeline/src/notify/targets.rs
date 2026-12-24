//! All consumers of one scope.
use super::{config::bad_config, Config, Error, Target};
use crate::metrics::Notices;
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use sirius_core::{error::AppError, scope::Scope};

/// How many targets are contacted at a time. One that does not answer keeps one of these places
/// until its time is up, and the others go on in the rest.
const CONCURRENT: usize = 4;

/// Configured consumers for one scope. Holds no publication state of its own:
/// callers supply the committed content hash they actually serve.
pub struct Targets {
    named: Vec<Named>,
    notices: Notices,
}
impl Targets {
    /// `tokens` has one for every target of `policy`.
    pub fn new(policy: &Config, tokens: &[String], scope: Scope) -> Result<Self, AppError> {
        policy.validate_policy(&scope)?;
        if tokens.len() != policy.targets.len() {
            return Err(bad_config());
        }
        let mut targets = Vec::new();
        for (target, token) in policy.targets.iter().zip(tokens) {
            targets.push(Named {
                name: target.name.clone(),
                target: Target::new(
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
            });
        }
        let names = targets.iter().map(|target| target.name.as_str());
        Ok(Self {
            notices: Notices::new(scope.region, names),
            named: targets,
        })
    }
    /// Try every target even if another target fails. Successful targets deduplicate, each by the
    /// content that it accepted itself, also when the caller gives up on the others.
    pub async fn deliver(&mut self, hash: &str) -> Result<usize, Error> {
        let notices = &self.notices;
        let deliveries = self.named.iter_mut().map(|t| t.deliver(hash, notices));
        let deliveries: Vec<_> = deliveries.collect();
        let results: Vec<_> = stream::iter(deliveries)
            .buffer_unordered(CONCURRENT)
            .collect()
            .await;
        let delivered: Result<usize, Error> = results.into_iter().sum();
        delivered.map_err(|_| Error::Delivery)
    }
    /// Names and acknowledged content only; origins and credentials stay private.
    pub fn status(&self) -> Vec<Value> {
        self.named
            .iter()
            .map(|Named { name, target }| {
                json!({"name":name,"accepted_content_sha256":target.accepted()})
            })
            .collect()
    }
}

/// A target with its name in the configuration, the only thing about it that is logged.
struct Named {
    name: String,
    target: Target,
}
impl Named {
    /// How many notices were accepted: none when the target already has this content.
    async fn deliver(&mut self, hash: &str, notices: &Notices) -> Result<usize, Error> {
        let sent = self.target.deliver(hash).await;
        match &sent {
            Ok(true) => notices.sent(&self.name, true),
            Ok(false) => {}
            Err(_) => {
                notices.sent(&self.name, false);
                tracing::warn!(target = %self.name, "Master notification was not accepted");
            }
        }
        sent.map(usize::from)
    }
}
