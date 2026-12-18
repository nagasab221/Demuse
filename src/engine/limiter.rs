//! One speed limit shared by every connection.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Limiter {
    /// Bytes per second; 0 means no limit.
    rate: AtomicU64,
    /// Bytes that may pass now (negative: owed) and when that was true.
    bucket: Mutex<(f64, Instant)>,
}

impl Limiter {
    pub fn new(rate: u64) -> Limiter {
        Limiter { rate: rate.into(), bucket: Mutex::new((0.0, Instant::now())) }
    }

    pub fn set(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
        // Forget old debt, so loosening a limit works at once.
        *self.bucket.lock().unwrap() = (0.0, Instant::now());
    }

    pub fn on(&self) -> bool {
        self.rate.load(Ordering::Relaxed) > 0
    }

    /// Accounts for `n` bytes just read, then waits until they're paid for.
    /// Not reading meanwhile is what slows the sender down.
    pub fn pay(&self, n: usize, cancel: &AtomicBool) {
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
        l.set(0);
        let t = Instant::now();
        l.pay(100_000_000, &stop);
        assert!(t.elapsed() < Duration::from_millis(50));
    }
}
