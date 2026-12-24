//! A Redis server inside the test process, with failures on demand.
//!
//! It knows the few commands of the response cache and of its tests, and answers every other one
//! with an error. A test of the real server's behaviour still needs the real server.

mod protocol;
mod store;

use protocol::{read_command, Answer};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use store::Store;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::{JoinHandle, JoinSet},
};

/// What is wrong with the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// It is gone: open connections end when the test next awaits something, new ones at once.
    Disconnected,
    /// It takes commands but does not answer. It answers them after [`FakeRedis::recover`].
    Silent,
    /// It answers every command with an error.
    Refusing,
}

/// A running server. It ends, with its connections, together with this value.
pub struct FakeRedis {
    pub url: String,
    state: Arc<Mutex<State>>,
    fault: watch::Sender<Option<Fault>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct State {
    store: Store,
    commands: Vec<String>,
}

impl FakeRedis {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}/", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let (fault, faults) = watch::channel(None);
        let shared = state.clone();
        let task = tokio::spawn(async move {
            // Dropped with this task, which ends all of them.
            let mut connections = JoinSet::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let (state, mut faults, mut gone) =
                    (shared.clone(), faults.clone(), faults.clone());
                connections.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = gone.wait_for(|fault| *fault == Some(Fault::Disconnected)) => {}
                        _ = serve(socket, &state, &mut faults) => {}
                    }
                });
            }
        });
        Self {
            url,
            state,
            fault,
            task,
        }
    }
    /// Applies from the next answer on, also to commands that are on their way.
    pub fn fail(&self, fault: Fault) {
        self.fault.send_replace(Some(fault));
    }
    /// Works again, with the values from before the failure.
    pub fn recover(&self) {
        self.fault.send_replace(None);
    }
    /// Every command it has carried out, with its arguments. Left out are the `CLIENT` commands
    /// that open a connection.
    pub fn commands(&self) -> Vec<String> {
        self.state().commands.clone()
    }
    pub fn set(&self, key: &str, value: impl Into<Vec<u8>>, expiry: Option<Duration>) {
        let mut state = self.state();
        state.store.set(key.into(), value.into(), expiry);
    }
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.state().store.get(key.as_bytes()).map(<[u8]>::to_vec)
    }
    /// How long the server will keep `key`, if it has an expiry.
    pub fn time_to_live(&self, key: &str) -> Option<Duration> {
        self.state().store.expiry(key.as_bytes()).flatten()
    }
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl Drop for FakeRedis {
    fn drop(&mut self) {
        // The task ends a moment later. Nothing is answered until then.
        self.fail(Fault::Disconnected);
        self.task.abort();
    }
}

/// Answers the commands of one connection, in order, until the client ends it.
async fn serve(
    mut socket: TcpStream,
    state: &Mutex<State>,
    faults: &mut watch::Receiver<Option<Fault>>,
) -> Option<()> {
    let (reader, mut writer) = socket.split();
    let mut reader = BufReader::new(reader);
    loop {
        let command = read_command(&mut reader).await?;
        let fault = *faults
            .wait_for(|fault| *fault != Some(Fault::Silent))
            .await
            .ok()?;
        let answer = match fault {
            None => state.lock().unwrap().execute(&command),
            Some(Fault::Refusing) => Answer::Error("the fake refuses every command"),
            Some(_) => return None,
        };
        writer.write_all(&answer.encode()).await.ok()?;
    }
}

impl State {
    fn execute(&mut self, command: &[Vec<u8>]) -> Answer {
        let words: Vec<_> = command.iter().map(|w| String::from_utf8_lossy(w)).collect();
        if words[0] == "CLIENT" {
            return Answer::Ok;
        }
        self.commands.push(words.join(" "));
        self.store.execute(command)
    }
}

#[cfg(test)]
mod tests;
