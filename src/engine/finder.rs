//! Finding proxies: collects public lists and tests each entry the only way
//! that counts, by fetching a little of a real file from MEGA's storage.

use super::pace::{self, Pace};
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

/// Left out on purpose, though they seem to work well: iplocate's and
/// stormsia's. Most of their working entries are traps that answer for every
/// site with forged certificates.
pub fn default_sources() -> Vec<String> {
    [
        "https://raw.githubusercontent.com/VPSLabCloud/VPSLab-Free-Proxy-List/main/http_all.txt",
        "https://raw.githubusercontent.com/dpangestuw/Free-Proxy/main/http_proxies.txt",
        "https://api.proxyscrape.com/v2/?request=getproxies&protocol=http&timeout=5000&country=all",
        "https://api.proxyscrape.com/v4/free-proxy-list/get?request=display_proxies&proxy_format=protocolipport&format=text",
        "socks5 https://api.proxyscrape.com/v2/?request=getproxies&protocol=socks5&timeout=5000&country=all",
        "https://raw.githubusercontent.com/zloi-user/hideip.me/main/connect.txt",
        "socks5 https://raw.githubusercontent.com/zloi-user/hideip.me/main/socks5.txt",
        "https://raw.githubusercontent.com/monosans/proxy-list/main/proxies/http.txt",
        "socks5 https://raw.githubusercontent.com/monosans/proxy-list/main/proxies/socks5.txt",
        "https://raw.githubusercontent.com/TheSpeedX/PROXY-List/master/http.txt",
        "socks5 https://raw.githubusercontent.com/TheSpeedX/PROXY-List/master/socks5.txt",
        "socks5 https://raw.githubusercontent.com/proxifly/free-proxy-list/main/proxies/protocols/socks5/data.txt",
    ]
    .map(String::from)
    .to_vec()
}

/// How well each list has done lately. Their quality differs by a factor of
/// ten and changes from day to day, so the search draws on whichever delivers.
#[derive(Clone, Default, Debug)]
pub(crate) struct Scores(Vec<(f64, f64)>, usize);

impl Scores {
    /// Older results count for less.
    fn begin(&mut self, lists: usize) {
        self.0.resize(lists, (0.0, 0.0));
        for (tried, good) in &mut self.0 {
            (*tried, *good) = (*tried / 4.0, *good / 4.0);
        }
    }

    /// The most promising of the lists that aren't empty. Every third time it's
    /// the one tried least: with one good entry in 25, a few misses say little.
    fn choose(&mut self, has_more: impl Fn(usize) -> bool) -> Option<usize> {
        let worth = |(tried, good): (f64, f64)| (good + 0.6) / (tried + 20.0);
        self.1 += 1;
        let explore = self.1 % 3 == 0;
        let key = |i: &usize| if explore { -self.0[*i].0 } else { worth(self.0[*i]) };
        let i = (0..self.0.len()).filter(|i| has_more(*i)).max_by(|a, b| key(a).total_cmp(&key(b)))?;
        self.0[i].0 += 1.0;
        Some(i)
    }

    fn worked(&mut self, list: usize) {
        self.0[list].1 += 1.0;
    }
}

/// Proxies that last are busy ones: most take 5 to 20 seconds to answer, and
/// those quick to answer are soon gone. So be patient, and test many at once.
const TESTERS: usize = 160;
const ANSWER: Duration = Duration::from_secs(25);
/// For taking the connection at all. Covers two lost attempts.
const CONNECT: Duration = Duration::from_secs(8);
/// Addresses tried at the same time.
const AT_ONCE: usize = 240;
/// How long an address is left alone that didn't answer, or answered but was
/// no use. Not long: free proxies come and go within minutes.
const DEAD_FOR: Duration = Duration::from_secs(12 * 60);
const USELESS_FOR: Duration = Duration::from_secs(5 * 60);
const VETERAN_FOR: Duration = Duration::from_secs(3 * 60);
/// After this long the lists are fetched again, as new entries work best.
const ROUND: Duration = Duration::from_secs(6 * 60);

pub(crate) enum Probe {
    /// What it sent.
    Open(Vec<u8>),
    Limited(Option<u64>),
}

/// The address in a line; some lists add the country after another colon.
fn entry(line: &str) -> &str {
    let line = line.trim();
    let from = line.find("://").map_or(0, |i| i + 3);
    match line[from..].match_indices(':').nth(1) {
        Some((i, _)) => &line[..from + i],
        None => line,
    }
}

/// How much of a file tests ask for.
pub(crate) fn sample(size: u64) -> u64 {
    size.clamp(1, 1024)
}

/// Asks MEGA's storage for the first KB of a file.
pub(crate) fn probe(url: &Url, via: Option<ProxyAddr>, size: u64, p: Patience) -> Result<Probe, NetError> {
    let mut c = Conn::open(url, via, p)?;
    let n = sample(size);
    let head = c.request("GET", &format!("{}/0-{}", url.path, n - 1), None, p)?;
    match head.status {
        200 | 206 if head.length == Some(n) => {
            Ok(Probe::Open(c.read_all(&head, 4096, p)?))
        }
        509 => Ok(Probe::Limited(head.time_left)),
        s => Err(NetError::Failed(format!("status {s}"))),
    }
}

/// Tests a proxy on one of `aims`. One that won't open a tunnel may still
/// fetch plain pages; it has to bring exactly what's known to be in the file.
fn test(aims: &[(Url, &Transfer)], turn: usize, a: ProxyAddr, p: Patience) -> (ProxyAddr, Result<Probe, NetError>) {
    let (url, t) = &aims[turn % aims.len()];
    let r = probe(url, Some(a), t.size, p);
    match &r {
        Ok(Probe::Open(b)) => {
            let _ = t.start.set(b.clone());
        }
        Err(NetError::Failed(_)) if a.scheme == Scheme::Http => {
            let known = (0..aims.len()).map(|i| &aims[(turn + i) % aims.len()]).find_map(|(u, t)| Some((u, t, t.known_start()?)));
            if let Some((url, t, start)) = known {
                let plain = ProxyAddr { scheme: Scheme::Plain, ..a };
                match probe(url, Some(plain), t.size, p) {
                    Ok(Probe::Open(b)) if b == *start => return (plain, Ok(Probe::Open(b))),
                    Ok(Probe::Limited(left)) if left.is_some() => return (plain, Ok(Probe::Limited(left))),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (a, r)
}

impl Engine {
    /// One round: gather, shuffle, test, stopping early once there's plenty.
    pub(super) fn find_round(&self, goal: Goal, files: &[Arc<Transfer>]) {
        let found = AtomicUsize::new(0);
        self.find(goal, files, &found);
        let mut g = self.lock();
        let f = &mut g.hunt(goal).finder;
        f.barren = if found.into_inner() > 0 { 0 } else { f.barren + 1 };
        f.running = false;
        f.last = Some(Instant::now());
    }

    /// Times a connection to MEGA; `None` when it can't be reached.
    fn reach(&self) -> Option<Duration> {
        let p = Patience { cancel: &self.stop, connect: Duration::from_secs(3), stall: Duration::from_secs(4) };
        let (u, t) = (Url::parse(&format!("{}/cs", self.api_base()))?, Instant::now());
        net::Conn::open(&u, None, p).ok().map(|_| t.elapsed())
    }

    fn find(&self, goal: Goal, files: &[Arc<Transfer>], found: &AtomicUsize) {
        // Several files, as one whose server has trouble would fail every proxy.
        let aims: Vec<(Url, &Transfer)> = files.iter().filter_map(|t| Some((t.url(&self.api).ok()?, &**t))).collect();
        let trackers = if goal == Goal::Peers { self.tracker_aims() } else { vec![] };
        if aims.is_empty() && trackers.is_empty() {
            return;
        }
        let turn = AtomicUsize::new(0);
        let quit = &self.stop;
        // Without a working connection every proxy would look dead.
        let Some(usual) = self.reach() else { return };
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
                            let mut found: Vec<_> = text.lines().filter_map(|l| ProxyAddr::parse(entry(l), src.scheme)).collect();
                            fastrand::shuffle(&mut found);
                            lists.lock().unwrap().push((i, found));
                        }
                    }
                });
            }
        });
        let mut lists = lists.into_inner().unwrap();
        fastrand::shuffle(&mut lists); // who gets the entries that several have
        let mut queues: Vec<Vec<ProxyAddr>> = vec![vec![]; self.sources.len()];
        let mut seen = HashSet::new();
        let mut veterans;
        let total = {
            let mut g = self.lock();
            let now = Instant::now();
            // Those that serve MEGA are up, which is more than most are.
            let up: Vec<ProxyAddr> = if goal == Goal::Peers { g.mega.pool.iter().filter(|(_, p)| p.state != State::Down).map(|(a, _)| a.tunnel()).chain(g.mega.pool.known()).collect() } else { vec![] };
            let g = g.hunt(goal);
            g.dead.retain(|_, until| *until > now);
            for (i, l) in lists {
                queues[i] = l.into_iter().filter(|a| seen.insert(*a) && !g.dead.contains_key(a) && g.pool.worth_testing(a, now)).collect();
            }
            g.scores.begin(queues.len());
            veterans = g.pool.veterans(now).into_iter().filter(|a| !g.dead.contains_key(a)).collect::<Vec<_>>();
            let known: HashSet<ProxyAddr> = veterans.iter().copied().collect();
            let mut also = HashSet::new();
            veterans.extend(up.into_iter().filter(|a| !known.contains(a) && also.insert(*a) && !g.dead.contains_key(a) && g.pool.worth_testing(a, now)));
            veterans.reverse(); // they're taken from the end
            for q in &mut queues {
                q.retain(|a| !g.pool.is_veteran(a) && !also.contains(a));
            }
            g.finder.total = veterans.len() + queues.iter().map(Vec::len).sum::<usize>();
            g.finder.total
        };
        let from = Mutex::new(HashMap::new());
        let began = Instant::now();
        let (send, alive) = std::sync::mpsc::sync_channel::<ProxyAddr>(4096);
        let alive = Mutex::new(alive);
        let pace = Mutex::new(Pace::new(usual, Instant::now()));
        // Failures count only once a check shows the connection was fine.
        let failed = Mutex::new(Vec::new());
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut last = Instant::now();
                while !done.load(Ordering::Relaxed) && !quit.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    if last.elapsed() < pace::CHECK {
                        continue;
                    }
                    let before = std::mem::take(&mut *failed.lock().unwrap());
                    let took = self.reach();
                    if pace.lock().unwrap().checked(took) {
                        let now = Instant::now();
                        let mut g = self.lock();
                        let g = g.hunt(goal);
                        for (a, rest) in before {
                            let rest = if g.pool.is_veteran(&a) { VETERAN_FOR } else { rest };
                            g.dead.insert(a, now + rest);
                        }
                    }
                    last = Instant::now();
                }
            });
            for _ in 0..TESTERS.min(total) {
                let one = || loop {
                    let Ok(a) = alive.lock().unwrap().recv() else { return };
                    if quit.load(Ordering::Relaxed) || self.enough(goal) {
                        continue; // just empty the queue
                    }
                    let p = Patience { cancel: quit, connect: CONNECT, stall: ANSWER };
                    let n = turn.fetch_add(1, Ordering::Relaxed);
                    let (a, r) = if goal == Goal::Peers { (a, peers::test(&trackers, n, a, p)) } else { test(&aims, n, a, p) };
                    let mut g = self.lock();
                    match r {
                        Ok(Probe::Open(_)) => {
                            let g = g.hunt(goal);
                            g.pool.add_ready(a);
                            if let Some(i) = from.lock().unwrap().get(&a.tunnel()) {
                                g.scores.worked(*i);
                            }
                            found.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(Probe::Limited(left)) => g.hunt(goal).pool.add_limited(a, left, Instant::now()),
                        Err(NetError::Forged) => g.distrust(&a),
                        Err(_) => {
                            drop(g);
                            failed.lock().unwrap().push((a, USELESS_FOR));
                        }
                    }
                };
                let _ = std::thread::Builder::new().name("test-proxy".into()).stack_size(256 * 1024).spawn_scoped(s, one);
            }
            let next = || {
                let mut g = self.lock();
                let g = &mut *g;
                let traps = &g.traps;
                let h = match goal {
                    Goal::Mega => &mut g.mega,
                    Goal::Peers => &mut g.peers,
                };
                if let Some(a) = veterans.pop() {
                    return Some(a);
                }
                loop {
                    let i = h.scores.choose(|i| !queues[i].is_empty())?;
                    let a = queues[i].pop()?;
                    if traps.contains(&a.addr.ip()) || h.pool.has_plenty_of(&a) {
                        h.finder.tested += 1;
                        continue;
                    }
                    from.lock().unwrap().insert(a, i);
                    return Some(a);
                }
            };
            let more = || (!quit.load(Ordering::Relaxed) && !self.enough(goal) && began.elapsed() < ROUND).then(|| pace.lock().unwrap().take(Instant::now()));
            scan::scan(next, AT_ONCE, CONNECT, more, |a, up| {
                self.lock().hunt(goal).finder.tested += 1;
                if up {
                    let _ = send.send(a);
                } else {
                    failed.lock().unwrap().push((a, DEAD_FOR));
                }
            });
            drop(send);
            done.store(true, Ordering::Relaxed);
        });
    }

    fn enough(&self, goal: Goal) -> bool {
        let mut g = self.lock();
        // MEGA stands still without them, torrents don't.
        if goal == Goal::Peers && (!g.peers_wanted || g.mega.finder.waits) {
            return true;
        }
        let pool = &g.hunt(goal).pool;
        let (good, ready) = (pool.count(State::Good), pool.count(State::Ready));
        // Untried ones often disappoint, so count on them less.
        g.settings.smart() == ProxyMode::Off || g.offline || good * 2 + ready >= 40
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_entries() {
        for (line, want) in [("1.2.3.4:80", "1.2.3.4:80"), ("1.2.3.4:80:Germany \r", "1.2.3.4:80"), ("socks5://1.2.3.4:80", "socks5://1.2.3.4:80"), ("http://1.2.3.4:80:X:Y", "http://1.2.3.4:80")] {
            assert_eq!(entry(line), want);
        }
    }

    #[test]
    fn draws_on_the_lists_that_deliver() {
        let mut s = Scores::default();
        s.begin(4);
        let mut picked = [0; 4];
        for n in 0..1000 {
            let i = s.choose(|i| i != 3).unwrap();
            picked[i] += 1;
            // List 1 gives one in 25, list 0 one in 200, list 2 nothing.
            if i == 1 && n % 25 == 0 || i == 0 && n % 200 == 0 {
                s.worked(i);
            }
        }
        assert!(picked[1] > 600, "{picked:?}");
        assert!(picked[0] > 100 && picked[2] > 100, "the others still get a chance: {picked:?}");
        assert_eq!((picked[3], s.choose(|_| false)), (0, None));
    }
}
