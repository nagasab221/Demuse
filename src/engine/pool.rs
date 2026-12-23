//! The proxies Demuse knows about, and how well each one does.

use crate::net::{ProxyAddr, Scheme};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Most connections through one proxy.
const MAX_CONNS: usize = 12;
/// Ports of one machine to use at most.
const PORTS: usize = 4;
/// One that has delivered this much gets another chance after it fails.
const PROVEN: u64 = 1 << 20;
/// Proven ones are remembered this long, and no more than this many.
const REMEMBER: u64 = 5 * 24 * 3600;
const VETERANS: usize = 500;
/// How many untried proxies may carry a piece at the same time.
const MAX_TRIALS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Reached MEGA's storage in a test, hasn't downloaded anything yet.
    Ready,
    /// Has really downloaded from MEGA.
    Good,
    /// Works, but its own MEGA limit is used up.
    Limited,
    /// Stopped working.
    Down,
}

#[derive(Debug)]
pub struct Proxy {
    pub state: State,
    pub conns: usize,
    pub cap: usize,
    pub fails: u32,
    /// Bytes per second over the last few seconds, all connections together.
    pub speed: f64,
    pub bytes: Arc<AtomicU64>,
    sampled: u64,
    /// When a limited or failed proxy may be tried again.
    pub until: Option<Instant>,
    failed_at: Option<Instant>,
    /// How often it went down.
    falls: u32,
}

impl Proxy {
    fn new(state: State) -> Proxy {
        Proxy { state, conns: 0, cap: 2, fails: 0, speed: 0.0, bytes: Default::default(), sampled: 0, until: None, failed_at: None, falls: 0 }
    }
}

#[derive(Default, Debug)]
pub struct Pool {
    map: HashMap<ProxyAddr, Proxy>,
    /// Every one that has delivered, and when it last did (Unix time). Many
    /// come back after hours, so the search starts with these.
    veterans: HashMap<ProxyAddr, u64>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    proxy: String,
    /// Unix time its limit resets, for limited ones.
    #[serde(default)]
    until: Option<u64>,
    /// When it last delivered, for proven ones.
    #[serde(default)]
    worked: Option<u64>,
    /// Not working when this was saved.
    #[serde(default)]
    down: bool,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Pool {
    pub fn get(&self, a: &ProxyAddr) -> Option<&Proxy> {
        self.map.get(a)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ProxyAddr, &Proxy)> {
        self.map.iter()
    }

    pub fn count(&self, s: State) -> usize {
        self.map.values().filter(|p| p.state == s).count()
    }

    /// Whether enough ports of this machine are known already. A few may lead
    /// out by different addresses, but mostly they share one MEGA limit.
    pub fn has_plenty_of(&self, a: &ProxyAddr) -> bool {
        self.map.iter().filter(|(b, p)| *b != a && b.addr.ip() == a.addr.ip() && p.state != State::Down).count() >= PORTS
    }

    /// Stops using every port of a machine for good.
    pub fn banish(&mut self, ip: std::net::IpAddr) {
        let all: Vec<ProxyAddr> = self.map.keys().filter(|a| a.addr.ip() == ip).copied().collect();
        all.iter().for_each(|a| self.discard(a));
    }

    /// Stops using a proxy for good.
    pub fn discard(&mut self, a: &ProxyAddr) {
        self.veterans.remove(a);
        if let Some(p) = self.map.get_mut(a) {
            (p.state, p.speed, p.falls) = (State::Down, 0.0, u32::MAX);
            p.until = Some(Instant::now());
            p.failed_at = None; // not something to forgive
        }
    }

    /// Whether a fresh test of this proxy could tell us anything new.
    pub fn worth_testing(&self, a: &ProxyAddr, now: Instant) -> bool {
        // It may be known as one that only does plain HTTP.
        [*a, ProxyAddr { scheme: Scheme::Plain, ..*a }].iter().filter_map(|a| self.map.get(a)).all(|p| {
            matches!(p.state, State::Limited | State::Down) && p.until.is_none_or(|u| u <= now)
        })
    }

    /// Proven ones that aren't in use, latest first, in the form to test them.
    pub fn veterans(&self, now: Instant) -> Vec<ProxyAddr> {
        let mut v: Vec<_> = self.veterans.iter().map(|(a, t)| (*t, a.tunnel())).filter(|(_, a)| self.worth_testing(a, now)).collect();
        v.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        v.into_iter().map(|(_, a)| a).collect()
    }

    /// Every proven one, latest first.
    pub fn known(&self) -> Vec<ProxyAddr> {
        let mut v: Vec<_> = self.veterans.iter().map(|(a, t)| (*t, a.tunnel())).collect();
        v.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        v.into_iter().map(|(_, a)| a).collect()
    }

    pub fn is_veteran(&self, a: &ProxyAddr) -> bool {
        self.veterans.contains_key(a) || self.veterans.contains_key(&ProxyAddr { scheme: Scheme::Plain, ..*a })
    }

    pub fn add_ready(&mut self, a: ProxyAddr) {
        let p = self.map.entry(a).or_insert_with(|| Proxy::new(State::Ready));
        if matches!(p.state, State::Limited | State::Down) {
            p.state = State::Ready;
            p.fails = 0;
            p.until = None;
        }
    }

    pub fn add_limited(&mut self, a: ProxyAddr, left: Option<u64>, now: Instant) {
        let p = self.map.entry(a).or_insert_with(|| Proxy::new(State::Limited));
        p.state = State::Limited;
        p.speed = 0.0;
        p.until = Some(now + Duration::from_secs(left.unwrap_or(3600).clamp(60, 6 * 3600) + 5));
    }

    /// Brings proxies whose waiting time is over back as candidates, and
    /// forgets long-dead ones.
    pub fn refresh(&mut self, now: Instant) {
        let again = |p: &Proxy| p.bytes.load(Ordering::Relaxed) >= PROVEN && p.falls <= 4;
        self.map.retain(|_, p| p.state != State::Down || p.conns > 0 || p.until.is_none_or(|u| u > now) || again(p));
        for p in self.map.values_mut() {
            if (p.state == State::Limited || p.state == State::Down && again(p)) && p.until.is_some_and(|u| u <= now) {
                (p.state, p.fails, p.until, p.cap) = (State::Ready, 0, None, 2);
            }
        }
    }

    /// The best proxy for one more connection.
    pub fn pick(&mut self) -> Option<ProxyAddr> {
        let trials = self.map.values().filter(|p| p.state == State::Ready && p.conns > 0).count();
        let best = |s: State| {
            self.map
                .iter()
                .filter(move |(_, p)| p.state == s && p.conns < if s == State::Ready { 1 } else { p.cap })
                .max_by(|(_, a), (_, b)| {
                    let share = |p: &Proxy| p.speed / (p.conns + 1) as f64;
                    share(a).total_cmp(&share(b)).then(b.fails.cmp(&a.fails))
                })
                .map(|(a, _)| *a)
        };
        // Keep trying new ones alongside the proven ones: free proxies die
        // quickly and their replacements should be ready before they do.
        // But a proven one that's sitting idle comes first.
        let idle = self.map.values().any(|p| p.state == State::Good && p.conns == 0);
        let a = if trials < MAX_TRIALS && !idle { best(State::Ready).or_else(|| best(State::Good)) } else { best(State::Good) }?;
        self.map.get_mut(&a)?.conns += 1;
        Some(a)
    }

    pub fn release(&mut self, a: &ProxyAddr) {
        if let Some(p) = self.map.get_mut(a) {
            p.conns = p.conns.saturating_sub(1);
        }
    }

    /// Whether a connection through this proxy should carry on.
    pub fn usable(&self, a: &ProxyAddr) -> bool {
        self.map.get(a).is_some_and(|p| matches!(p.state, State::Ready | State::Good) && p.conns <= p.cap)
    }

    pub fn succeeded(&mut self, a: &ProxyAddr) {
        if let Some(p) = self.map.get_mut(a) {
            if matches!(p.state, State::Ready | State::Good) {
                p.state = State::Good;
                p.fails = 0;
                p.cap = (p.cap + 1).min(MAX_CONNS);
                if p.bytes.load(Ordering::Relaxed) >= PROVEN {
                    self.veterans.insert(*a, unix_now());
                }
            }
        }
    }

    /// Something whole came through it. The rest may still take minutes.
    pub fn delivered(&mut self, a: &ProxyAddr) {
        if let Some(p) = self.map.get_mut(a).filter(|p| p.state == State::Ready) {
            p.state = State::Good;
        }
    }

    /// A connection failed. One is bad luck; a few in a row mean it's gone.
    pub fn failed(&mut self, a: &ProxyAddr, now: Instant) {
        let Some(p) = self.map.get_mut(a) else { return };
        p.fails += 1;
        p.failed_at = Some(now);
        p.cap = (p.cap / 2).max(1);
        let patience = if p.state == State::Good { 4 } else { 2 };
        if p.fails >= patience && matches!(p.state, State::Ready | State::Good) {
            p.state = State::Down;
            p.speed = 0.0;
            p.falls = p.falls.saturating_add(1);
            let proven = p.bytes.load(Ordering::Relaxed) >= PROVEN;
            p.until = Some(now + Duration::from_secs(if proven { 60 << p.falls.min(4) } else { 5 * 60 }));
        }
    }

    /// The internet was down, not the proxies: undo recent blame.
    pub fn forgive(&mut self, since: Instant) {
        for p in self.map.values_mut().filter(|p| p.failed_at.is_some_and(|t| t >= since)) {
            p.fails = 0;
            if p.state == State::Down {
                (p.state, p.until) = (State::Ready, None);
            }
        }
    }

    pub fn sample(&mut self, secs: f64) {
        for p in self.map.values_mut() {
            let b = p.bytes.load(Ordering::Relaxed);
            let now = (b - std::mem::replace(&mut p.sampled, b)) as f64 / secs;
            p.speed = if p.conns == 0 { 0.0 } else { p.speed * 0.75 + now * 0.25 };
        }
    }

    /// The ones worth remembering between sessions.
    pub fn save(&self, now: Instant) -> Vec<u8> {
        let mut list: Vec<Saved> = self
            .map
            .iter()
            .filter(|(_, p)| matches!(p.state, State::Good | State::Ready | State::Limited))
            .map(|(a, p)| Saved {
                proxy: a.to_string(),
                until: p.until.map(|u| unix_now() + u.saturating_duration_since(now).as_secs()),
                worked: self.veterans.get(a).copied(),
                down: false,
            })
            .collect();
        let up: std::collections::HashSet<String> = list.iter().map(|s| s.proxy.clone()).collect();
        let mut rest: Vec<Saved> = self.veterans.iter().map(|(a, t)| Saved { proxy: a.to_string(), until: None, worked: Some(*t), down: true }).collect();
        rest.retain(|s| !up.contains(&s.proxy) && s.worked.is_some_and(|t| t + REMEMBER > unix_now()));
        rest.sort_by_key(|s| std::cmp::Reverse(s.worked));
        rest.truncate(VETERANS);
        list.extend(rest);
        serde_json::to_vec_pretty(&list).unwrap_or_default()
    }

    pub fn load(&mut self, data: &[u8], now: Instant) {
        for s in serde_json::from_slice::<Vec<Saved>>(data).unwrap_or_default() {
            let Some(a) = ProxyAddr::parse(&s.proxy, Scheme::Http) else { continue };
            if let Some(t) = s.worked {
                self.veterans.insert(a, t);
            }
            match s.until.map(|u| u.saturating_sub(unix_now())) {
                _ if s.down => {}
                Some(left) if left > 0 => self.add_limited(a, Some(left), now),
                _ => self.add_ready(a),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u8) -> ProxyAddr {
        ProxyAddr::parse(&format!("8.8.8.{n}:80"), Scheme::Http).unwrap()
    }

    #[test]
    fn a_proxys_life() {
        let mut p = Pool::default();
        let now = Instant::now();
        p.add_ready(addr(1));
        assert_eq!(p.pick(), Some(addr(1)));
        assert_eq!(p.pick(), None, "untried ones get one connection");
        p.succeeded(&addr(1));
        assert_eq!(p.pick(), Some(addr(1)), "proven ones get more");
        for _ in 0..3 {
            p.failed(&addr(1), now);
        }
        assert_eq!(p.get(&addr(1)).unwrap().state, State::Good);
        p.failed(&addr(1), now);
        assert_eq!(p.get(&addr(1)).unwrap().state, State::Down);
        assert!(!p.worth_testing(&addr(1), now));
        p.forgive(now);
        assert_eq!(p.get(&addr(1)).unwrap().state, State::Ready);
    }

    #[test]
    fn machines_and_traps() {
        let mut p = Pool::default();
        let now = Instant::now();
        let port = |n: usize| ProxyAddr::parse(&format!("8.8.8.5:{}", 3000 + n), Scheme::Http).unwrap();
        let other = port(99);
        p.add_ready(addr(5));
        for n in 1..PORTS {
            assert!(!p.has_plenty_of(&other));
            p.add_ready(port(n));
        }
        assert!(p.has_plenty_of(&other) && !p.has_plenty_of(&addr(5)) && !p.has_plenty_of(&addr(6)));
        p.succeeded(&addr(5));
        p.get(&addr(5)).unwrap().bytes.store(5 << 20, Ordering::Relaxed);
        p.banish(other.addr.ip());
        p.forgive(now);
        assert_eq!(p.pick(), None);
        p.refresh(Instant::now());
        assert!(p.get(&addr(5)).is_none(), "no second chance");
    }

    #[test]
    fn a_proven_one_gets_another_chance() {
        let mut p = Pool::default();
        let now = Instant::now();
        for n in [3, 4] {
            p.add_ready(addr(n));
            p.succeeded(&addr(n));
        }
        p.get(&addr(3)).unwrap().bytes.store(5 << 20, Ordering::Relaxed);
        for _ in 0..4 {
            p.failed(&addr(3), now);
            p.failed(&addr(4), now);
        }
        p.refresh(now + Duration::from_secs(60));
        assert_eq!(p.get(&addr(3)).unwrap().state, State::Down);
        p.refresh(now + Duration::from_secs(130));
        assert_eq!(p.get(&addr(3)).unwrap().state, State::Ready);
        assert_eq!(p.get(&addr(4)).unwrap().state, State::Down);
        p.refresh(now + Duration::from_secs(21 * 60));
        assert!(p.get(&addr(4)).is_none());
    }

    #[test]
    fn proven_ones_are_remembered() {
        let mut p = Pool::default();
        let now = Instant::now();
        let plain = ProxyAddr { scheme: Scheme::Plain, ..addr(7) };
        for a in [addr(6), plain, addr(8)] {
            p.add_ready(a);
            p.get(&a).unwrap().bytes.store(if a == addr(8) { 5 } else { 5 << 20 }, Ordering::Relaxed);
            p.succeeded(&a);
        }
        assert!(p.veterans(now).is_empty(), "still in use");
        for a in [addr(6), plain, addr(8)] {
            (0..4).for_each(|_| p.failed(&a, now));
        }
        let later = now + Duration::from_secs(3600);
        let mut q = Pool::default();
        q.load(&p.save(now), now);
        let mut v = q.veterans(later);
        v.sort();
        assert_eq!(v, [addr(6), addr(7)], "but not the one that brought next to nothing");
        assert!(q.is_veteran(&addr(7)) && !q.is_veteran(&addr(8)) && q.pick().is_none());
        q.discard(&plain);
        assert_eq!(q.veterans(later), [addr(6)]);
    }

    #[test]
    fn limits_run_out_and_survive_a_restart() {
        let mut p = Pool::default();
        let now = Instant::now();
        p.add_limited(addr(2), Some(100), now);
        assert_eq!(p.pick(), None);
        let mut q = Pool::default();
        q.load(&p.save(now), now);
        assert_eq!(q.get(&addr(2)).unwrap().state, State::Limited);
        q.refresh(now + Duration::from_secs(120));
        assert_eq!(q.pick(), Some(addr(2)));
    }
}
