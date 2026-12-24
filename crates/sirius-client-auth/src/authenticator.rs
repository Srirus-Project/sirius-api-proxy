//! The decision about one token, and the memory of positive decisions.
use crate::{
    config::{invalid, Config},
    store::Store,
    token::verify,
};
use sirius_core::{
    digest::sha256,
    error::AppError,
    region::Region,
    secret::{secret, token_matches},
};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CHECKS: &str = "sirius_client_token_checks_total";

pub struct Authenticator {
    key: Vec<u8>,
    region: Region,
    store: Store,
    decisions: Decisions,
}
impl Authenticator {
    /// `protected` are this profile's other credentials; the signing key and database
    /// password must differ from all of them and from each other.
    pub fn new(config: &Config, region: Region, protected: &[String]) -> Result<Self, AppError> {
        config.validate()?;
        let key = secret(&config.signing_key_env)?;
        let password = secret(&config.database.password_env)?;
        if key.len() < 32 || key.len() > 4096 || key == password || protected.contains(&key) {
            return Err(AppError::Config(
                "client token signing key must be at least 32 bytes and distinct from other credentials",
            ));
        }
        if protected.contains(&password) {
            return Err(invalid());
        }
        metrics::describe_counter!(CHECKS, "Tokens of clients by the decision about them.");
        Ok(Self {
            key: key.into_bytes(),
            region,
            store: Store::new(&config.database)?,
            decisions: Decisions::new(
                Duration::from_secs(config.cache_seconds),
                config.cache_entries,
            ),
        })
    }
    /// 401 for malformed/unknown/incorrect tokens, 403 without a region grant,
    /// 503 when the user store cannot answer. Nothing is cached on failure.
    pub async fn authorize(&self, token: &str) -> Result<(), AppError> {
        let decision = self.decide(token).await;
        metrics::counter!(
            CHECKS,
            "region" => self.region.name(),
            "result" => decision.as_ref().map_or_else(AppError::code, |()| "ok")
        )
        .increment(1);
        decision
    }
    async fn decide(&self, token: &str) -> Result<(), AppError> {
        let claims = verify(token, &self.key, now()).ok_or(AppError::Unauthorized)?;
        let key = (claims.uid.clone(), sha256(claims.credential.as_bytes()));
        if self.decisions.contains(&key) {
            return Ok(());
        }
        let user = self.store.user(&claims.uid, self.region.name()).await?;
        let user = user.ok_or(AppError::Unauthorized)?;
        if !token_matches(&claims.credential, &user.credential) {
            return Err(AppError::Unauthorized);
        }
        if !user.granted {
            return Err(AppError::Forbidden);
        }
        self.decisions.remember(key);
        Ok(())
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn cached_entries(&self) -> usize {
        self.decisions.len()
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A user with the digest of the credential that was accepted.
type Accepted = (String, [u8; 32]);
/// Accepted clients until their expiry.
struct Decisions {
    ttl: Duration,
    capacity: usize,
    entries: Mutex<HashMap<Accepted, Instant>>,
}
impl Decisions {
    fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            ttl,
            capacity,
            entries: Default::default(),
        }
    }
    fn contains(&self, key: &Accepted) -> bool {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .get(key)
            .is_some_and(|expiry| *expiry > Instant::now())
    }
    fn remember(&self, key: Accepted) {
        if self.ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= self.capacity {
            entries.retain(|_, expiry| *expiry > now);
        }
        // Still full of live entries: skip caching rather than evicting unpredictably.
        if entries.len() < self.capacity {
            entries.insert(key, now + self.ttl);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{client_token, Database};
    use serde_json::json;
    use sirius_testkit::env::TempEnv;

    const KEY: &str = "client-signing-key-0123456789abcdef";

    /// A user store on `port` of this host, with the variables that hold its secrets.
    fn settings(port: u16) -> (Config, TempEnv, TempEnv) {
        let key = TempEnv::new("SIRIUS_CLIENT_KEY", KEY);
        let password = TempEnv::new("SIRIUS_CLIENT_DB", "client-store-password");
        let config = Config {
            signing_key_env: key.name().into(),
            cache_seconds: 60,
            cache_entries: 16,
            database: Database {
                host: "127.0.0.1".into(),
                port,
                database: "clients".into(),
                username: "reader".into(),
                password_env: password.name().into(),
                root_certificate: None,
                plaintext_loopback: true,
                timeout_seconds: 1,
                max_connections: 1,
            },
        };
        (config, key, password)
    }

    #[test]
    fn client_secrets_differ_from_each_other_and_from_every_protected_one() {
        let (config, key, password) = settings(1);
        let build = |protected: &[&str]| {
            let protected: Vec<_> = protected.iter().map(|s| s.to_string()).collect();
            Authenticator::new(&config, Region::Jp, &protected).map(|_| ())
        };
        build(&["another-secret"]).unwrap();
        assert!(build(&["another-secret", KEY]).is_err());
        assert!(build(&["client-store-password"]).is_err());
        let longest = "k".repeat(4096);
        for (secret, accepted) in [
            (&KEY[..32], true),
            (&KEY[..31], false),
            (&longest, true),
            (&format!("{longest}k"), false),
        ] {
            key.set(secret);
            assert_eq!(build(&[]).is_ok(), accepted, "{} bytes", secret.len());
        }
        key.set(KEY);
        password.set(KEY);
        assert!(build(&[]).is_err());
        drop(password);
        assert!(build(&[]).is_err());
    }

    #[tokio::test]
    async fn a_user_store_that_cannot_answer_lets_nobody_in() {
        let token = client_token(
            KEY.as_bytes(),
            json!({"alg": "HS256"}),
            json!({"uid": "u1", "credential": "c1"}),
        );
        // Takes connections and never says a word.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        for port in [1, silent.local_addr().unwrap().port()] {
            let (config, _key, _password) = settings(port);
            let clients = Authenticator::new(&config, Region::Jp, &[]).unwrap();
            let decision = |token: String| {
                let clients = &clients;
                async move {
                    let limit = Duration::from_secs(4);
                    let decision = tokio::time::timeout(limit, clients.authorize(&token)).await;
                    decision.unwrap()
                }
            };
            assert!(matches!(
                decision("a.b.c".into()).await,
                Err(AppError::Unauthorized)
            ));
            assert!(matches!(
                decision(token.clone()).await,
                Err(AppError::AuthUnavailable)
            ));
            assert_eq!(clients.cached_entries(), 0);
        }
    }

    #[tokio::test]
    async fn every_decision_is_counted_without_the_name_of_the_client() {
        let metrics = sirius_testkit::metrics::Metrics::collect();
        // Nothing listens there, so only a remembered client gets in.
        let (config, _key, _password) = settings(1);
        let clients = Authenticator::new(&config, Region::Jp, &[]).unwrap();
        clients.decisions.remember(("u1".into(), sha256(b"c1")));
        let token = |uid: &str| {
            let claims = json!({"uid": uid, "credential": "c1"});
            client_token(KEY.as_bytes(), json!({"alg": "HS256"}), claims)
        };
        for token in [token("u1"), token("u1"), token("u2"), "a.b.c".into()] {
            let _ = clients.authorize(&token).await;
        }
        assert_eq!(
            metrics.samples(""),
            [
                r#"sirius_client_token_checks_total{region="jp",result="auth_unavailable"} 1"#,
                r#"sirius_client_token_checks_total{region="jp",result="ok"} 2"#,
                r#"sirius_client_token_checks_total{region="jp",result="unauthorized"} 1"#,
            ]
        );
    }

    #[test]
    fn accepted_clients_are_forgotten_in_time_and_never_pushed_out() {
        let client = |name: &str| (name.to_owned(), [0; 32]);
        let full = Decisions::new(Duration::from_secs(3600), 2);
        for name in ["first", "second", "third"] {
            full.remember(client(name));
        }
        assert!(full.contains(&client("first")) && full.contains(&client("second")));
        assert!(!full.contains(&client("third")));
        // The same user with another credential is another client.
        assert!(!full.contains(&("first".into(), [1; 32])));

        let expired = Decisions::new(Duration::from_millis(1), 2);
        expired.remember(client("first"));
        expired.remember(client("second"));
        std::thread::sleep(Duration::from_millis(5));
        assert!(!expired.contains(&client("first")));
        // There is room again.
        expired.remember(client("third"));
        assert_eq!(expired.len(), 1);

        let disabled = Decisions::new(Duration::ZERO, 2);
        disabled.remember(client("first"));
        assert_eq!(disabled.len(), 0);
    }
}
