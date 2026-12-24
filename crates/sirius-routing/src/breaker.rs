//! The passive circuit breaker of one node. Nothing is sent to find out about its health: the calls
//! that it fails count, and enough of them in a row keep it out of the choice for a while.
use std::{sync::Mutex, time::Duration};
use tokio::time::Instant;

pub(crate) struct Breaker {
    /// Failures in a row that start a cooldown.
    threshold: u32,
    cooldown: Duration,
    health: Mutex<Health>,
}
#[derive(Default)]
struct Health {
    failures: u32,
    open_until: Option<Instant>,
    probing: bool,
}
/// What the next call meets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// It is admitted.
    Closed,
    /// It is refused.
    Open,
    /// The cooldown is over: it is the probe, or refused as long as another one is.
    HalfOpen,
}
/// What an operator sees of a breaker.
pub(crate) struct Status {
    pub phase: Phase,
    pub failures: u32,
    pub probing: bool,
    /// Zero without a cooldown and when the next call becomes the probe.
    pub cooldown_remaining: Duration,
}
/// Admits one call. A probe that ends without a result, because its caller went away, gives its
/// place to the next call.
pub(crate) struct Permit<'a> {
    breaker: &'a Breaker,
    probe: bool,
}
/// A health change worth an operator log line; logged after the health lock is released.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Transition {
    None,
    CooldownStarted,
    ProbeFailed,
    Recovered,
}
impl Breaker {
    pub fn new(threshold: u32, cooldown: Duration) -> Self {
        Self {
            threshold,
            cooldown,
            health: Mutex::default(),
        }
    }
    pub fn cooldown(&self) -> Duration {
        self.cooldown
    }
    /// Nothing during a cooldown. After it, one call at a time as a probe.
    pub fn admit(&self) -> Option<Permit<'_>> {
        let mut health = self.health.lock().ok()?;
        if let Some(until) = health.open_until {
            if until > Instant::now() || health.probing {
                return None;
            }
            health.probing = true;
        }
        Some(Permit {
            breaker: self,
            probe: health.open_until.is_some(),
        })
    }
    pub fn status(&self) -> Status {
        let health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let cooldown_remaining = health.open_until.map_or(Duration::ZERO, |until| {
            until.saturating_duration_since(Instant::now())
        });
        Status {
            phase: match health.open_until {
                None => Phase::Closed,
                Some(_) if health.probing || cooldown_remaining.is_zero() => Phase::HalfOpen,
                Some(_) => Phase::Open,
            },
            failures: health.failures,
            probing: health.probing,
            cooldown_remaining,
        }
    }
}
impl Permit<'_> {
    /// Records how the call went for the node: `failed` is its own fault, not a refusal by the game.
    pub fn finish(self, failed: bool) -> Transition {
        let Ok(mut health) = self.breaker.health.lock() else {
            return Transition::None;
        };
        if failed {
            health.failures = health.failures.saturating_add(1);
            if health.failures >= self.breaker.threshold {
                let cooling = health.open_until.is_some();
                health.open_until = Some(Instant::now() + self.breaker.cooldown);
                return match (self.probe, cooling) {
                    (true, _) => Transition::ProbeFailed,
                    (false, false) => Transition::CooldownStarted,
                    (false, true) => Transition::None,
                };
            }
            Transition::None
        } else {
            health.failures = 0;
            if health.open_until.take().is_some() {
                Transition::Recovered
            } else {
                Transition::None
            }
        }
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if self.probe {
            if let Ok(mut health) = self.breaker.health.lock() {
                health.probing = false;
            }
        }
    }
}
