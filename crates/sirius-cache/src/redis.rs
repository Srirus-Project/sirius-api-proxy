//! Entries on a Redis server that several processes may share. Every operation has a deadline, and
//! a failure is a miss.
use crate::entry::{decode, Cached};
use redis::{
    aio::{ConnectionManager, ConnectionManagerConfig},
    FromRedisValue,
};
use sirius_core::{error::AppError, secret::secret};
use std::time::Duration;

/// Keys per pipelined read in [`Redis::first`].
const CHUNK: usize = 4;

pub(crate) struct Redis {
    connection: ConnectionManager,
    namespace: String,
    max_entry_bytes: usize,
    timeout: Duration,
}
impl Redis {
    /// Connects with the first command, not here.
    pub(crate) fn new(
        url_env: &str,
        namespace: String,
        max_entry_bytes: usize,
        timeout: Duration,
    ) -> Result<Self, AppError> {
        let secret = secret(url_env)?;
        let url = url::Url::parse(&secret).map_err(|_| AppError::Config("invalid Redis URL"))?;
        if !matches!(url.scheme(), "redis" | "rediss")
            || url.host_str().is_none()
            || url.fragment().is_some()
            || url.query().is_some()
        {
            return Err(AppError::Config(
                "Redis URL must use redis or rediss without query/fragment",
            ));
        }
        let client =
            redis::Client::open(secret).map_err(|_| AppError::Config("invalid Redis URL"))?;
        let policy = ConnectionManagerConfig::new()
            .set_number_of_retries(0)
            .set_connection_timeout(Some(timeout))
            .set_response_timeout(Some(timeout));
        Ok(Self {
            connection: ConnectionManager::new_lazy_with_config(client, policy)
                .map_err(|_| AppError::Config("invalid Redis client configuration"))?,
            namespace,
            max_entry_bytes,
            timeout,
        })
    }
    pub(crate) async fn get(&self, key: &str) -> Option<Cached> {
        let bytes: Vec<u8> = self
            .within_deadline(self.read(key).query_async(&mut self.connection.clone()))
            .await?;
        self.accept(&bytes)
    }
    /// The first retained entry among `keys`, in order. Reads use pipelines of at most [`CHUNK`]
    /// bounded GETRANGEs (never MGET, which has no per-value bound), each under the operation
    /// timeout, and stop at the first chunk with an entry or a failure.
    pub(crate) async fn first(&self, keys: &[String]) -> Option<Cached> {
        for chunk in keys.chunks(CHUNK) {
            let mut pipe = redis::pipe();
            for key in chunk {
                pipe.add_command(self.read(key));
            }
            let values: Vec<Vec<u8>> = self
                .within_deadline(pipe.query_async(&mut self.connection.clone()))
                .await?;
            if let Some(cached) = values.iter().find_map(|bytes| self.accept(bytes)) {
                return Some(cached);
            }
        }
        None
    }
    /// The server removes the entry after `keep_ms`.
    pub(crate) async fn put(&self, key: &str, bytes: Vec<u8>, keep_ms: u64) {
        let mut command = redis::cmd("SET");
        command
            .arg(self.name(key))
            .arg(bytes)
            .arg("PX")
            .arg(keep_ms);
        let _: Option<()> = self
            .within_deadline(command.query_async(&mut self.connection.clone()))
            .await;
    }
    fn name(&self, key: &str) -> String {
        format!("{}:{key}", self.namespace)
    }
    /// Bounded GETRANGE prevents an oversized externally-written entry from being fetched.
    fn read(&self, key: &str) -> redis::Cmd {
        let mut command = redis::cmd("GETRANGE");
        command.arg(self.name(key)).arg(0).arg(self.max_entry_bytes);
        command
    }
    /// The range ends one byte after the bound, so a longer value shows by its length.
    fn accept(&self, bytes: &[u8]) -> Option<Cached> {
        (bytes.len() <= self.max_entry_bytes)
            .then(|| decode(bytes))
            .flatten()
    }
    async fn within_deadline<T: FromRedisValue>(
        &self,
        operation: impl std::future::Future<Output = redis::RedisResult<T>>,
    ) -> Option<T> {
        tokio::time::timeout(self.timeout, operation)
            .await
            .ok()?
            .ok()
    }
}
