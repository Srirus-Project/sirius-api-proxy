//! Values with an expiry, and the commands that read and write them.

use super::protocol::Answer;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Store(HashMap<Vec<u8>, Value>);

struct Value {
    bytes: Vec<u8>,
    expires: Option<Instant>,
}

impl Store {
    pub(super) fn set(&mut self, key: Vec<u8>, bytes: Vec<u8>, expiry: Option<Duration>) {
        let expires = expiry.map(|expiry| Instant::now() + expiry);
        self.0.insert(key, Value { bytes, expires });
    }
    pub(super) fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.value(key).map(|value| value.bytes.as_slice())
    }
    /// The remaining time of an existing key.
    pub(super) fn expiry(&self, key: &[u8]) -> Option<Option<Duration>> {
        let expires = self.value(key)?.expires;
        Some(expires.map(|at| at.saturating_duration_since(Instant::now())))
    }
    fn value(&self, key: &[u8]) -> Option<&Value> {
        let value = self.0.get(key)?;
        value
            .expires
            .is_none_or(|at| at > Instant::now())
            .then_some(value)
    }

    pub(super) fn execute(&mut self, command: &[Vec<u8>]) -> Answer {
        let words: Vec<&[u8]> = command.iter().map(Vec::as_slice).collect();
        match words[..] {
            [b"GET", key] => Answer::Bulk(self.get(key).map(<[u8]>::to_vec)),
            [b"GETRANGE", key, start, end] => match (number(start), number(end)) {
                (Some(start), Some(end)) => {
                    // The end is inclusive. A missing key is an empty string.
                    let bytes = self.get(key).unwrap_or_default();
                    let end = bytes.len().min(end.saturating_add(1));
                    Answer::Bulk(Some(bytes.get(start..end).unwrap_or_default().to_vec()))
                }
                _ => Answer::Error("the fake knows no such range"),
            },
            [b"SET", key, value] => {
                self.set(key.into(), value.into(), None);
                Answer::Ok
            }
            [b"SET", key, value, b"PX", expiry] => match number(expiry) {
                Some(expiry @ 1..) => {
                    let expiry = Duration::from_millis(expiry as u64);
                    self.set(key.into(), value.into(), Some(expiry));
                    Answer::Ok
                }
                _ => Answer::Error("invalid expire time in 'set' command"),
            },
            [b"PTTL", key] => Answer::Integer(match self.expiry(key) {
                None => -2,
                Some(None) => -1,
                Some(Some(remaining)) => remaining.as_millis() as i64,
            }),
            _ => Answer::Error("the fake does not know this command"),
        }
    }
}

fn number(word: &[u8]) -> Option<usize> {
    std::str::from_utf8(word).ok()?.parse().ok()
}
