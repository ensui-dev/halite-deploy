//! Lockout with exponential backoff: after [`FREE_FAILURES`] failures for a key (an
//! account, an address), further attempts wait 1 minute, then 2, 4, … up to 1 hour.
//! A success clears the key. Kept in memory, bounded in size.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Failures allowed before the first lockout.
pub const FREE_FAILURES: u32 = 5;
const FIRST_LOCK: Duration = Duration::from_mins(1);
const LONGEST_LOCK: Duration = Duration::from_hours(1);
/// Keys forgotten after this long without failures.
const FORGET_AFTER: Duration = Duration::from_hours(2);
const MAX_KEYS: usize = 10_000;

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    last: Instant,
    locked_until: Option<Instant>,
}

/// Failure counts per key.
#[derive(Debug, Default)]
pub struct Limiter {
    keys: HashMap<String, Entry>,
}

impl Limiter {
    /// An empty limiter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `Ok` if `key` may try now, else how long it must wait.
    ///
    /// # Errors
    /// The remaining lockout.
    pub fn check(&self, key: &str, now: Instant) -> Result<(), Duration> {
        match self.keys.get(key).and_then(|e| e.locked_until) {
            Some(until) if until > now => Err(until - now),
            _ => Ok(()),
        }
    }

    /// Records a failure; returns the lockout it started, if any.
    pub fn failure(&mut self, key: &str, now: Instant) -> Option<Duration> {
        if self.keys.len() >= MAX_KEYS {
            self.keys.retain(|_, e| now.duration_since(e.last) < FORGET_AFTER);
        }
        let e =
            self.keys.entry(key.to_owned()).or_insert(Entry { failures: 0, last: now, locked_until: None });
        e.failures = e.failures.saturating_add(1);
        e.last = now;
        if e.failures < FREE_FAILURES {
            return None;
        }
        let doublings = (e.failures - FREE_FAILURES).min(16);
        let lock = (FIRST_LOCK * 2u32.pow(doublings)).min(LONGEST_LOCK);
        e.locked_until = Some(now + lock);
        Some(lock)
    }

    /// Clears a key after a success.
    pub fn success(&mut self, key: &str) {
        self.keys.remove(key);
    }

    /// How many keys are tracked.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether no key is tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_after_free_failures_with_doubling_up_to_an_hour() {
        let mut l = Limiter::new();
        let t = Instant::now();
        for _ in 1..FREE_FAILURES {
            assert_eq!(l.failure("mario", t), None);
            assert!(l.check("mario", t).is_ok());
        }
        assert_eq!(l.failure("mario", t), Some(Duration::from_mins(1)));
        assert_eq!(l.check("mario", t), Err(Duration::from_mins(1)));
        assert!(l.check("mario", t + Duration::from_secs(61)).is_ok(), "lock expires");
        assert_eq!(l.failure("mario", t), Some(Duration::from_mins(2)));
        assert_eq!(l.failure("mario", t), Some(Duration::from_mins(4)));
        for _ in 0..20 {
            l.failure("mario", t);
        }
        assert_eq!(l.check("mario", t), Err(Duration::from_hours(1)), "capped");
        assert!(l.check("other", t).is_ok(), "keys are independent");
        l.success("mario");
        assert!(l.check("mario", t).is_ok());
        assert!(l.is_empty());
    }
}
