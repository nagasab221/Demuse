//! How long extracting still takes. Bytes cost time and so does every file,
//! however small, and an archive says beforehand how much there is of both.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What a file is taken to cost, in seconds, until it's known better.
const FILE: f64 = 0.001;
const MB: f64 = 1048576.0;

#[derive(Default)]
pub struct Pace {
    /// Megabytes, files and seconds of stretches in which something came.
    seen: VecDeque<(f64, f64, f64)>,
    open: (f64, f64, f64),
    /// Seconds for a megabyte, and for a file.
    cost: (f64, f64),
    since: f64,
    speed: f64,
    left: Option<f64>,
    still: f64,
}

impl Pace {
    /// This much came in the last `secs`, and this much is still to come.
    pub fn add(&mut self, bytes: u64, files: u64, secs: f64, to_come: (u64, u64)) {
        self.since += secs;
        self.still = if bytes == 0 && files == 0 { self.still + secs } else { 0.0 };
        // Over a few seconds: disks write in bursts.
        let share = 1.0 - (-secs / self.since.min(5.0)).exp();
        self.speed += (bytes as f64 / secs - self.speed) * share;
        let o = &mut self.open;
        *o = (o.0 + bytes as f64 / MB, o.1 + files as f64, o.2 + secs);
        if o.2 >= 1.0 && (o.0 >= 1.0 || o.1 >= 1.0) {
            self.seen.push_back(std::mem::take(o));
            if self.seen.len() > 300 {
                self.seen.pop_front();
            }
            self.learn();
        }
        // The first seconds only fill the memory.
        if self.since < 3.0 || self.seen.len() < 2 {
            return;
        }
        let new = to_come.0 as f64 / MB * self.cost.0 + to_come.1 as f64 * self.cost.1;
        self.left = Some(match self.left {
            // It counts down like a clock, and only drifts to a new estimate.
            Some(l) => {
                let l = (l - secs).max(0.0);
                l + (new - l) * (1.0 - (-secs / 4.0).exp())
            }
            None => new,
        });
    }

    /// Finds the two costs that explain best how long everything took. Each
    /// round moves them to where they'd have to be; the sum always fits.
    fn learn(&mut self) {
        let n = self.seen.len();
        let all: Vec<_> = self.seen.iter().enumerate().map(|(i, s)| (0.985f64.powi((n - 1 - i) as i32), *s)).chain([(1.0, (0.0, 20.0, 20.0 * FILE))]).collect();
        let sum = |f: &dyn Fn(&(f64, f64, f64)) -> f64| all.iter().map(|(w, s)| w * f(s)).sum::<f64>();
        let (mb, files, secs) = (sum(&|s| s.0).max(1e-6), sum(&|s| s.1), sum(&|s| s.2));
        let mut c = (secs / mb, FILE);
        for _ in 0..200 {
            let off = |s: &(f64, f64, f64)| s.2 / (s.0 * c.0 + s.1 * c.1).max(1e-9);
            c = (c.0 * sum(&|s| s.0 * off(s)) / mb, c.1 * sum(&|s| s.1 * off(s)) / files);
        }
        self.cost = c;
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Seconds to go, once there's something to tell from.
    pub fn left(&self) -> Option<f64> {
        self.left
    }

    /// Nothing has come for a while.
    pub fn still(&self) -> bool {
        self.still >= 3.0
    }
}

/// A download's speed the way it's shown: over long enough that a proxy that
/// comes or goes doesn't make it jump, but quick to start and to stop.
#[derive(Default)]
pub struct Gauge {
    seen: VecDeque<(Instant, u64)>,
    speed: f64,
}

impl Gauge {
    const OVER: Duration = Duration::from_secs(8);
    const STILL: Duration = Duration::from_secs(3);

    /// `total` has come in all until `now`.
    pub fn add(&mut self, now: Instant, total: u64) -> f64 {
        let s = &mut self.seen;
        // Before it started doesn't count.
        if self.speed == 0.0 && s.back().is_some_and(|b| b.1 != total) {
            s.drain(..s.len() - 1);
        }
        s.push_back((now, total));
        while s.len() > 2 && now.duration_since(s[0].0) > Self::OVER {
            s.pop_front();
        }
        let still = s.iter().rev().take_while(|x| x.1 == total).last().is_none_or(|x| now.duration_since(x.0) >= Self::STILL);
        let (from, had) = s[0];
        let span = now.duration_since(from).as_secs_f64();
        self.speed = if still || span <= 0.0 { 0.0 } else { total.saturating_sub(had) as f64 / span };
        self.speed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shown_speed_is_steady_and_quick() {
        let (mut g, from) = (Gauge::default(), Instant::now());
        let (mut at, mut total) = (0, 0);
        let mut tick = |bytes: u64| { at += 500; total += bytes; g.add(from + Duration::from_millis(at), total) };
        for _ in 0..20 { assert_eq!(tick(0), 0.0) }
        assert!((tick(500_000) - 1e6).abs() < 1.0, "the wait before doesn't count");
        // As free proxies do it.
        let all: Vec<f64> = (0..40).map(|i| tick([700_000, 100_000, 900_000, 300_000][i % 4])).skip(16).collect();
        let (low, high) = all.iter().fold((f64::MAX, 0f64), |(l, h), s| (l.min(*s), h.max(*s)));
        assert!(low > 850_000.0 && high < 1_150_000.0, "{low} {high}");
        // A gap of two seconds isn't the end, and three are.
        for _ in 0..4 { assert!(tick(0) > 0.0) }
        tick(0);
        assert_eq!((tick(0), tick(0)), (0.0, 0.0));
        assert!(tick(500_000) > 900_000.0, "and on it goes");
    }

    /// Plays an extraction of these files on a disk with these costs, and says
    /// how far off the time left was at each fifth of the way.
    fn play(files: &[u64], per_mb: f64, per_file: f64, uneven: bool) -> Vec<(f64, f64)> {
        let whole: f64 = files.iter().map(|b| *b as f64 / MB * per_mb + per_file).sum();
        let size: u64 = files.iter().sum();
        let (mut p, mut r) = (Pace::default(), fastrand::Rng::with_seed(1));
        // Work done so far, in seconds of an even disk.
        let (mut work, mut t) = (0.0, 0.0);
        let (mut i, mut start, mut bytes, mut ended) = (0, 0.0, 0u64, (0u64, 0u64));
        let mut out = vec![];
        while work < whole - 0.5 {
            work += 0.5 * if uneven { r.f64() * 2.0 } else { 1.0 };
            t += 0.5;
            while i < files.len() && start + files[i] as f64 / MB * per_mb + per_file <= work {
                start += files[i] as f64 / MB * per_mb + per_file;
                bytes += files[i];
                i += 1;
            }
            let part = if i < files.len() { (((work - start) / per_mb * MB).max(0.0) as u64).min(files[i]) } else { 0 };
            let now = (bytes + part, i as u64);
            p.add(now.0 - ended.0, now.1 - ended.1, 0.5, (size - now.0, files.len() as u64 - now.1));
            ended = now;
            if let Some(l) = p.left() {
                out.push((t / whole, (l - (whole - work)) / whole));
            }
        }
        out
    }

    fn worst(v: &[(f64, f64)], from: f64) -> f64 {
        v.iter().filter(|x| x.0 >= from).map(|x| x.1.abs()).fold(0.0, f64::max)
    }

    #[test]
    fn small_files_are_reckoned_with() {
        // Large and small ones by turns, as games have them, on a slow disk
        // where a file costs as much as half a megabyte.
        let mixed: Vec<u64> = (0..60).flat_map(|n| std::iter::once(40 << 20).chain((0..if n % 3 == 0 { 300 } else { 20 }).map(|_| 9_000))).collect();
        assert!(worst(&play(&mixed, 0.05, 0.02, false), 0.2) < 0.1);
        assert!(worst(&play(&mixed, 0.05, 0.02, true), 0.3) < 0.15);
        // By size alone it would be nearly over when all the small ones come.
        let late: Vec<u64> = [vec![100 << 20; 10], vec![8_000; 200], vec![100 << 20; 10], vec![8_000; 6000]].concat();
        assert!(worst(&play(&late, 0.05, 0.02, false), 0.3) < 0.12);
        // And only bytes matter if there's only one file.
        assert!(worst(&play(&[4 << 30], 0.05, 0.02, true), 0.2) < 0.12);
    }

    #[test]
    fn a_break_is_not_the_beginning() {
        let mut p = Pace::default();
        for i in 0..40 { p.add(10 << 20, 1, 0.5, ((400 - i * 10) << 20, 100)) }
        let (before, was) = (p.left().unwrap(), p.speed());
        assert!(!p.still() && (was - 2097152.0 * 10.0).abs() < 1e5);
        for _ in 0..14 { p.add(0, 0, 0.5, (0, 100)) }
        assert!(p.still() && p.left().unwrap() < before);
        p.add(10 << 20, 1, 0.5, (0, 90));
        assert!(!p.still());
    }
}
