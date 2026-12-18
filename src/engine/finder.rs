//! Finding proxies: collects public lists and tests each entry the only way
//! that counts, by fetching a little of a real file from MEGA's storage.

use super::*;
use crate::net::{Conn, Scheme};

/// A public list of `ip:port` lines.
#[derive(Clone, Debug)]
pub(crate) struct Source {
    url: String,
    scheme: Scheme,
}

impl Source {
    pub(crate) fn new(s: &str) -> Source {
        match s.strip_prefix("socks5 ") {
            Some(u) => Source { url: u.into(), scheme: Scheme::Socks5 },
            None => Source { url: s.into(), scheme: Scheme::Http },
        }
    }
}

pub fn default_sources() -> Vec<String> {
    [
        "https://raw.githubusercontent.com/monosans/proxy-list/main/proxies/http.txt",
        "socks5 https://raw.githubusercontent.com/monosans/proxy-list/main/proxies/socks5.txt",
        "https://api.proxyscrape.com/v2/?request=getproxies&protocol=http&timeout=5000&country=all",
        "https://raw.githubusercontent.com/proxifly/free-proxy-list/main/proxies/protocols/http/data.txt",
        "socks5 https://raw.githubusercontent.com/proxifly/free-proxy-list/main/proxies/protocols/socks5/data.txt",
        "https://raw.githubusercontent.com/TheSpeedX/PROXY-List/master/http.txt",
        "socks5 https://raw.githubusercontent.com/TheSpeedX/PROXY-List/master/socks5.txt",
    ]
    .map(String::from)
    .to_vec()
}

const TESTERS: usize = 120;

pub(crate) enum Probe {
    Open,
    Limited(Option<u64>),
}

/// Asks MEGA's storage for the first KB of a file.
pub(crate) fn probe(url: &Url, via: Option<ProxyAddr>, size: u64, p: Patience) -> Result<Probe, NetError> {
    let mut c = Conn::open(url, via, p)?;
    let n = size.clamp(1, 1024);
    let head = c.request("GET", &format!("{}/0-{}", url.path, n - 1), None, p)?;
    match head.status {
        200 | 206 if head.length == Some(n) => {
            c.read_all(&head, 4096, p)?;
            Ok(Probe::Open)
        }
        509 => Ok(Probe::Limited(head.time_left)),
        s => Err(NetError::Failed(format!("status {s}"))),
    }
}

impl Engine {
    /// One round: gather, shuffle, test, stopping early once there's plenty.
    pub(super) fn find_round(&self, t: &Transfer) {
        self.find(t);
        let mut g = self.lock();
        g.finder.running = false;
        g.finder.last = Some(Instant::now());
    }

    fn find(&self, t: &Transfer) {
        let Ok(url) = t.url(&self.api) else { return };
        let quit = &self.stop;
        let lists: Mutex<Vec<(usize, Vec<ProxyAddr>)>> = Mutex::new(vec![]);
        std::thread::scope(|s| {
            for (i, src) in self.sources.iter().enumerate() {
                let lists = &lists;
                s.spawn(move || {
                    let p = Patience { cancel: quit, connect: Duration::from_secs(8), stall: Duration::from_secs(15) };
                    let Some(u) = Url::parse(&src.url) else { return };
                    if let Ok((h, body)) = net::fetch("GET", &u, None, 8 << 20, p) {
                        if h.status == 200 {
                            let text = String::from_utf8_lossy(&body);
                            let mut found: Vec<_> = text.lines().filter_map(|l| ProxyAddr::parse(l, src.scheme)).collect();
                            fastrand::shuffle(&mut found);
                            lists.lock().unwrap().push((i, found));
                        }
                    }
                });
            }
        });
        // The best-kept lists come first in `sources`, so they go first here.
        let mut lists = lists.into_inner().unwrap();
        lists.sort_by_key(|l| l.0);
        let mut seen = HashSet::new();
        let all: Vec<ProxyAddr> = {
            let mut g = self.lock();
            let now = Instant::now();
            let all: Vec<_> = lists.into_iter().flat_map(|l| l.1).filter(|a| seen.insert(*a) && g.pool.worth_testing(a, now)).collect();
            g.finder.total = all.len();
            all
        };
        let (send, alive) = std::sync::mpsc::sync_channel::<ProxyAddr>(4096);
        let alive = Mutex::new(alive);
        std::thread::scope(|s| {
            for _ in 0..TESTERS.min(all.len()) {
                let one = || loop {
                    let Ok(a) = alive.lock().unwrap().recv() else { return };
                    if quit.load(Ordering::Relaxed) || self.enough() {
                        continue; // just empty the queue
                    }
                    let p = Patience { cancel: quit, connect: Duration::from_secs(4), stall: Duration::from_secs(7) };
                    let r = probe(&url, Some(a), t.size, p);
                    let mut g = self.lock();
                    match r {
                        Ok(Probe::Open) => g.pool.add_ready(a),
                        Ok(Probe::Limited(left)) => g.pool.add_limited(a, left, Instant::now()),
                        Err(_) => {}
                    }
                };
                let _ = std::thread::Builder::new().name("test-proxy".into()).stack_size(256 * 1024).spawn_scoped(s, one);
            }
            scan::scan(&all, 700, Duration::from_millis(2500), |a, up| {
                self.lock().finder.tested += 1;
                if up {
                    let _ = send.send(a);
                }
                !quit.load(Ordering::Relaxed) && !self.enough()
            });
            drop(send);
        });
    }

    fn enough(&self) -> bool {
        let g = self.lock();
        let (good, ready) = (g.pool.count(State::Good), g.pool.count(State::Ready));
        // Untried ones often disappoint, so count on them less.
        g.settings.proxy_mode == ProxyMode::Off || g.offline || good * 2 + ready >= 60
    }
}
