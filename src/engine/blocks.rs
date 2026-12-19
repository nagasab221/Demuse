//! Which parts of a file are done, being fetched, or still free.
//!
//! A file is cut into 256 KB blocks. A connection claims a run of blocks and
//! ticks them off one at a time, so losing it costs one block at most. When
//! nothing is free any more, a fast connection takes over half of what the
//! slowest one still has to do, so one bad proxy can't hold up a file's end.

use std::time::{Duration, Instant};

pub const BLOCK: u64 = 256 * 1024;

const FREE: u8 = 0;
const TAKEN: u8 = 1;
const DONE: u8 = 2;

#[derive(Debug)]
struct Run {
    id: u64,
    start: usize,
    next: usize,
    end: usize,
    since: Instant,
    touched: Instant,
}

impl Run {
    fn secs_left(&self, now: Instant) -> f64 {
        let spent = now.duration_since(self.since).as_secs_f64().max(0.1);
        let did = (self.next - self.start) as f64;
        // Nothing finished yet: assume the next block comes any moment, so
        // the estimate only grows as it keeps us waiting.
        (self.end - self.next) as f64 * spent / did.max(0.5)
    }
}

/// A run of blocks one connection is going to fetch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Claim {
    pub id: u64,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug)]
pub struct Blocks {
    state: Vec<u8>,
    runs: Vec<Run>,
    next_id: u64,
    done: usize,
}

impl Blocks {
    pub fn new(size: u64) -> Blocks {
        Blocks { state: vec![FREE; size.div_ceil(BLOCK) as usize], runs: vec![], next_id: 1, done: 0 }
    }

    /// Restores saved progress; a bitmap of the wrong length is ignored.
    pub fn restore(size: u64, bits: &[u8]) -> Blocks {
        let mut b = Blocks::new(size);
        if bits.len() == b.state.len().div_ceil(8) {
            for (i, s) in b.state.iter_mut().enumerate() {
                if bits[i / 8] >> (i % 8) & 1 == 1 {
                    *s = DONE;
                    b.done += 1;
                }
            }
        }
        b
    }

    pub fn bitmap(&self) -> Vec<u8> {
        let mut out = vec![0; self.state.len().div_ceil(8)];
        for (i, _) in self.state.iter().enumerate().filter(|(_, s)| **s == DONE) {
            out[i / 8] |= 1 << (i % 8);
        }
        out
    }

    pub fn has(&self, block: usize) -> bool {
        self.state.get(block) == Some(&DONE)
    }

    pub fn len(&self) -> usize {
        self.state.len()
    }

    pub fn is_empty(&self) -> bool {
        self.state.is_empty()
    }

    pub fn complete(&self) -> bool {
        self.done == self.state.len()
    }

    pub fn done_bytes(&self, size: u64) -> u64 {
        let mut n = self.done as u64 * BLOCK;
        if self.state.last() == Some(&DONE) {
            n -= self.state.len() as u64 * BLOCK - size;
        }
        n
    }

    /// Takes up to `max` blocks in a row.
    pub fn claim(&mut self, max: usize, now: Instant) -> Option<Claim> {
        let (start, end) = match self.state.iter().position(|s| *s == FREE) {
            Some(start) => {
                let free = self.state[start..].iter().take(max.max(1)).take_while(|s| **s == FREE).count();
                (start, start + free)
            }
            None => self.take_over(now)?,
        };
        self.state[start..end].iter_mut().filter(|s| **s == FREE).for_each(|s| *s = TAKEN);
        let id = self.next_id;
        self.next_id += 1;
        self.runs.push(Run { id, start, next: start, end, since: now, touched: now });
        Some(Claim { id, start, end })
    }

    fn slowest(&self, now: Instant) -> Option<usize> {
        (0..self.runs.len())
            .filter(|&i| {
                let r = &self.runs[i];
                match r.end.saturating_sub(r.next) {
                    0 => false,
                    // A lone last block is fetched again alongside each time it
                    // has kept us waiting: it's small, and one dead proxy
                    // shouldn't hold up a whole file.
                    1 => {
                        let mut on_it = self.runs.iter().filter(|o| (o.next..o.end).contains(&r.next));
                        on_it.clone().count() < 4 && on_it.all(|o| now.duration_since(o.touched) > Duration::from_secs(4))
                    }
                    _ => r.secs_left(now) > 3.0,
                }
            })
            .max_by(|&a, &b| self.runs[a].secs_left(now).total_cmp(&self.runs[b].secs_left(now)))
    }

    fn take_over(&mut self, now: Instant) -> Option<(usize, usize)> {
        let i = self.slowest(now)?;
        let r = &mut self.runs[i];
        if r.end - r.next == 1 {
            return Some((r.next, r.end));
        }
        let mid = r.next + (r.end - r.next).div_ceil(2);
        let end = std::mem::replace(&mut r.end, mid);
        Some((mid, end))
    }

    pub fn has_work(&self, now: Instant) -> bool {
        self.state.contains(&FREE) || self.slowest(now).is_some()
    }

    /// Marks a block as written. Returns whether the claim goes on.
    pub fn finish(&mut self, id: u64, block: usize, now: Instant) -> bool {
        if self.state[block] != DONE {
            self.state[block] = DONE;
            self.done += 1;
        }
        match self.runs.iter_mut().find(|r| r.id == id) {
            Some(r) => {
                r.next = block + 1;
                r.touched = now;
                r.next < r.end
            }
            None => false,
        }
    }

    /// Gives back whatever a claim didn't finish.
    pub fn release(&mut self, id: u64) {
        let Some(i) = self.runs.iter().position(|r| r.id == id) else { return };
        let r = self.runs.swap_remove(i);
        for b in r.next..r.end {
            if self.state[b] == TAKEN && !self.runs.iter().any(|o| (o.next..o.end).contains(&b)) {
                self.state[b] = FREE;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_cover_everything_once() {
        let size = BLOCK * 10 + 5;
        let mut b = Blocks::new(size);
        let now = Instant::now();
        let mut seen = vec![0; b.len()];
        while let Some(c) = b.claim(4, now) {
            for i in c.start..c.end {
                seen[i] += 1;
                b.finish(c.id, i, now);
            }
            b.release(c.id);
        }
        assert!(b.complete() && seen.iter().all(|n| *n == 1));
        assert_eq!(b.done_bytes(size), size);
        let again = Blocks::restore(size, &b.bitmap());
        assert!(again.complete());
        assert!(!Blocks::restore(size * 9, &b.bitmap()).complete());
    }

    #[test]
    fn released_blocks_come_back() {
        let mut b = Blocks::new(BLOCK * 8);
        let now = Instant::now();
        let c = b.claim(8, now).unwrap();
        assert!(b.finish(c.id, 0, now));
        b.release(c.id);
        let c = b.claim(99, now).unwrap();
        assert_eq!((c.start, c.end), (1, 8));
    }

    #[test]
    fn fast_connections_take_over_slow_tails() {
        let mut b = Blocks::new(BLOCK * 8);
        let t0 = Instant::now();
        let slow = b.claim(8, t0).unwrap();
        assert!(b.claim(8, t0).is_none(), "too early to judge");
        let t = t0 + Duration::from_secs(10);
        let fast = b.claim(8, t).unwrap();
        assert_eq!((fast.start, fast.end), (4, 8));
        for i in 4..8 {
            b.finish(fast.id, i, t);
        }
        b.release(fast.id);
        for i in 0..3 {
            assert!(b.finish(slow.id, i, t));
        }
        // The slow one is stuck on its last block: double up, once.
        assert!(!b.has_work(t));
        let t = t + Duration::from_secs(10);
        let twin = b.claim(8, t).unwrap();
        assert_eq!((twin.start, twin.end), (3, 4));
        assert!(b.claim(8, t).is_none());
        // The slow one gives up; its block stays with the twin.
        b.release(slow.id);
        assert!(b.claim(8, t).is_none());
        b.finish(twin.id, 3, t);
        assert!(b.complete());
    }

    #[test]
    fn a_stuck_last_block_gets_more_helpers() {
        let mut b = Blocks::new(100);
        let t0 = Instant::now();
        b.claim(1, t0).unwrap();
        assert!(b.claim(1, t0).is_none());
        for n in 1..4 {
            let t = t0 + Duration::from_secs(5 * n);
            assert!(b.claim(1, t).is_some());
            assert!(b.claim(1, t).is_none(), "one at a time");
        }
        assert!(b.claim(1, t0 + Duration::from_secs(60)).is_none(), "four is enough");
    }
}
