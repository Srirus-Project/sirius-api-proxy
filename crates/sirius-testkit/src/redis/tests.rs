//! The fake seen by the client that the program uses.

use super::{FakeRedis, Fault};
use redis::{
    aio::{ConnectionManager, ConnectionManagerConfig},
    cmd, Client, FromRedisValue, RedisResult,
};
use std::time::Duration;

/// A connection that never waits longer than 200 ms.
async fn connect(server: &FakeRedis) -> ConnectionManager {
    let limit = Some(Duration::from_millis(200));
    let settings = ConnectionManagerConfig::new()
        .set_number_of_retries(0)
        .set_connection_timeout(limit)
        .set_response_timeout(limit);
    let client = Client::open(server.url.as_str()).unwrap();
    ConnectionManager::new_with_config(client, settings)
        .await
        .unwrap()
}

async fn run<T: FromRedisValue>(client: &mut ConnectionManager, command: &str) -> RedisResult<T> {
    let mut words = command.split(' ');
    let mut request = cmd(words.next().unwrap());
    words.for_each(|word| {
        request.arg(word);
    });
    request.query_async(client).await
}

#[tokio::test]
async fn fake_redis_keeps_values_until_their_expiry() {
    let server = FakeRedis::start().await;
    let mut client = connect(&server).await;
    let _: () = run(&mut client, "SET kept 0123456789").await.unwrap();
    let _: () = run(&mut client, "SET short abc PX 200").await.unwrap();
    for (command, expected) in [
        ("GET kept", "0123456789"),
        ("GETRANGE kept 0 3", "0123"),
        ("GETRANGE kept 4 100", "456789"),
        ("GETRANGE kept 20 100", ""),
        ("GETRANGE missing 0 3", ""),
    ] {
        let value: String = run(&mut client, command).await.unwrap();
        assert_eq!(value, expected, "{command}");
    }
    assert_eq!(server.get("short").unwrap(), b"abc");
    assert!(server.time_to_live("short").unwrap() <= Duration::from_millis(200));
    let remaining = |key| format!("PTTL {key}");
    assert_eq!(run::<i64>(&mut client, &remaining("kept")).await, Ok(-1));
    assert_eq!(run::<i64>(&mut client, &remaining("missing")).await, Ok(-2));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(run::<i64>(&mut client, &remaining("short")).await, Ok(-2));
    assert_eq!(server.get("short"), None);
    // A pipeline is answered in order, and a value from the test is as good as one from a client.
    server.set("given", "from the test", None);
    let values: Vec<Option<String>> = redis::pipe()
        .cmd("GET")
        .arg("given")
        .cmd("GET")
        .arg("missing")
        .query_async(&mut client)
        .await
        .unwrap();
    assert_eq!(values, [Some("from the test".into()), None]);
    let unknown = run::<()>(&mut client, "FLUSHALL").await.unwrap_err();
    assert!(!unknown.is_io_error() && !unknown.is_timeout());
    let commands = server.commands();
    assert_eq!(commands[0], "SET kept 0123456789");
    assert_eq!(commands[1], "SET short abc PX 200");
    assert_eq!(commands.last().unwrap(), "FLUSHALL");
}

#[tokio::test]
async fn fake_redis_fails_on_demand_and_recovers() {
    let server = FakeRedis::start().await;
    let mut client = connect(&server).await;
    let _: () = run(&mut client, "SET key value").await.unwrap();
    for fault in [Fault::Refusing, Fault::Silent, Fault::Disconnected] {
        server.fail(fault);
        let error = run::<String>(&mut client, "GET key").await.unwrap_err();
        assert_eq!(error.is_timeout(), fault == Fault::Silent, "{error}");
        assert_eq!(
            error.is_io_error() && !error.is_timeout(),
            fault == Fault::Disconnected,
            "{error}"
        );
        server.recover();
        // The first command after a lost connection still fails, it only starts a new one.
        let restored = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(value) = run::<String>(&mut client, "GET key").await {
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        assert_eq!(restored.await.unwrap(), "value", "{fault:?}");
    }
}

#[tokio::test]
async fn a_silent_fake_redis_answers_later_and_a_dropped_one_is_gone() {
    let server = FakeRedis::start().await;
    let client = Client::open(server.url.as_str()).unwrap();
    // This connection waits without a limit.
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    server.fail(Fault::Silent);
    let pending = tokio::spawn(async move {
        let value: RedisResult<Option<String>> =
            cmd("GET").arg("key").query_async(&mut connection).await;
        (value, connection)
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!pending.is_finished());
    server.set("key", "late", None);
    server.recover();
    let (value, mut connection) = pending.await.unwrap();
    assert_eq!(value.unwrap().unwrap(), "late");

    drop(server);
    let gone: RedisResult<String> = cmd("GET").arg("key").query_async(&mut connection).await;
    assert!(gone.unwrap_err().is_io_error());
    assert!(client.get_multiplexed_async_connection().await.is_err());
}
