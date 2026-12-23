//! Free proxies for torrents. They lead to MEGA or to other people's
//! computers, seldom to both, so these are looked for and rated on their own.

use super::pace::CHECK;
use super::*;
use crate::net::Conn;

/// Trackers on ports that a web proxy usually refuses. Whoever gets to them
/// gets to peers as well. They're asked for nothing but their front door.
pub(super) const AIMS: [&str; 5] = [
    "http://tracker.opentrackr.org:1337/announce",
    "http://tracker.renfei.net:8080/announce",
    "http://tracker.dler.org:6969/announce",
    "http://open.tracker.cl:1337/announce",
    "http://bt1.archive.org:6969/announce",
];
/// Connections in a row through which no peer said anything.
const SILENT: u32 = 6;

/// What a tracker answers.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Said(u16, Vec<u8>);

fn ask(url: &Url, via: Option<ProxyAddr>, p: Patience) -> Result<Said, NetError> {
    let mut c = Conn::open(url, via, p)?;
    let head = c.request("GET", &url.path, None, p)?;
    Ok(Said(head.status, c.read_all(&head, 4096, p)?))
}

/// A proxy has to bring exactly what the tracker says without it.
pub(super) fn test(aims: &[(Url, Said)], turn: usize, a: ProxyAddr, p: Patience) -> Result<finder::Probe, NetError> {
    let (url, said) = &aims[turn % aims.len()];
    match ask(url, Some(a), p)? {
        s if s == *said => Ok(finder::Probe::Open(vec![])),
        _ => Err(NetError::Failed("not what the tracker says".into())),
    }
}

/// A way to one peer, by a free proxy.
pub struct Lead {
    pub addr: ProxyAddr,
    pub bytes: Arc<AtomicU64>,
    eng: Arc<Engine>,
}

impl Lead {
    /// The peer answered.
    pub fn works(&self) {
        self.eng.lock().peers.pool.succeeded(&self.addr);
    }

    /// The proxy itself didn't do its job.
    pub fn broken(&self) {
        self.eng.lock().peers.pool.failed(&self.addr, Instant::now());
    }

    /// Nothing came, and nobody knows whose fault it was. Most peers are
    /// asleep, so only many of these in a row say something.
    pub fn silent(&self) {
        let mut g = self.eng.lock();
        let n = g.peers.quiet.entry(self.addr).or_default();
        *n += 1;
        if *n >= SILENT {
            *n = 0;
            (0..4).for_each(|_| g.peers.pool.failed(&self.addr, Instant::now()));
        }
    }
}

impl Drop for Lead {
    fn drop(&mut self) {
        let mut g = self.eng.lock();
        g.peer_conns -= 1;
        g.peers.pool.release(&self.addr);
        if self.bytes.load(Ordering::Relaxed) > 0 {
            g.peers.quiet.remove(&self.addr);
        }
    }
}

impl Engine {
    /// How torrents use free proxies, if they do.
    pub fn peer_mode(&self) -> ProxyMode {
        self.with_settings(|s| if s.proxy_torrents { s.smart() } else { ProxyMode::Off })
    }

    /// Torrents say whether they have use for proxies.
    pub fn want_peers(&self, on: bool) {
        self.lock().peers_wanted = on;
    }

    /// How many proxies there are for torrents.
    pub fn peer_proxies(&self) -> usize {
        let g = self.lock();
        g.peers.pool.count(State::Good) + g.peers.pool.count(State::Ready)
    }

    /// The best proxy for one more peer, if there's room.
    pub fn lead(self: &Arc<Self>) -> Option<Lead> {
        let mut g = self.lock();
        let most = if g.settings.snail { 4 } else { g.settings.proxy_conns.max(1) };
        if g.peer_conns + g.proxy_conns.min(most / 2) >= most {
            return None;
        }
        let addr = g.peers.pool.pick()?;
        let bytes = g.peers.pool.get(&addr)?.bytes.clone();
        g.peer_conns += 1;
        Some(Lead { addr, bytes, eng: self.clone() })
    }

    /// Replaces the trackers that proxies are tested with.
    pub fn set_aims(&self, all: Vec<String>) {
        *self.aims.lock().unwrap_or_else(|p| p.into_inner()) = all;
    }

    /// The trackers that answer right now, and what they say.
    pub(super) fn tracker_aims(&self) -> Vec<(Url, Said)> {
        let all: Vec<Url> = self.aims.lock().unwrap_or_else(|p| p.into_inner()).iter().filter_map(|a| Url::parse(a)).collect();
        let p = Patience { cancel: &self.stop, connect: Duration::from_secs(6), stall: Duration::from_secs(8) };
        std::thread::scope(|s| {
            let asked: Vec<_> = all.into_iter().map(|u| s.spawn(move || ask(&u, None, p).ok().filter(|s| !s.1.is_empty() && s.0 < 500).map(|s| (u, s)))).collect();
            asked.into_iter().filter_map(|h| h.join().ok()?).collect()
        })
    }

    /// Keeps enough of them at hand while torrents run.
    pub(super) fn hunt_peers(self: &Arc<Self>) {
        let now = Instant::now();
        let mut g = self.lock();
        let g = &mut *g;
        if !g.peers_wanted {
            return;
        }
        g.peers.pool.refresh(now);
        let f = &mut g.peers.finder;
        if f.running || g.mega.finder.running || g.settings.snail {
            return;
        }
        let since = f.last.map(|t| now.duration_since(t));
        let (good, ready) = (g.peers.pool.count(State::Good), g.peers.pool.count(State::Ready));
        let due = match good + ready {
            0 => since.is_none_or(|s| s > Duration::from_secs([10, 30, 60, 90][f.barren.min(3) as usize])),
            _ => good < 15 && ready < 12 && since.is_none_or(|s| s > Duration::from_secs(60) + CHECK),
        };
        if due || std::mem::take(&mut f.asked) {
            (f.running, f.tested, f.total) = (true, 0, 0);
            let me = self.clone();
            spawn("finder", move || me.find_round(Goal::Peers, &[]));
        }
    }
}
