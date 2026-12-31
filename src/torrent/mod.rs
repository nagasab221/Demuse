//! Torrents. libtorrent does the exchanging; what's here decides which run,
//! where they're saved, and when sharing ends. Only what's running is known to
//! libtorrent, so a list of finished torrents costs nothing.

pub mod meta;
pub mod native;
mod smart;
pub mod stream;

use crate::engine::store::{safe_name, Encrypt, OwnProxy, ProxyMode, Settings, Share, Status, Store};
use crate::engine::{average, disk_error, free_space, spawn, Engine, Stage};
use crate::pace::Gauge;
use meta::{prio_of, wants, Info, There};
use native::{Dict, Session, Value};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

const LIST: &str = "torrents.json";
/// How long to look before saying that nobody has it.
const ALONE: Duration = Duration::from_secs(60);
/// When to ask DHT again, in seconds from a torrent's start. libtorrent asks
/// once at that moment, often before DHT itself has found anybody, and then
/// only a quarter of an hour later.
const AGAIN: [u64; 7] = [3, 8, 15, 30, 60, 150, 300];
/// Knowing this many is enough.
const PLENTY: i64 = 30;
const DHT: &str = "network.state";
/// Without data for this long, one doesn't keep others waiting.
const STALLED: Duration = Duration::from_secs(90);
/// Uploading in snail mode, in bytes per second.
const SNAIL_UP: u64 = 5 * 1024;
/// The largest torrent file that's read.
const LARGEST: u64 = 64 << 20;

/// One torrent on the list, as saved.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: u64,
    /// What it's known by everywhere: one of these, or both.
    pub v1: String,
    pub v2: String,
    pub name: String,
    pub magnet: String,
    /// The torrent file it was added from.
    pub file: Option<PathBuf>,
    pub dest: PathBuf,
    pub status: State,
    pub error: Option<String>,
    pub note: Option<String>,
    /// What's in it is known; from a magnet link that takes a moment.
    pub known: bool,
    /// Its names are settled, and nothing of others is in the way.
    pub placed: bool,
    /// Some of its files were there before it was added.
    pub found: bool,
    pub names: Vec<(usize, String)>,
    /// See [`meta::prio_of`].
    pub prio: String,
    /// Bytes that are wanted, and those of them that are there.
    pub size: u64,
    pub done: u64,
    pub got: u64,
    pub given: u64,
    /// How much of every file is there.
    pub files: Vec<u64>,
    pub added: u64,
    pub finished: u64,
    /// How long it was being downloaded, in milliseconds; 0 if unknown.
    pub took: u64,
    /// When all of it was last around, 0 if never.
    pub seen: u64,
    pub high: bool,
    pub sequential: bool,
    pub sharing: bool,
    /// If not as in the settings.
    pub share: Option<Share>,
    pub trackers: Vec<String>,
    /// What came out of the archives in it, which are gone.
    pub extracted: Option<PathBuf>,
}

/// [`Status`] with a beginning.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct State(pub Status);

impl Default for State {
    fn default() -> State {
        State(Status::Queued)
    }
}

/// A torrent to put on the list.
#[derive(Clone, Default)]
pub struct New {
    /// The torrent file's contents, or else a magnet link.
    pub torrent: Option<Vec<u8>>,
    pub magnet: String,
    pub file: Option<PathBuf>,
    pub dest: PathBuf,
    pub prio: String,
    /// Waits until it's resumed.
    pub later: bool,
    pub sequential: bool,
    /// Where it was seen: addresses with ports.
    pub peers: Vec<(String, u16)>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Live {
    pub peers: u64,
    pub seeds: u64,
    pub known_peers: i64,
    pub known_seeds: i64,
    /// Whole copies around, in thousandths.
    pub copies: u64,
    pub wasted: u64,
}

#[derive(Clone, PartialEq, Debug)]
enum Mode {
    /// libtorrent doesn't know it.
    Out,
    /// Asks others what's in it.
    Look,
    /// Files with these numbers were there; are they its own?
    Check(Vec<usize>),
    Run,
    Share,
    /// Being let go, since then.
    Leaving(Instant),
}

enum Todo {
    Move(PathBuf),
    Rename(String),
}

/// Something that takes a while: what, how far in percent, and its brake.
struct Work {
    what: &'static str,
    part: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
}

struct Slot {
    j: Job,
    mode: Mode,
    info: Option<Arc<Info>>,
    live: Live,
    speed: f64,
    up: f64,
    /// What libtorrent last counted since it has this torrent.
    counted: Option<(u64, u64)>,
    /// When data last came.
    fed: Instant,
    saved: Instant,
    checking: Option<u32>,
    /// It's to be checked from scratch.
    recheck: bool,
    todo: Option<Todo>,
    work: Option<Work>,
    after: Option<Instant>,
    peers: Vec<(String, u16)>,
    /// The file that's being played, and how far its beginning is in percent
    /// while that's missing.
    playing: Option<(usize, Option<u32>)>,
    /// Whether there are archives in it, and something to play.
    has: Option<(bool, bool)>,
}

impl Slot {
    fn new(j: Job) -> Slot {
        let now = Instant::now();
        Slot { j, mode: Mode::Out, info: None, live: Live::default(), speed: 0.0, up: 0.0, counted: None, fed: now, saved: now, checking: None, recheck: false, todo: None, work: None, after: None, peers: vec![], playing: None, has: None }
    }

    fn open(&self) -> bool {
        !matches!(self.j.status.0, Status::Done | Status::Failed)
    }

    /// Whether libtorrent has it now.
    fn inside(&self) -> bool {
        self.mode != Mode::Out
    }
}

/// A magnet link that's being looked at, before it's on the list.
struct Look {
    id: u64,
    magnet: String,
    inside: bool,
    found: Option<Result<(Vec<u8>, Info), String>>,
    peers: Vec<(String, u16)>,
    live: Live,
}

/// Files to delete once libtorrent has surely let go of them.
struct Gone {
    files: Vec<PathBuf>,
    dest: PathBuf,
    at: Instant,
}

/// The part of the details that's shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    General,
    Files,
    Peers,
    Trackers,
    Pieces,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Peer {
    pub ip: String,
    pub client: String,
    pub down: u64,
    pub up: u64,
    pub got: u64,
    pub given: u64,
    /// In millionths.
    pub progress: u64,
    pub connecting: bool,
    pub web: bool,
    pub encrypted: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Tracker {
    pub url: String,
    /// "ok", "error", "updating" or "waiting".
    pub state: String,
    pub error: String,
    pub seeds: i64,
    pub peers: i64,
    /// Seconds until it's asked again.
    pub next: i64,
}

/// What the details show of one torrent.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Detail {
    pub id: u64,
    pub info: Option<Arc<Info>>,
    pub files: Vec<u64>,
    pub peers: Vec<Peer>,
    pub trackers: Vec<Tracker>,
    /// For every piece: '0' isn't there, '1' is coming, '2' is there.
    pub map: String,
}

struct Inner {
    jobs: Vec<Slot>,
    looks: Vec<Look>,
    /// Since when each torrent runs, and how often DHT was asked again.
    asked: HashMap<u64, (Instant, usize)>,
    gone: Vec<Gone>,
    next_id: u64,
    session: Option<Arc<Session>>,
    /// The settings that the session has.
    told: Dict,
    /// Since when nothing has needed the session.
    unused: Option<Instant>,
    port: u16,
    /// Why nobody can connect to us, if so.
    deaf: Option<String>,
    /// What came and went in all, and how fast.
    moved: (u64, u64),
    gauges: (Gauge, Gauge),
    history: VecDeque<f32>,
    speed: f64,
    up: f64,
    paid: u64,
    save: bool,
    watched: Option<(u64, Part, Instant)>,
    detail: Arc<Detail>,
    /// Torrent files found in the watched folder, for the window to open.
    incoming: Vec<PathBuf>,
}

pub struct Torrents {
    inner: Mutex<Inner>,
    eng: Arc<Engine>,
    store: Store,
    /// Settings that go before all others, for tests.
    fixed: Dict,
    stop: AtomicBool,
    saving: Mutex<()>,
    server: stream::Server,
    /// The way to peers by free proxies.
    relay: Option<Arc<smart::Relay>>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub j: Job,
    pub speed: f64,
    pub up: f64,
    pub live: Live,
    /// Something it's busy with, and how far that is in percent.
    pub task: Option<(&'static str, u32)>,
    pub again: Option<u64>,
    /// Data comes and goes right now, or it waits for others to connect.
    pub running: bool,
    /// It has looked for a while and nobody has it.
    pub alone: bool,
    /// There are archives in it, and something to play.
    pub packed: bool,
    pub film: bool,
}

impl Row {
    /// How much was given back for what was taken.
    pub fn ratio(&self) -> f64 {
        self.j.given as f64 / self.j.got.max(self.j.size).max(1) as f64
    }
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub rows: Vec<Row>,
    pub speed: f64,
    pub up: f64,
    pub history: Vec<f32>,
    /// The port in use, 0 while nothing runs.
    pub port: u16,
    pub deaf: Option<String>,
}

/// How far looking at a magnet link is.
#[derive(Clone)]
pub struct Looked {
    pub found: Option<Result<(Vec<u8>, Info), String>>,
    pub peers: u64,
    pub addresses: Vec<(String, u16)>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Reads a torrent file, given as a path or a file:// link.
pub fn read_file(path: &Path) -> Result<(Vec<u8>, Info), String> {
    let m = fs::metadata(path).map_err(|_| format!("{} isn't there", path.display()))?;
    if !m.is_file() || m.len() > LARGEST {
        return Err(format!("{} isn't a torrent file", path.display()));
    }
    let b = fs::read(path).map_err(|e| format!("Can't read {}: {e}", path.display()))?;
    let i = Info::read(&b)?;
    Ok((b, i))
}

/// The settings as libtorrent calls them.
fn conf(s: &Settings) -> Dict {
    let enc = match s.encrypt {
        Encrypt::Require => 0i64,
        Encrypt::Prefer => 1,
        Encrypt::Off => 2,
    };
    let up = if s.snail { SNAIL_UP } else { s.upload_limit };
    Dict::default()
        .with("listen_interfaces", format!("0.0.0.0:{0},[::]:{0}", s.torrent_port).as_str())
        .with("enable_upnp", s.torrent_upnp).with("enable_natpmp", s.torrent_upnp)
        .with("enable_dht", s.torrent_dht).with("enable_lsd", s.torrent_lan)
        .with("enable_outgoing_utp", s.torrent_utp).with("enable_incoming_utp", s.torrent_utp)
        .with("out_enc_policy", enc).with("in_enc_policy", enc).with("allowed_enc_level", if s.encrypt == Encrypt::Require { 2i64 } else { 3 }).with("prefer_rc4", s.encrypt != Encrypt::Off)
        // Home routers give up when too many connections open at once.
        .with("connections_limit", s.torrent_conns).with("connection_speed", 12i64).with("torrent_connect_boost", 12i64)
        .with("announce_to_all_tiers", true).with("aio_threads", 4i64).with("hashing_threads", 2i64)
        .with("upload_rate_limit", up).with("enable_incoming_tcp", true).with("peer_connect_timeout", 15i64)
        .over(&way(&s.own_proxy))
}

/// The user's own proxy for torrents.
fn way(p: &OwnProxy) -> Dict {
    let Some(o) = p.own().filter(|_| p.torrents) else {
        return Dict::default().with("proxy_type", 0i64).with("proxy_username", "").with("proxy_password", "").with("proxy_peer_connections", true).with("proxy_tracker_connections", true);
    };
    let (name, word) = o.login.clone().unwrap_or_default();
    Dict::default()
        .with("proxy_type", if o.socks { 2i64 } else { 4 } + o.login.is_some() as i64)
        .with("proxy_hostname", o.host.as_str()).with("proxy_port", o.port as i64).with("proxy_username", name.as_str()).with("proxy_password", word.as_str())
        .with("proxy_hostnames", true).with("proxy_peer_connections", true).with("proxy_tracker_connections", true)
}

/// The way to peers by free proxies. Everything else, such as finding them,
/// stays with the user's own connection: it's little, and few free proxies
/// could do it.
fn led(r: &smart::Relay, alone: bool, some: bool) -> Dict {
    let d = Dict::default()
        .with("proxy_type", 3i64).with("proxy_hostname", "127.0.0.1").with("proxy_port", r.port as i64).with("proxy_username", smart::NAME).with("proxy_password", r.key.as_str())
        .with("proxy_hostnames", false).with("proxy_peer_connections", false).with("proxy_tracker_connections", false)
        .with("peer_connect_timeout", 45i64);
    match alone {
        true => d.with("enable_outgoing_utp", false).with("enable_incoming_utp", false).with("enable_incoming_tcp", false),
        // uTP would go around the proxies, so it's only for when there are none.
        false if some => d.with("enable_outgoing_utp", false),
        false => d,
    }
}

impl Torrents {
    pub fn start(store: Store, eng: Arc<Engine>) -> io::Result<Arc<Torrents>> {
        Self::start_with(store, eng, Dict::default())
    }

    /// `store` has to be a folder of its own.
    pub fn start_with(store: Store, eng: Arc<Engine>, fixed: Dict) -> io::Result<Arc<Torrents>> {
        let mut jobs: Vec<Job> = store.load(LIST).unwrap_or_default();
        for j in jobs.iter_mut().filter(|j| matches!(j.status.0, Status::Active | Status::Checking)) {
            j.status.0 = Status::Queued;
        }
        fs::create_dir_all(store.dir.join("parts"))?;
        if eng.with_settings(|s| s.torrent_port) == 0 {
            eng.set(|s| s.torrent_port = fastrand::u16(49160..65000));
        }
        // Left behind by torrents that are gone.
        for f in fs::read_dir(&store.dir)?.flatten() {
            let p = f.path();
            let ours = p.extension().is_some_and(|e| e == "torrent" || e == "resume");
            let id = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok());
            if ours && !id.is_some_and(|i| jobs.iter().any(|j| j.id == i)) {
                let _ = fs::remove_file(p);
            }
        }
        let relay = smart::Relay::start(eng.clone(), fixed.on("near")).ok();
        let me = Arc::new(Torrents {
            inner: Mutex::new(Inner {
                next_id: jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1,
                jobs: jobs.into_iter().map(Slot::new).collect(),
                looks: vec![],
                asked: HashMap::new(),
                gone: vec![],
                session: None,
                told: Dict::default(),
                unused: None,
                port: 0,
                deaf: None,
                moved: (0, 0),
                gauges: Default::default(),
                history: VecDeque::new(),
                speed: 0.0,
                up: 0.0,
                paid: 0,
                save: false,
                watched: None,
                detail: Arc::default(),
                incoming: vec![],
            }),
            eng,
            store,
            fixed,
            stop: AtomicBool::new(false),
            saving: Mutex::new(()),
            server: Default::default(),
            relay,
        });
        let t = me.clone();
        spawn("torrents", move || t.manage());
        Ok(me)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ── Looking at links ─────────────────────────────────────────────────────

    /// Begins to find out what's behind a magnet link.
    pub fn look(&self, magnet: &str) -> Result<u64, String> {
        Info::magnet(magnet)?;
        let mut g = self.lock();
        let id = g.next_id;
        g.next_id += 1;
        g.looks.push(Look { id, magnet: magnet.into(), inside: false, found: None, peers: vec![], live: Live::default() });
        Ok(id)
    }

    pub fn looked(&self, id: u64) -> Option<Looked> {
        self.lock().looks.iter().find(|l| l.id == id).map(|l| Looked { found: l.found.clone(), peers: l.live.peers, addresses: l.peers.clone() })
    }

    pub fn unlook(&self, id: u64) {
        let mut g = self.lock();
        if let Some(i) = g.looks.iter().position(|l| l.id == id) {
            let l = g.looks.remove(i);
            if let (true, Some(s)) = (l.inside, &g.session) {
                let _ = s.tell("remove", id);
            }
        }
    }

    /// The one on the list that's the same.
    pub fn same(&self, i: &Info) -> Option<Job> {
        self.lock().jobs.iter().find(|s| i.same(&s.j.v1, &s.j.v2)).map(|s| s.j.clone())
    }

    // ── The list ─────────────────────────────────────────────────────────────

    /// Puts a torrent on the list, unless it's there already.
    pub fn add(&self, n: New) -> Result<u64, String> {
        let info = match &n.torrent {
            Some(t) => Info::read(t)?,
            None => Info::magnet(&n.magnet)?,
        };
        if self.same(&info).is_some() {
            return Err(format!("{} is on the list already", info.name));
        }
        let mut g = self.lock();
        let id = g.next_id;
        g.next_id += 1;
        let known = n.torrent.is_some();
        if let Some(t) = &n.torrent {
            self.store.write(&format!("{id}.torrent"), t).map_err(|e| format!("Couldn't save the torrent: {e}"))?;
        }
        let mut s = Slot::new(Job {
            id, v1: info.v1.clone(), v2: info.v2.clone(), size: info.wanted(&n.prio), known, dest: n.dest, prio: n.prio, file: n.file, sequential: n.sequential, added: now(),
            magnet: if n.magnet.is_empty() { info.magnet.clone() } else { n.magnet },
            name: if info.name.is_empty() { "Torrent".into() } else { info.name.clone() },
            status: State(if n.later { Status::Paused } else { Status::Queued }),
            ..Default::default()
        });
        s.peers = n.peers;
        s.info = known.then(|| Arc::new(info));
        g.jobs.push(s);
        g.save = true;
        Ok(id)
    }

    /// Gives a torrent on the list more trackers; returns how many are new.
    pub fn track(&self, id: u64, more: &[String]) -> usize {
        let mut g = self.lock();
        let g = &mut *g;
        let Some(i) = g.jobs.iter().position(|s| s.j.id == id) else { return 0 };
        let have = self.info(&mut g.jobs[i]).map(|i| i.trackers.clone()).unwrap_or_default();
        let s = &mut g.jobs[i];
        let new: Vec<String> = more.iter().filter(|t| !have.contains(t) && !s.j.trackers.contains(t)).cloned().collect();
        s.j.trackers.extend(new.iter().cloned());
        if let (true, Some(ses)) = (s.inside(), &g.session) {
            let _ = ses.ask("track", Dict::default().with("id", id).with("trackers", list(more)));
        }
        g.save = true;
        new.len()
    }

    pub fn untrack(&self, id: u64, url: &str) {
        self.with(&[id], |s, ses| {
            s.j.trackers.retain(|t| t != url);
            if let (true, Some(ses)) = (s.inside(), ses) {
                let _ = ses.ask("untrack", Dict::default().with("id", id).with("url", url));
                let _ = ses.tell("save", id);
            }
        });
    }

    /// Asks everyone again who has this.
    pub fn announce(&self, ids: &[u64]) {
        self.with(ids, |s, ses| if let (Mode::Run | Mode::Share | Mode::Look, Some(ses)) = (&s.mode, ses) { _ = ses.tell("announce", s.j.id) });
    }

    pub fn pause(&self, ids: &[u64]) {
        self.with(ids, |s, _| match s.j.status.0 {
            Status::Queued | Status::Active | Status::Checking => s.j.status.0 = Status::Paused,
            Status::Done => s.j.sharing = false,
            _ => {}
        });
    }

    /// Continues paused torrents, and tries failed ones again.
    pub fn resume(&self, ids: &[u64]) {
        self.with(ids, |s, _| if matches!(s.j.status.0, Status::Paused | Status::Failed) {
            (s.j.status.0, s.j.error, s.after) = (Status::Queued, None, None);
        });
    }

    pub fn retry_failed(&self) {
        let ids: Vec<u64> = self.lock().jobs.iter().filter(|s| s.j.status.0 == Status::Failed).map(|s| s.j.id).collect();
        self.resume(&ids);
    }

    /// Shares finished torrents from now on, or stops that.
    pub fn share(&self, ids: &[u64], on: bool) {
        let (rule, ratio) = self.eng.with_settings(|s| (s.share, s.share_ratio));
        self.with(ids, |s, _| if s.j.status.0 == Status::Done && s.j.extracted.is_none() {
            (s.j.sharing, s.j.note) = (on, None);
            // Asked for by hand, so the settings don't end it at once.
            if on && !goes_on(&s.j, rule, ratio) {
                s.j.share = Some(Share::Forever);
            }
        });
    }

    /// Says how long these are shared, `None` for as in the settings.
    pub fn set_share(&self, ids: &[u64], how: Option<Share>) {
        let (rule, ratio) = self.eng.with_settings(|s| (s.share, s.share_ratio));
        self.with(ids, |s, _| {
            s.j.share = how;
            if s.j.status.0 == Status::Done && s.j.extracted.is_none() {
                s.j.sharing = goes_on(&s.j, rule, ratio) && (s.j.sharing || how == Some(Share::Forever));
            }
        });
    }

    /// Fetches files from their beginning on.
    pub fn set_sequential(&self, ids: &[u64], on: bool) {
        self.with(ids, |s, ses| {
            s.j.sequential = on;
            if let (true, Some(ses)) = (s.inside(), ses) {
                let _ = ses.ask("sequential", Dict::default().with("id", s.j.id).with("on", on));
            }
        });
    }

    /// Reads everything that's there and finds out what's right.
    pub fn recheck(&self, ids: &[u64]) {
        self.with(ids, |s, _| if s.j.known && s.j.extracted.is_none() {
            s.recheck = true;
            if s.j.status.0 != Status::Active {
                (s.j.status.0, s.j.error, s.j.note) = (Status::Queued, None, None);
            }
        });
    }

    pub fn set_high(&self, ids: &[u64], on: bool) {
        self.with(ids, |s, _| s.j.high = on);
    }

    /// Chooses which files are fetched.
    pub fn choose(&self, id: u64, prio: &str) {
        let mut g = self.lock();
        let g = &mut *g;
        let Some(s) = g.jobs.iter_mut().find(|s| s.j.id == id) else { return };
        let Some(info) = self.info(s) else { return };
        s.j.prio = prio.into();
        s.has = None;
        s.j.size = info.wanted(prio);
        s.j.done = (0..info.files.len()).filter(|i| wants(prio, *i)).map(|i| s.j.files.get(i).copied().unwrap_or(0)).sum::<u64>().min(s.j.size);
        if s.j.status.0 == Status::Done && s.j.done < s.j.size && s.j.extracted.is_none() {
            (s.j.status.0, s.j.sharing) = (Status::Queued, false);
        }
        if let (true, Some(ses)) = (s.inside(), &g.session) {
            let _ = ses.ask("prio", Dict::default().with("id", id).with("prio", s.prio().as_str()));
        }
        g.save = true;
    }

    /// Puts its files somewhere else.
    pub fn move_to(&self, ids: &[u64], dir: &Path) {
        self.with(ids, |s, _| if s.j.dest != dir && s.work.is_none() && s.j.extracted.is_none() {
            if s.j.known && s.j.placed { s.todo = Some(Todo::Move(dir.into())) } else { s.j.dest = dir.into() }
        });
    }

    /// Gives its folder or only file another name.
    pub fn rename(&self, id: u64, name: &str) {
        let name = safe_name(name);
        self.with(&[id], |s, _| if s.j.known && s.work.is_none() && s.j.extracted.is_none() {
            s.todo = Some(Todo::Rename(name.clone()));
        });
    }

    /// Puts these before everything else that's waiting.
    pub fn move_to_top(&self, ids: &[u64]) {
        let mut g = self.lock();
        let waits = |s: &Slot| matches!(s.j.status.0, Status::Queued | Status::Paused);
        let Some(at) = g.jobs.iter().position(waits) else { return };
        let rest = g.jobs.split_off(at);
        let (first, rest): (Vec<_>, Vec<_>) = rest.into_iter().partition(|s| waits(s) && ids.contains(&s.j.id));
        g.jobs.extend(first);
        g.jobs.extend(rest);
        g.save = true;
    }

    /// Stops everything, sharing included, or lets it go on.
    pub fn pause_all(&self, on: bool) {
        self.eng.set(|s| s.torrents_paused = on);
        let mut g = self.lock();
        for s in &mut g.jobs {
            match s.j.status.0 {
                Status::Active | Status::Checking if on => s.j.status.0 = Status::Queued,
                Status::Paused if !on => s.j.status.0 = Status::Queued,
                _ => {}
            }
        }
        g.save = true;
    }

    /// Takes torrents off the list, leaving their files.
    pub fn remove(&self, ids: &[u64]) {
        self.remove_with(ids, false);
    }

    pub fn remove_with(&self, ids: &[u64], files: bool) {
        let mut g = self.lock();
        let g = &mut *g;
        for id in ids {
            let Some(i) = g.jobs.iter().position(|s| s.j.id == *id) else { continue };
            let info = if files { self.info(&mut g.jobs[i]) } else { None };
            let s = g.jobs.remove(i);
            if let (true, Some(ses)) = (s.inside(), &g.session) {
                let _ = ses.tell("remove", *id);
            }
            if let Some(w) = &s.work {
                w.cancel.store(true, Ordering::Relaxed);
            }
            for e in ["torrent", "resume"] {
                let _ = fs::remove_file(self.store.dir.join(format!("{id}.{e}")));
            }
            // Before it was placed, whatever is there isn't its own.
            let Some(info) = info.filter(|_| s.j.placed) else { continue };
            let mut all = meta::places(&info, &s.j.names, &s.j.prio, &s.j.dest);
            for o in &mut g.jobs {
                if let Some(i) = self.info(o) {
                    let theirs = meta::places(&i, &o.j.names, &o.j.prio, &o.j.dest);
                    all.retain(|f| !theirs.contains(f));
                }
            }
            g.gone.push(Gone { files: all, dest: s.j.dest.clone(), at: Instant::now() + Duration::from_millis(if s.inside() { 1500 } else { 0 }) });
        }
        g.save = true;
    }

    pub fn clear_done(&self) {
        let ids: Vec<u64> = self.lock().jobs.iter().filter(|s| s.j.status.0 == Status::Done && !s.j.sharing).map(|s| s.j.id).collect();
        self.remove(&ids);
    }

    /// Its archives were extracted to `to`, and are gone.
    pub fn extracted(&self, id: u64, to: &Path, note: Option<String>) {
        self.with(&[id], |s, _| (s.j.extracted, s.j.sharing, s.j.note) = (Some(to.into()), false, note.clone()));
    }

    fn with(&self, ids: &[u64], mut f: impl FnMut(&mut Slot, Option<&Session>)) {
        let mut g = self.lock();
        let ses = g.session.clone();
        g.jobs.iter_mut().filter(|s| ids.contains(&s.j.id)).for_each(|s| f(s, ses.as_deref()));
        g.save = true;
    }

    /// What's in a torrent, read when it's first needed.
    fn info(&self, s: &mut Slot) -> Option<Arc<Info>> {
        if s.info.is_none() && s.j.known {
            s.info = self.store.read(&format!("{}.torrent", s.j.id)).and_then(|b| Info::read(&b).ok()).map(Arc::new);
        }
        s.info.clone()
    }

    /// Where the files of a torrent are, but for those that another one on the
    /// list has as well.
    pub fn own_files(&self, id: u64) -> Vec<PathBuf> {
        let mut g = self.lock();
        let mut all = vec![];
        for s in g.jobs.iter_mut().filter(|s| s.j.id == id && s.j.placed) {
            all = self.info(s).map(|i| meta::places(&i, &s.j.names, &s.j.prio, &s.j.dest)).unwrap_or_default();
        }
        for s in g.jobs.iter_mut().filter(|s| s.j.id != id) {
            if let Some(i) = self.info(s) {
                let theirs: std::collections::HashSet<PathBuf> = meta::places(&i, &s.j.names, &s.j.prio, &s.j.dest).into_iter().collect();
                all.retain(|f| !theirs.contains(f));
            }
        }
        all
    }

    pub fn contents(&self, id: u64) -> Option<(Job, Arc<Info>)> {
        let mut g = self.lock();
        let s = g.jobs.iter_mut().find(|s| s.j.id == id)?;
        let i = self.info(s)?;
        Some((s.j.clone(), i))
    }

    /// Where a torrent is on the disk: its folder, or its only file.
    pub fn target(&self, id: u64) -> Option<PathBuf> {
        let (j, i) = self.contents(id)?;
        Some(j.extracted.clone().unwrap_or_else(|| j.dest.join(i.root(&j.names))))
    }

    pub fn view(&self) -> View {
        let mut g = self.lock();
        let now = Instant::now();
        for s in g.jobs.iter_mut().filter(|s| s.has.is_none() && s.j.known) {
            let Some(i) = self.info(s) else { continue };
            let wanted = || i.files.iter().enumerate().filter(|(n, f)| !f.pad && wants(&s.j.prio, *n)).map(|f| f.1.path.as_str());
            s.has = Some((wanted().any(crate::unpack::is_archive), wanted().any(|p| stream::kind(p).is_some())));
        }
        View {
            rows: g.jobs.iter().map(|s| Row {
                j: Job { files: vec![], names: vec![], prio: String::new(), ..s.j.clone() },
                speed: s.speed,
                up: s.up,
                live: s.live.clone(),
                task: s.work.as_ref().map(|w| (w.what, w.part.load(Ordering::Relaxed))).or(s.checking.map(|n| ("Checking", n)))
                    .or(s.playing.and_then(|p| p.1).filter(|_| s.j.status.0 == Status::Active).map(|n| ("Buffering", n))),
                again: s.after.filter(|_| s.j.status.0 == Status::Queued).map(|t| t.saturating_duration_since(now).as_secs() + 1),
                running: matches!(s.mode, Mode::Run | Mode::Share | Mode::Look),
                alone: matches!(s.mode, Mode::Run | Mode::Look) && s.fed.elapsed() > ALONE && s.live.peers == 0 && s.live.known_peers <= 0 && s.live.known_seeds <= 0,
                packed: s.has.is_some_and(|h| h.0),
                film: s.has.is_some_and(|h| h.1),
            }).collect(),
            speed: g.speed,
            up: g.up,
            history: g.history.iter().copied().collect(),
            port: if g.session.is_some() { g.port } else { 0 },
            deaf: g.deaf.clone(),
        }
    }

    /// Speed, average speed, bytes left and torrents left, for the tray icon.
    pub fn brief(&self) -> (f64, f64, u64, usize) {
        let g = self.lock();
        let recent: Vec<f32> = g.history.iter().rev().take(self.eng.limiter().telling(60)).copied().collect();
        let (n, b) = g.jobs.iter().filter(|s| s.open()).fold((0, 0), |(n, b), s| (n + 1, b + s.j.size.saturating_sub(s.j.done)));
        (g.speed, average(&recent), b, n)
    }

    /// The details of one torrent, kept current for as long as this is asked.
    pub fn detail(&self, id: u64, part: Part) -> Arc<Detail> {
        let mut g = self.lock();
        let g = &mut *g;
        let new = !matches!(g.watched, Some((i, p, t)) if i == id && p == part && t.elapsed() < Duration::from_secs(3));
        g.watched = Some((id, part, Instant::now()));
        if new || g.detail.id != id {
            let ses = g.session.clone();
            let Some(s) = g.jobs.iter_mut().find(|s| s.j.id == id) else { return Arc::default() };
            g.detail = Arc::new(self.look_into(s, ses.as_deref(), part));
        }
        g.detail.clone()
    }

    fn look_into(&self, s: &mut Slot, ses: Option<&Session>, part: Part) -> Detail {
        let info = self.info(s);
        let ask = |what: &str| ses.filter(|_| s.inside()).and_then(|x| x.ask("detail", Dict::default().with("id", s.j.id).with("part", what)).ok()).unwrap_or_default();
        let mut d = Detail { id: s.j.id, files: s.j.files.clone(), info: info.clone(), ..Default::default() };
        match part {
            Part::Files | Part::General => {
                let l = ask("files");
                let now: Vec<u64> = l.list("files").iter().map(|v| if let Value::Int(n) = v { (*n).max(0) as u64 } else { 0 }).collect();
                if !now.is_empty() && s.mode != Mode::Look {
                    d.files = now;
                }
            }
            Part::Peers => d.peers = ask("peers").dicts("peers").map(|p| Peer {
                ip: format!("{}:{}", p.text("ip"), p.num("port")), client: p.text("client"), down: p.many("down"), up: p.many("up"), got: p.many("got"), given: p.many("given"),
                progress: p.many("progress"), connecting: p.on("connecting"), web: p.on("web"), encrypted: p.on("encrypted"),
            }).collect(),
            Part::Trackers => {
                d.trackers = ask("trackers").dicts("trackers").map(|t| Tracker { url: t.text("url"), state: t.text("state"), error: t.text("error"), seeds: t.num("seeds"), peers: t.num("peers"), next: t.num("next") }).collect();
                if d.trackers.is_empty() {
                    let own = info.map(|i| i.trackers.clone()).unwrap_or_default();
                    d.trackers = own.iter().chain(&s.j.trackers).map(|u| Tracker { url: u.clone(), state: String::new(), error: String::new(), seeds: -1, peers: -1, next: -1 }).collect();
                }
            }
            Part::Pieces => {
                d.map = ask("pieces").text("map");
                if d.map.is_empty() && s.j.status.0 == Status::Done {
                    d.map = "2".repeat(info.map_or(0, |i| i.pieces as usize));
                }
            }
        }
        d
    }

    /// Torrent files that turned up in the watched folder.
    pub fn take_incoming(&self) -> Vec<PathBuf> {
        std::mem::take(&mut self.lock().incoming)
    }

    // ── Behind the scenes ────────────────────────────────────────────────────

    fn manage(self: Arc<Self>) {
        let old = Instant::now();
        let (mut sampled, mut saved, mut searched) = (old, old, None);
        while !self.stop.load(Ordering::Relaxed) {
            self.start_next();
            self.settle();
            self.report();
            if sampled.elapsed() >= Duration::from_millis(500) {
                self.sample(sampled.elapsed().as_secs_f64());
                sampled = Instant::now();
            }
            if saved.elapsed() >= Duration::from_secs(2) {
                self.save();
                saved = Instant::now();
            }
            if searched.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(3)) {
                self.search_folder();
                searched = Some(Instant::now());
            }
            let ses = self.lock().session.clone();
            match ses {
                // Returns early when something happens.
                Some(s) => {
                    if let Ok(d) = s.ask("wait", Dict::default().with("ms", 150i64)) {
                        d.dicts("news").for_each(|n| self.hear(n));
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
                None => std::thread::sleep(Duration::from_millis(150)),
            }
        }
    }

    fn start_next(&self) {
        let (paused, most) = self.eng.with_settings(|s| (s.torrents_paused, s.max_torrents.max(1)));
        if paused {
            return;
        }
        let mut g = self.lock();
        let now = Instant::now();
        loop {
            let ready = |s: &Slot| s.j.status.0 == Status::Queued && s.after.is_none_or(|t| t <= now) && s.todo.is_none() && s.work.is_none();
            let running = g.jobs.iter().filter(|s| matches!(s.j.status.0, Status::Active | Status::Checking) && !s.j.high && !(s.fed.elapsed() > STALLED && s.mode != Mode::Out && s.checking.is_none())).count();
            let next = g.jobs.iter().position(|s| s.j.high && ready(s)).or_else(|| g.jobs.iter().position(ready).filter(|_| running < most));
            let Some(i) = next else { return };
            let s = &mut g.jobs[i];
            (s.j.status.0, s.j.error, s.after, s.fed) = (Status::Active, None, None, now);
            g.save = true;
        }
    }

    /// Makes what libtorrent does agree with the list.
    fn settle(self: &Arc<Self>) {
        let set = self.eng.with_settings(Clone::clone);
        let mut g = self.lock();
        let g = &mut *g;
        for i in (0..g.gone.len()).rev().filter(|i| g.gone[*i].at <= Instant::now()).collect::<Vec<_>>() {
            clear(g.gone.remove(i));
        }
        for i in 0..g.jobs.len() {
            let s = &mut g.jobs[i];
            let run = matches!(s.j.status.0, Status::Active | Status::Checking);
            let share = s.j.status.0 == Status::Done && s.j.sharing && !set.torrents_paused;
            let stay = (run || share) && s.todo.is_none() && s.work.is_none();
            let step = match &s.mode {
                Mode::Leaving(t) => {
                    if t.elapsed() > Duration::from_secs(8) {
                        self.let_go(g, i);
                    }
                    continue;
                }
                Mode::Out if s.todo.is_some() && s.work.is_none() => {
                    self.work(g, i);
                    continue;
                }
                Mode::Out if !stay => continue,
                Mode::Out => self.enter(g, i, &set, share),
                Mode::Share if stay && run => self.change(g, i, Mode::Run),
                Mode::Run if stay && share => {
                    s.mode = Mode::Share;
                    Ok(())
                }
                _ if stay && run && s.recheck && s.mode == Mode::Run => {
                    s.recheck = false;
                    let id = s.j.id;
                    g.session.as_ref().map_or(Ok(()), |x| x.tell("recheck", id).map(|_| ()))
                }
                _ if stay => Ok(()),
                // Nothing is worth saving yet.
                Mode::Look | Mode::Check(_) => {
                    self.let_go(g, i);
                    Ok(())
                }
                _ => {
                    self.leave(g, i);
                    Ok(())
                }
            };
            if let Err(e) = step {
                let s = &mut g.jobs[i];
                if e.contains("already") && s.mode == Mode::Out {
                    // Its predecessor is still on the way out.
                    if run {
                        (s.j.status.0, s.after) = (Status::Queued, Some(Instant::now() + Duration::from_secs(1)));
                    }
                } else if share {
                    (s.j.sharing, s.j.note) = (false, Some(format!("Can't be shared: {e}")));
                } else {
                    (s.j.status.0, s.j.error) = (Status::Failed, Some(e));
                }
                g.save = true;
            }
        }
        for i in 0..g.looks.len() {
            if !g.looks[i].inside && g.looks[i].found.is_none() {
                let (id, magnet) = (g.looks[i].id, g.looks[i].magnet.clone());
                let r = self.session(g, &set).and_then(|s| s.ask("add", self.look_request(id, &magnet, &set)));
                match r {
                    Ok(_) => g.looks[i].inside = true,
                    Err(e) if e.contains("already") => {}
                    Err(e) => g.looks[i].found = Some(Err(e)),
                }
            }
        }
        self.tune(g, &set);
        let coming = g.looks.iter().any(|l| l.inside) || g.jobs.iter().any(|s| matches!(s.mode, Mode::Run | Mode::Look));
        self.eng.want_peers(coming && self.smart(g) != ProxyMode::Off);
        // Without anything to do there's no need to be reachable.
        let needed = g.jobs.iter().any(Slot::inside) || g.looks.iter().any(|l| l.inside);
        if needed || g.session.is_none() {
            g.unused = None;
        } else if g.unused.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(20) {
            if let Some(s) = g.session.take() {
                self.keep_network(&s);
                // Saying goodbye to trackers takes a moment.
                spawn("goodbye", move || drop(s));
            }
        }
    }

    fn session(&self, g: &mut Inner, set: &Settings) -> Result<Arc<Session>, String> {
        if let Some(s) = &g.session {
            return Ok(s.clone());
        }
        let c = self.conf(g, set);
        let s = Session::open(&c, &self.store.read(DHT).unwrap_or_default()).map(Arc::new).ok_or("The torrent engine didn't start")?;
        (g.session, g.told, g.deaf, g.port) = (Some(s.clone()), c, None, set.torrent_port);
        Ok(s)
    }

    fn conf(&self, g: &Inner, set: &Settings) -> Dict {
        let mode = self.smart(g);
        match self.relay.as_ref().filter(|_| mode != ProxyMode::Off) {
            Some(r) => conf(set).over(&led(r, mode == ProxyMode::Always, self.eng.peer_proxies() > 0)),
            None => conf(set),
        }.over(&self.fixed)
    }

    /// How free proxies are used right now. A private tracker may shut out
    /// people who turn up under many addresses, so not for its torrents.
    fn smart(&self, g: &Inner) -> ProxyMode {
        let private = |s: &Slot| (s.inside() || s.j.status.0 == Status::Active) && s.info.as_ref().is_some_and(|i| i.private);
        if g.jobs.iter().any(private) { ProxyMode::Off } else { self.eng.peer_mode() }
    }

    fn keep_network(&self, s: &Session) {
        if let Some(b) = s.ask("state", Dict::default()).ok().and_then(|d| d.bytes("state").map(Vec::from)) {
            let _ = self.store.write(DHT, &b);
        }
    }

    /// Passes changed settings on.
    fn tune(&self, g: &mut Inner, set: &Settings) {
        let Some(s) = g.session.clone() else { return };
        let c = self.conf(g, set);
        let new = c.but(&g.told);
        if !new.is_empty() {
            // From now on only by proxies, so the others have to go.
            if g.told.on("enable_incoming_tcp") && !c.on("enable_incoming_tcp") {
                let _ = s.ask("settings", Dict::default().with("set", Dict::default().with("connections_limit", 1i64)));
                let _ = s.ask("settings", Dict::default().with("set", Dict::default().with("connections_limit", set.torrent_conns)));
            }
            let _ = s.ask("settings", Dict::default().with("set", new));
            g.told = g.told.clone().over(&c);
        }
    }

    fn look_request(&self, id: u64, magnet: &str, set: &Settings) -> Dict {
        let parts = self.store.dir.join("parts").display().to_string();
        let more = meta::for_all(set);
        Dict::default().with("id", id).with("magnet", magnet).with("dir", parts.as_str()).with("look", true).with("nopex", !set.torrent_pex).with("trackers", list(&more))
    }

    /// Hands a torrent to libtorrent.
    fn enter(&self, g: &mut Inner, i: usize, set: &Settings, share: bool) -> Result<(), String> {
        let id = g.jobs[i].j.id;
        if !g.jobs[i].j.known {
            let ses = self.session(g, set)?;
            let s = &mut g.jobs[i];
            ses.ask("add", self.look_request(id, &s.j.magnet, set).with("peers", addresses(&s.peers)))?;
            (s.mode, s.counted, s.fed) = (Mode::Look, None, Instant::now());
            return Ok(());
        }
        let info = self.info(&mut g.jobs[i]).ok_or("Its torrent file has gone. Add it again to continue")?;
        let mut check = vec![];
        if !g.jobs[i].j.placed {
            let dest = g.jobs[i].j.dest.clone();
            let mut taken = vec![];
            for k in (0..g.jobs.len()).filter(|k| *k != i) {
                let o = &mut g.jobs[k];
                if o.j.dest == dest && o.j.placed {
                    if let Some(x) = self.info(o) {
                        taken.push(x.root(&o.j.names));
                    }
                }
            }
            let j = &mut g.jobs[i].j;
            j.names = meta::safe_names(&info, &dest);
            let is_taken = |r: &str| taken.iter().any(|t| t == r);
            match meta::there(&info, &j.names, &j.prio, &dest) {
                _ if is_taken(&info.root(&j.names)) => j.names = meta::beside(&info, &j.names, &dest, is_taken),
                There::Others => j.names = meta::beside(&info, &j.names, &dest, is_taken),
                There::Maybe(v) => check = v,
                There::Nothing => {}
            }
            j.placed = check.is_empty();
        }
        let j = &g.jobs[i].j;
        if check.is_empty() && !share {
            let there = j.dest.ancestors().find(|d| d.exists()).unwrap_or(&j.dest);
            let need = j.size.saturating_sub(j.done);
            if let Some(free) = free_space(there).filter(|f| *f < need) {
                return Err(format!("Not enough space: needs {}, {} free", crate::fmt::size(need), crate::fmt::size(free)));
            }
            fs::create_dir_all(&j.dest).map_err(|e| disk_error(&e, &j.dest))?;
        }
        // libtorrent only takes a path from the folder it saves to. Going up too
        // far does no harm. The one for Windows was taught to take a whole one,
        // as there's no way up to another drive.
        let parts = self.store.dir.join("parts").display().to_string();
        let parts = if cfg!(windows) { parts } else { format!("{}{}", "../".repeat(40), parts.trim_start_matches('/')) };
        let mut more = j.trackers.clone();
        if !info.private {
            more.extend(meta::for_all(set));
        }
        let names: Vec<Value> = j.names.iter().map(|(n, p)| Value::from(vec![Value::from(*n), Value::from(p.as_str())])).collect();
        let torrent = self.store.read(&format!("{id}.torrent")).ok_or("Its torrent file has gone. Add it again to continue")?;
        let mut d = Dict::default().with("id", id).with("torrent", torrent).with("magnet", j.magnet.as_str()).with("dir", j.dest.display().to_string().as_str()).with("parts", parts.as_str())
            .with("prio", g.jobs[i].prio().as_str()).with("names", names).with("trackers", list(&more)).with("peers", addresses(&g.jobs[i].peers))
            .with("sequential", j.sequential).with("check", !check.is_empty()).with("share", share).with("nopex", !set.torrent_pex).with("conns", (set.torrent_conns * 2 / 3).max(10));
        let fresh = std::mem::take(&mut g.jobs[i].recheck);
        if let Some(r) = self.store.read(&format!("{id}.resume")).filter(|_| !fresh) {
            d = d.with("resume", r);
        }
        self.session(g, set)?.ask("add", d)?;
        let s = &mut g.jobs[i];
        (s.counted, s.fed, s.saved) = (None, Instant::now(), Instant::now());
        s.mode = if share { Mode::Share } else if check.is_empty() { Mode::Run } else {
            s.j.status.0 = Status::Checking;
            Mode::Check(check)
        };
        self.play_on(g, i);
        Ok(())
    }

    /// Lets one that libtorrent has carry on in another way.
    fn change(&self, g: &mut Inner, i: usize, to: Mode) -> Result<(), String> {
        let id = g.jobs[i].j.id;
        if let Some(s) = &g.session {
            s.ask("prio", Dict::default().with("id", id).with("prio", g.jobs[i].prio().as_str()))?;
            s.tell("resume", id)?;
        }
        (g.jobs[i].mode, g.jobs[i].fed) = (to, Instant::now());
        Ok(())
    }

    /// What's being played comes first, also after a break.
    fn play_on(&self, g: &Inner, i: usize) {
        let s = &g.jobs[i];
        if let (Some((file, _)), Mode::Run, Some(x)) = (s.playing, &s.mode, &g.session) {
            let _ = x.ask("play", Dict::default().with("id", s.j.id).with("file", file));
        }
    }

    /// Stops one; once its progress is saved, libtorrent forgets it.
    fn leave(&self, g: &mut Inner, i: usize) {
        let ses = g.session.clone();
        let s = &mut g.jobs[i];
        let files = self.look_into(s, ses.as_deref(), Part::Files).files;
        if !files.is_empty() {
            s.j.files = files;
        }
        if let Some(x) = &ses {
            let _ = x.tell("pause", s.j.id);
            let _ = x.tell("save", s.j.id);
        }
        (s.mode, s.speed, s.up, s.checking, s.live) = (Mode::Leaving(Instant::now()), 0.0, 0.0, None, Live::default());
        g.save = true;
    }

    fn let_go(&self, g: &mut Inner, i: usize) {
        let s = &mut g.jobs[i];
        if let Some(x) = &g.session {
            let _ = x.tell("remove", s.j.id);
        }
        (s.mode, s.speed, s.up, s.checking, s.live) = (Mode::Out, 0.0, 0.0, None, Live::default());
    }

    /// Something happened to a torrent.
    fn hear(&self, n: &Dict) {
        let (id, what) = (n.num("id").max(0) as u64, n.text("what"));
        let mut g = self.lock();
        let g = &mut *g;
        if what == "deaf" {
            g.deaf = Some(n.text("error"));
            return;
        }
        let Some(ses) = g.session.clone() else { return };
        let contents = || -> Option<(Vec<u8>, Info, Vec<(String, u16)>)> {
            let d = ses.ask("detail", Dict::default().with("id", id).with("part", "meta")).ok()?;
            let b = d.bytes("torrent")?.to_vec();
            let i = Info::read(&b).ok()?;
            Some((b, i, d.dicts("peers").map(|p| (p.text("ip"), p.num("port") as u16)).collect()))
        };
        if let Some(l) = g.looks.iter_mut().find(|l| l.id == id) {
            if what == "meta" && l.found.is_none() {
                match contents() {
                    Some((b, i, p)) => (l.found, l.peers) = (Some(Ok((b, i))), p),
                    None => l.found = Some(Err("What's in this torrent couldn't be read".into())),
                }
                l.inside = false;
                let _ = ses.tell("remove", id);
            }
            return;
        }
        let Some(i) = g.jobs.iter().position(|s| s.j.id == id) else { return };
        let mode = g.jobs[i].mode.clone();
        match (what.as_str(), mode) {
            ("meta", Mode::Look) => {
                let found = contents();
                self.let_go(g, i);
                let s = &mut g.jobs[i];
                match found {
                    Some((b, info, peers)) if self.store.write(&format!("{id}.torrent"), &b).is_ok() => {
                        (s.j.known, s.j.size, s.j.name) = (true, info.wanted(&s.j.prio), info.name.clone());
                        (s.j.v1, s.j.v2) = (info.v1.clone(), info.v2.clone());
                        s.info = Some(Arc::new(info));
                        s.peers = peers;
                    }
                    _ => (s.j.status.0, s.j.error) = (Status::Failed, Some("What's in this torrent couldn't be read".into())),
                }
                g.save = true;
            }
            ("resume", m) => {
                if let Some(b) = n.bytes("resume") {
                    let _ = self.store.write(&format!("{id}.resume"), b);
                }
                if matches!(m, Mode::Leaving(_)) {
                    self.let_go(g, i);
                }
            }
            ("unsaved", Mode::Leaving(_)) => self.let_go(g, i),
            ("checked", Mode::Check(found)) => {
                let s = &mut g.jobs[i];
                let Some(info) = self.info(s) else { return };
                let got = self.look_into(s, Some(&ses), Part::Files).files;
                (s.checking, s.j.status.0) = (None, Status::Active);
                match meta::strangers(&info, &s.j.names, &s.j.dest, &found, &got) {
                    Some(v) if v.is_empty() => {
                        (s.j.placed, s.j.found, s.mode) = (true, true, Mode::Run);
                        let _ = ses.tell("resume", id);
                        self.play_on(g, i);
                    }
                    other => {
                        // Those files stay as they are; this one's get other names.
                        match other {
                            Some(v) => for f in v {
                                let new = meta::aside(&info.path(f, &s.j.names), &s.j.dest);
                                s.j.names.retain(|n| n.0 != f);
                                s.j.names.push((f, new));
                            },
                            None => s.j.names = meta::beside(&info, &s.j.names, &s.j.dest, |_| false),
                        }
                        s.j.placed = true;
                        self.let_go(g, i);
                    }
                }
                g.save = true;
            }
            _ => {}
        }
    }

    /// Asks how everything is going, and acts on what's finished.
    fn sample(&self, secs: f64) {
        let set = self.eng.with_settings(Clone::clone);
        let ses = self.lock().session.clone();
        let st = ses.as_ref().and_then(|s| s.ask("status", Dict::default()).ok()).unwrap_or_default();
        let now = Instant::now();
        let mut g = self.lock();
        let g = &mut *g;
        if ses.is_some() {
            g.port = st.num("port") as u16;
        }
        let (mut down, mut up) = (0, 0);
        g.asked.retain(|id, _| st.dicts("torrents").any(|t| t.num("id") as u64 == *id));
        for t in st.dicts("torrents") {
            let id = t.num("id") as u64;
            let a = g.asked.entry(id).or_insert((Instant::now(), 0));
            if AGAIN.get(a.1).is_some_and(|s| a.0.elapsed().as_secs() >= *s) {
                a.1 += 1;
                if let Some(ses) = ses.as_ref().filter(|_| set.torrent_dht && !t.on("finished") && t.num("known_peers") < PLENTY) {
                    let _ = ses.tell("dht", id);
                }
            }
            let live = Live { peers: t.many("peers"), seeds: t.many("seeds"), known_peers: t.num("known_peers"), known_seeds: t.num("known_seeds"), copies: t.many("copies"), wasted: t.many("wasted") };
            if let Some(l) = g.looks.iter_mut().find(|l| l.id == id) {
                l.live = live;
                continue;
            }
            let Some(i) = g.jobs.iter().position(|s| s.j.id == id) else { continue };
            let s = &mut g.jobs[i];
            let (got, given) = (t.many("got"), t.many("given"));
            let (a, b) = s.counted.replace((t.many("came"), t.many("went"))).map_or((0, 0), |(x, y)| (t.many("came").saturating_sub(x), t.many("went").saturating_sub(y)));
            if s.mode == Mode::Look {
                s.live = live;
                continue;
            }
            down += a;
            up += b;
            if a > 0 {
                s.fed = Instant::now();
            }
            let smooth = |old: f64, new: u64| { let v = old * 0.7 + new as f64 / secs * 0.3; if v < 64.0 { 0.0 } else { v } };
            (s.speed, s.up, s.live) = (smooth(s.speed, a), smooth(s.up, b), live);
            if s.j.status.0 == Status::Active {
                s.j.took += (secs * 1000.0) as u64;
            }
            (s.j.got, s.j.given) = (s.j.got.max(got), s.j.given.max(given));
            if t.many("seen") > 0 {
                s.j.seen = t.many("seen");
            }
            let state = t.num("state");
            let checking = matches!(state, 1 | 7);
            s.checking = checking.then(|| (t.many("progress") / 10_000) as u32);
            if matches!(s.mode, Mode::Leaving(_) | Mode::Check(_)) {
                continue;
            }
            if let Some(e) = t.get("error").map(|_| t.text("error")) {
                let e = if t.num("code") != 0 { disk_error(&io::Error::from_raw_os_error(t.num("code") as i32), &s.j.dest) } else { e };
                if s.mode == Mode::Share { (s.j.sharing, s.j.note) = (false, Some(format!("Sharing stopped: {e}"))) } else { (s.j.status.0, s.j.error) = (Status::Failed, Some(e)) }
                g.save = true;
                continue;
            }
            if s.mode == Mode::Share {
                if !checking && !t.on("finished") {
                    (s.j.sharing, s.j.note) = (false, Some("Some of its files have gone or changed, so it can't be shared".into()));
                } else if !goes_on(&s.j, set.share, set.share_ratio) {
                    s.j.sharing = false;
                }
                g.save |= !s.j.sharing;
                continue;
            }
            if matches!(s.j.status.0, Status::Active | Status::Checking) {
                s.j.status.0 = if checking { Status::Checking } else { Status::Active };
                if !checking {
                    // libtorrent counts whole pieces, which can reach into files that aren't wanted.
                    s.j.done = t.many("done").min(s.j.size);
                }
                if matches!(state, 4 | 5) && t.on("written") && !s.recheck && t.many("done") >= t.many("wanted") {
                    self.finish(g, i, &set);
                    continue;
                }
            }
            if t.on("unsaved") && s.saved.elapsed() > Duration::from_secs(60) {
                s.saved = Instant::now();
                if let Some(x) = &ses {
                    let _ = x.tell("save", id);
                }
            }
        }
        (g.moved.0, g.moved.1) = (g.moved.0 + down, g.moved.1 + up);
        (g.speed, g.up) = (g.gauges.0.add(now, g.moved.0), g.gauges.1.add(now, g.moved.1));
        g.history.push_back(g.speed as f32);
        while g.history.len() > 120 {
            g.history.pop_front();
        }
        // The speed limit is for everything together: what came here is taken
        // from the others' share, and what they leave is ours.
        let limiter = self.eng.limiter();
        limiter.debit(down);
        let paid = limiter.paid();
        let others = (paid - std::mem::replace(&mut g.paid, paid).min(paid)) as f64 / secs;
        let ours = match limiter.rate() {
            0 => 0,
            r => (r as f64 - others).max(r as f64 / 2.0) as u64,
        };
        if let Some(x) = &ses {
            // What was asked for in advance has to come before a jump in a film
            // takes effect.
            let plays = g.jobs.iter().any(|s| s.playing.is_some() && s.mode == Mode::Run);
            // With a limit, a fast peer's share is saved up for twenty ticks and
            // then comes at once, so those have to be short.
            let c = Dict::default().with("download_rate_limit", ours).with("request_queue_time", if plays || ours > 0 { 1i64 } else { 3 }).with("tick_interval", if ours > 0 { 100i64 } else { 500 });
            if !c.but(&g.told).is_empty() {
                let _ = x.ask("settings", Dict::default().with("set", c.clone()));
                g.told = std::mem::take(&mut g.told).over(&c);
            }
        }
        if let Some((id, part, t)) = g.watched {
            if t.elapsed() < Duration::from_secs(3) {
                if let Some(s) = g.jobs.iter_mut().find(|s| s.j.id == id) {
                    g.detail = Arc::new(self.look_into(s, ses.as_deref(), part));
                }
            }
        }
    }

    fn finish(&self, g: &mut Inner, i: usize, set: &Settings) {
        let s = &mut g.jobs[i];
        let info = self.info(s);
        s.j.files = info.map(|x| x.files.iter().enumerate().map(|(i, f)| if wants(&s.j.prio, i) { f.size } else { 0 }).collect()).unwrap_or_default();
        (s.j.status.0, s.j.done, s.j.error, s.speed) = (Status::Done, s.j.size, None, 0.0);
        if s.j.finished == 0 {
            s.j.finished = now();
        }
        s.j.sharing = goes_on(&s.j, set.share, set.share_ratio);
        if let Some(x) = &g.session {
            let _ = x.tell("save", s.j.id);
        }
        if let Some(f) = s.j.file.take_if(|_| set.torrent_tidy) {
            // Only if it's still the same one.
            if read_file(&f).is_ok_and(|(_, i)| i.same(&s.j.v1, &s.j.v2)) {
                let _ = fs::remove_file(f);
            }
        }
        g.save = true;
    }

    /// Moves or renames a torrent's files, on a thread of its own.
    fn work(self: &Arc<Self>, g: &mut Inner, i: usize) {
        let s = &mut g.jobs[i];
        let Some(todo) = s.todo.take() else { return };
        let Some(info) = self.info(s) else { return };
        let (dest, names) = match &todo {
            Todo::Move(d) => {
                let root = info.root(&s.j.names);
                (d.clone(), if d.join(&root).exists() { meta::beside(&info, &s.j.names, d, |_| false) } else { s.j.names.clone() })
            }
            Todo::Rename(n) => {
                if *n == info.root(&s.j.names) {
                    return;
                }
                if s.j.dest.join(n).exists() {
                    s.j.note = Some(format!("There's a “{n}” already, so the name stayed"));
                    return;
                }
                let new = (0..info.files.len()).filter(|i| !info.files[*i].pad).map(|i| {
                    let p = info.path(i, &s.j.names);
                    (i, match p.split_once('/') { Some((_, rest)) => format!("{n}/{rest}"), None => n.clone() })
                });
                (s.j.dest.clone(), new.collect())
            }
        };
        let old = meta::places(&info, &s.j.names, "", &s.j.dest);
        let new = meta::places(&info, &names, "", &dest);
        let all: Vec<(PathBuf, PathBuf)> = old.iter().cloned().zip(new).filter(|(a, b)| a != b).collect();
        let w = Work { what: "Moving", part: Arc::default(), cancel: Arc::default() };
        let (part, cancel, me, id, from) = (w.part.clone(), w.cancel.clone(), self.clone(), s.j.id, s.j.dest.clone());
        (s.work, s.j.note) = (Some(w), None);
        spawn("mover", move || {
            let total: u64 = all.iter().filter_map(|(f, _)| fs::metadata(f).ok()).map(|m| m.len()).sum::<u64>().max(1);
            let far = all.first().is_some_and(|(f, _)| drive(f) != drive(&dest));
            let mut copied = 0;
            let mut go = || -> Result<(), String> {
                if far {
                    if let Some(free) = dest.ancestors().find(|d| d.exists()).and_then(free_space).filter(|f| *f < total) {
                        return Err(format!("Not enough space there: needs {}, {} free", crate::fmt::size(total), crate::fmt::size(free)));
                    }
                }
                meta::relocate(&all, &mut |n| {
                    copied += n;
                    part.store((copied * 100 / total) as u32, Ordering::Relaxed);
                    !cancel.load(Ordering::Relaxed) && !me.stop.load(Ordering::Relaxed)
                }).map_err(|e| disk_error(&e, &dest))
            };
            let mut r = go();
            if r.is_err() {
                // Everything back to where it was.
                let back: Vec<_> = all.iter().filter(|(a, b)| !a.exists() && b.exists()).map(|(a, b)| (b.clone(), a.clone())).collect();
                if let Err(e) = meta::relocate(&back, &mut |_| true) {
                    r = Err(format!("{}, and some files are now in {}: {e}", r.unwrap_err(), dest.display()));
                }
                meta::sweep(&all.iter().map(|a| a.1.clone()).collect::<Vec<_>>(), &dest);
            } else {
                meta::sweep(&old, &from);
            }
            let mut g = me.lock();
            if let Some(s) = g.jobs.iter_mut().find(|s| s.j.id == id) {
                s.work = None;
                match r {
                    Ok(()) => (s.j.dest, s.j.names, s.j.placed) = (dest, names, true),
                    Err(e) => s.j.note = Some(e),
                }
            }
            g.save = true;
        });
    }

    /// Lets the engine know what "when everything has finished" waits for.
    fn report(&self) {
        let g = self.lock();
        self.eng.set_outside(2, g.jobs.iter().map(|s| (s.j.id, match s.j.status.0 {
            _ if s.work.is_some() => Stage::Coming,
            Status::Done | Status::Failed => Stage::Ended,
            Status::Paused => Stage::Paused,
            _ => Stage::Coming,
        })).collect());
    }

    /// Looks for new torrent files in the watched folder.
    fn search_folder(&self) {
        const SEEN: &str = "watched.json";
        let Some(dir) = self.eng.with_settings(|s| s.watch_folder.clone()) else {
            let _ = fs::remove_file(self.store.dir.join(SEEN));
            return;
        };
        let seen: Option<(PathBuf, Vec<(PathBuf, u64)>)> = self.store.load(SEEN);
        // What was there at the start isn't new.
        let known = seen.filter(|s| s.0 == dir).map(|s| s.1);
        let Ok(all) = fs::read_dir(&dir) else { return };
        let there: Vec<(PathBuf, u64)> = all.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent"))).filter_map(|p| {
            let m = fs::metadata(&p).ok()?;
            let t = m.modified().ok()?;
            // A new one may still be on its way.
            (m.is_file() && (known.is_none() || t.elapsed().is_ok_and(|e| e > Duration::from_secs(1)))).then(|| (p, t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())))
        }).collect();
        if known.as_ref() == Some(&there) {
            return;
        }
        if let Some(k) = &known {
            let new: Vec<PathBuf> = there.iter().filter(|t| !k.contains(t)).map(|t| t.0.clone()).collect();
            let (quiet, dest) = self.eng.with_settings(|s| (s.watch_quiet, s.torrent_dest.clone()));
            for f in new {
                if !quiet {
                    self.lock().incoming.push(f);
                } else if let Ok((b, _)) = read_file(&f) {
                    let _ = self.add(New { torrent: Some(b), file: Some(f), dest: dest.clone(), ..Default::default() });
                }
            }
        }
        let _ = self.store.write(SEEN, &serde_json::to_vec(&(dir, there)).unwrap_or_default());
    }

    fn save(&self) {
        let _one = self.saving.lock().unwrap_or_else(|p| p.into_inner());
        let data = {
            let mut g = self.lock();
            if !std::mem::take(&mut g.save) && !g.jobs.iter().any(Slot::inside) {
                return;
            }
            serde_json::to_vec(&g.jobs.iter().map(|s| &s.j).collect::<Vec<_>>()).unwrap_or_default()
        };
        if self.store.read(LIST).as_deref() != Some(&data[..]) {
            if let Err(e) = self.store.write(LIST, &data) {
                self.eng.notify(format!("Couldn't save the list of torrents: {e}"));
            }
        }
    }

    /// Stops everything and saves. Call once, before the engine's shutdown.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let ses = {
            let mut g = self.lock();
            let g = &mut *g;
            for i in 0..g.jobs.len() {
                match g.jobs[i].mode {
                    Mode::Run | Mode::Share => self.leave(g, i),
                    Mode::Look | Mode::Check(_) => self.let_go(g, i),
                    _ => {}
                }
            }
            g.session.clone()
        };
        let t = Instant::now();
        if let Some(s) = &ses {
            while t.elapsed() < Duration::from_secs(5) && self.lock().jobs.iter().any(|s| s.inside()) {
                if let Ok(d) = s.ask("wait", Dict::default().with("ms", 50i64)) {
                    d.dicts("news").for_each(|n| self.hear(n));
                }
            }
            self.keep_network(s);
        }
        if let Some(r) = &self.relay {
            r.shutdown();
        }
        while t.elapsed() < Duration::from_secs(5) && self.lock().jobs.iter().any(|s| s.work.is_some()) {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.lock().save = true;
        self.save();
        self.lock().session = None;
        // libtorrent tells the trackers; that may take a moment, not more.
        if let Some(s) = ses {
            let (tx, rx) = std::sync::mpsc::channel();
            spawn("goodbye", move || {
                drop(s);
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
        let gone = std::mem::take(&mut self.lock().gone);
        gone.into_iter().for_each(clear);
    }
}

impl Slot {
    /// A digit for every file, as libtorrent wants them.
    fn prio(&self) -> String {
        let n = self.info.as_ref().map_or(0, |i| i.files.len());
        (0..n).map(|i| (b'0' + prio_of(&self.j.prio, i)) as char).collect()
    }
}

/// Whether a finished torrent is still to be shared.
fn goes_on(j: &Job, rule: Share, ratio: u32) -> bool {
    match j.share.unwrap_or(rule) {
        Share::Never => false,
        Share::Forever => true,
        Share::Ratio => (j.given as u128) * 100 < j.got.max(j.size) as u128 * ratio as u128,
    }
}

fn clear(g: Gone) {
    for f in &g.files {
        let _ = fs::remove_file(f);
    }
    meta::sweep(&g.files, &g.dest);
}

use crate::sys::drive;

fn list(l: &[String]) -> Vec<Value> {
    l.iter().map(|t| Value::from(t.as_str())).collect()
}

fn addresses(l: &[(String, u16)]) -> Vec<Value> {
    l.iter().map(|(ip, port)| Value::from(vec![Value::from(ip.as_str()), Value::from(*port as i64)])).collect()
}
