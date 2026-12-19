//! Keeps the proxy search from getting in the way. Every address tried takes a
//! place in the router's connection table, and a home router that runs out
//! cuts off the whole house. So new connections start at a modest rate, and
//! while they do, the user's own connection is checked: when it suffers, the
//! search stops, waits for it to recover and goes on more slowly.

use std::time::{Duration, Instant};

/// New connections per second, at most and at least.
const FASTEST: f64 = 25.0;
const SLOWEST: f64 = 4.0;
/// How often the connection is checked.
pub(super) const CHECK: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub(super) struct Pace {
    rate: f64,
    resting: bool,
    /// How long the check takes when nothing else is going on.
    usual: Duration,
    owed: f64,
    at: Instant,
}

impl Pace {
    pub fn new(usual: Duration, now: Instant) -> Pace {
        Pace { rate: FASTEST / 2.0, resting: false, usual, owed: 0.0, at: now }
    }

    /// How many connections may start now.
    pub fn take(&mut self, now: Instant) -> usize {
        let passed = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        if self.resting {
            self.owed = 0.0;
            return 0;
        }
        // No saving up: a pause must not end in a burst.
        self.owed = (self.owed + passed * self.rate).min(self.rate / 4.0 + 1.0);
        let n = self.owed.floor();
        self.owed -= n;
        n as usize
    }

    /// Takes in a check of the connection: how long it took, `None` if it
    /// failed. Returns whether all is well.
    pub fn checked(&mut self, took: Option<Duration>) -> bool {
        let well = took.is_some_and(|t| t < self.usual * 3 + Duration::from_millis(700));
        if well {
            self.rate = if self.resting { self.rate } else { (self.rate + 5.0).min(FASTEST) };
        } else if !self.resting {
            self.rate = (self.rate / 2.0).max(SLOWEST);
        }
        self.resting = !well;
        well
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn modest_rate_without_bursts() {
        let t = Instant::now();
        let mut p = Pace::new(300 * MS, t);
        let n: usize = (1..=100).map(|i| p.take(t + i * 100 * MS)).sum();
        let due = (FASTEST / 2.0 * 10.0) as usize;
        assert!((due - 5..=due).contains(&n), "half speed for 10 s, got {n}");
        assert!(p.take(t + Duration::from_secs(600)) <= 5, "a pause isn't made up for");
        for _ in 0..20 {
            p.checked(Some(300 * MS));
        }
        assert_eq!(p.rate, FASTEST);
    }

    #[test]
    fn rests_while_the_connection_suffers() {
        let t = Instant::now();
        let mut p = Pace::new(300 * MS, t);
        assert!(!p.checked(None));
        assert_eq!(p.take(t + Duration::from_secs(5)), 0);
        assert!(!p.checked(Some(Duration::from_secs(3))), "very slow counts as suffering");
        assert_eq!((p.rate, p.take(t + Duration::from_secs(9))), (FASTEST / 4.0, 0), "one spell slows it once");
        assert!(p.checked(Some(400 * MS)));
        let n: usize = (1..=50).map(|i| p.take(t + Duration::from_secs(9) + i * 100 * MS)).sum();
        let due = (FASTEST / 4.0 * 5.0) as usize;
        assert!((due - 3..=due + 1).contains(&n), "a quarter of full speed for 5 s, got {n}");
    }
}
