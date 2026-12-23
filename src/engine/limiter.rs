//! One speed limit shared by every connection, and a crawl to fall back to.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Bytes per second in snail mode, for everything together.
pub const SNAIL: u64 = 30 * 1024;

#[derive(Debug)]
pub struct Limiter {
    /// Bytes per second; 0 means no limit.
    rate: AtomicU64,
    /// Bytes that may pass now (negative: owed) and when that was true.
    bucket: Mutex<(f64, Instant)>,
    snail: AtomicBool,
    changed: Mutex<Option<Instant>>,
    /// Everything that was paid for so far.
    paid: AtomicU64,
}

impl Limiter {
    pub fn new(rate: u64) -> Limiter {
        Limiter { rate: rate.into(), bucket: Mutex::new((0.0, Instant::now())), snail: false.into(), changed: Mutex::new(None), paid: 0.into() }
    }

    /// In snail mode every connection stays open and gets a little.
    pub fn set(&self, rate: u64, snail: bool) {
        let rate = if snail { SNAIL } else { rate };
        self.snail.store(snail, Ordering::Relaxed);
        if self.rate.swap(rate, Ordering::Relaxed) == rate {
            return;
        }
        *self.changed.lock().unwrap() = Some(Instant::now());
        // Forget old debt, so loosening a limit works at once.
        *self.bucket.lock().unwrap() = (0.0, Instant::now());
    }

    /// How many of the last speeds, taken every half a second and each the mean
    /// of three, tell what's to come: none from before the limit changed.
    pub fn telling(&self, of: usize) -> usize {
        let since = self.changed.lock().unwrap().map_or(f64::MAX, |t| t.elapsed().as_secs_f64());
        of.min(((since - 3.0).max(0.0) * 2.0) as usize)
    }

    pub fn snail(&self) -> bool {
        self.snail.load(Ordering::Relaxed)
    }

    /// How much to read at a time, so that all connections get their turn.
    pub fn step(&self) -> usize {
        if self.snail() { 4 * 1024 } else { 32 * 1024 }
    }

    /// Bytes per second, 0 for no limit.
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    pub fn paid(&self) -> u64 {
        self.paid.load(Ordering::Relaxed)
    }

    /// Accounts for bytes that came some other way, so that what goes through
    /// [`pay`](Self::pay) leaves room for them.
    pub fn debit(&self, n: u64) {
        let rate = self.rate() as f64;
        if rate == 0.0 || n == 0 {
            return;
        }
        let mut b = self.bucket.lock().unwrap();
        let now = Instant::now();
        b.0 = (b.0 + now.duration_since(b.1).as_secs_f64() * rate).min(rate * 0.25);
        b.1 = now;
        // Nobody has to wait longer than a moment for it.
        b.0 = (b.0 - n as f64).max(-rate);
    }

    pub fn on(&self) -> bool {
        self.rate.load(Ordering::Relaxed) > 0
    }

    /// Accounts for `n` bytes just read, then waits until they're paid for.
    /// Not reading meanwhile is what slows the sender down.
    pub fn pay(&self, n: usize, cancel: &AtomicBool) {
        self.paid.fetch_add(n as u64, Ordering::Relaxed);
        let mut due = n as f64;
        loop {
            let rate = self.rate.load(Ordering::Relaxed) as f64;
            if rate == 0.0 || cancel.load(Ordering::Relaxed) {
                return;
            }
            let wait = {
                let mut b = self.bucket.lock().unwrap();
                let now = Instant::now();
                // At most a quarter second of unused allowance is kept.
                b.0 = (b.0 + now.duration_since(b.1).as_secs_f64() * rate).min(rate * 0.25);
                b.1 = now;
                b.0 -= std::mem::take(&mut due);
                -b.0 / rate
            };
            if wait <= 0.0 {
                return;
            }
            std::thread::sleep(Duration::from_secs_f64(wait.min(0.1)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_the_rate_across_threads() {
        let l = Limiter::new(4_000_000);
        let stop = AtomicBool::new(false);
        let t = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| (0..50).for_each(|_| l.pay(16_000, &stop)));
            }
        });
        // 6.4 MB at 4 MB/s is 1.6 s.
        let secs = t.elapsed().as_secs_f64();
        assert!((1.4..2.0).contains(&secs), "{secs}");
        l.set(0, false);
        let t = Instant::now();
        l.pay(100_000_000, &stop);
        assert!(t.elapsed() < Duration::from_millis(50));
    }
}
