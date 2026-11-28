//! Reconnect delays: exponential from a minimum to a maximum, with jitter so many
//! agents don't reconnect in lockstep after a control-plane restart.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Exponential backoff with "equal jitter": each delay is between half and all of
/// the current step, and the step doubles up to the maximum.
#[derive(Debug, Clone)]
pub struct Backoff {
    min: Duration,
    max: Duration,
    step: Duration,
    rng: u64,
}

impl Backoff {
    /// Starts at `min`, never exceeds `max`.
    #[must_use]
    pub fn new(min: Duration, max: Duration) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let seed = u64::from(nanos) ^ (u64::from(std::process::id()) << 32) | 1;
        Self { min, max: max.max(min), step: min, rng: seed }
    }

    /// The next delay to wait, then doubles the step (up to the maximum).
    pub fn next_delay(&mut self) -> Duration {
        let half = self.step / 2;
        let spread = u64::try_from(half.as_nanos()).unwrap_or(u64::MAX);
        let jitter = if spread == 0 { 0 } else { self.random() % (spread + 1) };
        let delay = half + Duration::from_nanos(jitter);
        self.step = (self.step * 2).min(self.max);
        delay
    }

    /// Goes back to the minimum (after a connection that stayed up long enough).
    pub fn reset(&mut self) {
        self.step = self.min;
    }

    /// Waits the full maximum next time (e.g. after the control plane refused this agent).
    pub fn jump_to_max(&mut self) {
        self.step = self.max;
    }

    /// xorshift64: plenty for jitter, not for anything secret.
    fn random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn grows_to_the_maximum_and_stays_there() {
        let mut b = Backoff::new(S, 60 * S);
        let mut steps = Vec::new();
        for _ in 0..10 {
            let d = b.next_delay();
            steps.push(d);
            assert!(d <= 60 * S);
        }
        assert!(steps[0] >= S / 2 && steps[0] <= S, "{:?}", steps[0]);
        assert!(steps[9] >= 30 * S, "{:?}", steps[9]);
    }

    #[test]
    fn each_delay_is_between_half_and_all_of_its_step() {
        let mut b = Backoff::new(S, 60 * S);
        let mut step = S;
        for _ in 0..12 {
            let d = b.next_delay();
            assert!(d >= step / 2 && d <= step, "{d:?} for step {step:?}");
            step = (step * 2).min(60 * S);
        }
    }

    #[test]
    fn reset_and_jump() {
        let mut b = Backoff::new(S, 60 * S);
        for _ in 0..5 {
            b.next_delay();
        }
        b.reset();
        assert!(b.next_delay() <= S);
        b.jump_to_max();
        assert!(b.next_delay() >= 30 * S);
    }

    #[test]
    fn jitter_varies() {
        let mut b = Backoff::new(60 * S, 60 * S);
        let delays: std::collections::BTreeSet<_> = (0..20).map(|_| b.next_delay()).collect();
        assert!(delays.len() > 10);
    }
}
