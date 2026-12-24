//! Log output in memory.

use std::{
    future::Future,
    io,
    sync::{Arc, Mutex},
};
use tracing::{instrument::WithSubscriber, Dispatch};
use tracing_subscriber::fmt::MakeWriter;

/// What `work` returns, and the lines that it logs from level info on, each from its level to its last
/// field. What `work` starts in another task is not there.
pub async fn logged<T>(work: impl Future<Output = T>) -> (T, Vec<String>) {
    let logs = Capture::default();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).without_time();
    let subscriber: Dispatch = subscriber.with_writer(logs.clone()).finish().into();
    // Without a second dispatcher a parallel test without a subscriber could switch the callsite off.
    let _second = Dispatch::new(tracing_subscriber::registry());
    let result = work.with_subscriber(subscriber).await;
    let text = logs.text();
    let lines = text.lines().map(|line| line.trim_start().into()).collect();
    (result, lines)
}
/// The lines of [`logged`] for work that returns nothing.
pub async fn lines(work: impl Future<Output = ()>) -> Vec<String> {
    logged(work).await.1
}

/// The writer of a subscriber. Clones share one buffer.
#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    /// Everything written so far.
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl io::Write for Capture {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
