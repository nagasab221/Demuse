//! The download engine. One manager thread decides what runs; each connection
//! is a worker thread that claims blocks, fetches, decrypts and writes them.
//! The window only ever reads a [`View`] and calls the methods on [`Engine`].

pub mod blocks;
mod finder;
mod peers;
pub use peers::Lead;
pub use finder::default_sources;
pub mod limiter;
mod pace;
pub mod pool;
mod scan;
pub mod store;
mod worker;

use crate::mega::api::{Api, Listing, RemoteFile};
use crate::mega::crypto::{self, FileKey};
use crate::net::{self, NetError, Patience, ProxyAddr, Url};
use crate::power::Power;
use crate::web::Kin;
use blocks::Blocks;
use limiter::Limiter;
use pool::{Pool, State};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use crate::sys::FileExt;
use std::time::{Duration, Instant};
use store::{safe_name, Entry, Op, ProxyMode, Settings, Status, Store};

const TICK: Duration = Duration::from_millis(200);
/// Look again at least this often, in case the IP address changed.
const RECHECK: Duration = Duration::from_secs(15 * 60);
/// Time to change one's mind about sleeping or shutting down.
const COUNTDOWN: Duration = Duration::from_secs(60);
/// Not worth a search for proxies while the own connection works.
const LITTLE: u64 = 256 << 20;

/// A file being downloaded right now.
pub(crate) struct Transfer {
    id: u64,
    size: u64,
    key: FileKey,
    handle: String,
    folder: Option<String>,
    file: File,
    blocks: Mutex<Blocks>,
    /// The file's first bytes as MEGA sends them, to test plain proxies with.
    start: OnceLock<Vec<u8>>,
    /// Plain proxies that brought parts of it.
    unsure: Mutex<HashSet<ProxyAddr>>,
    url: Mutex<Option<String>>,
    cancel: AtomicBool,
    workers: AtomicUsize,
    /// When it was stopped.
    stopped: std::sync::OnceLock<Instant>,
    received: AtomicU64,
    /// Blocks finished since progress was last saved.
    dirty: AtomicBool,
    /// Refusals in a row that aren't the network's fault.
    trouble: AtomicUsize,
    hold: Mutex<Option<Instant>>,
    checking: AtomicBool,
    checked: AtomicU64,
}

impl Transfer {
    fn held(&self, now: Instant) -> bool {
        self.hold.lock().unwrap().is_some_and(|t| t > now)
    }

    /// Nobody asks for this file again until `d` has passed.
    fn hold_for(&self, d: Duration) {
        *self.hold.lock().unwrap() = Some(Instant::now() + d);
    }

    fn url(&self, api: &Api) -> Result<Url, crate::mega::api::ApiError> {
        let mut u = self.url.lock().unwrap();
        if u.is_none() {
            *u = Some(api.download_url(&self.handle, self.folder.as_deref(), &self.cancel)?);
        }
        Url::parse(u.as_deref().unwrap_or("")).ok_or(crate::mega::api::ApiError::Temporary("MEGA gave an odd address".into()))
    }

    fn known_start(&self) -> Option<&Vec<u8>> {
        if self.start.get().is_none() && self.blocks.lock().unwrap().has(0) {
            let mut b = vec![0; finder::sample(self.size) as usize];
            self.file.read_exact_at(&mut b, 0).ok()?;
            self.key.apply(0, &mut b);
            let _ = self.start.set(b);
        }
        self.start.get()
    }

    fn forget_url(&self, old: &Url) {
        let mut u = self.url.lock().unwrap();
        if u.as_deref().and_then(Url::parse).as_ref() == Some(old) {
            *u = None;
        }
    }
}

struct Item {
    e: Entry,
    run: Option<Arc<Transfer>>,
    sampled: u64,
    speed: f64,
}

#[derive(Default)]
struct Direct {
    conns: usize,
    /// When MEGA says the limit resets.
    resets: Option<Instant>,
    next_probe: Option<Instant>,
    probing: bool,
    fails: u32,
    backoff: Option<Instant>,
}

#[derive(Clone, Default, Debug)]
pub struct Finder {
    pub running: bool,
    pub tested: usize,
    pub total: usize,
    last: Option<Instant>,
    asked: bool,
    /// It's only waiting for the other search.
    waits: bool,
    /// Rounds in a row that found nothing.
    barren: u32,
}

/// The proxies for one purpose, and the search for more.
#[derive(Default)]
struct Hunt {
    pool: Pool,
    finder: Finder,
    /// Addresses that didn't work, and when to try them again.
    dead: HashMap<ProxyAddr, Instant>,
    scores: finder::Scores,
    /// How often in a row nothing came through one.
    quiet: HashMap<ProxyAddr, u32>,
}

/// What proxies are looked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Goal {
    Mega,
    Peers,
}

struct Inner {
    settings: Settings,
    items: Vec<Item>,
    next_id: u64,
    /// What the files are grouped into: one download for each link added.
    ops: Vec<Op>,
    next_op: u64,
    /// Proxies for MEGA, and those that lead to other people's torrents. One
    /// that's good for the one is often no use for the other.
    mega: Hunt,
    peers: Hunt,
    /// Torrents have use for proxies right now, and how many connections
    /// through them they have.
    peers_wanted: bool,
    peer_conns: usize,
    direct: Direct,
    /// Files downloaded again after failing their check, once each.
    again: HashSet<u64>,
    /// Machines caught posing as MEGA.
    traps: HashSet<std::net::IpAddr>,
    /// Stopped transfers whose last progress is still to be saved.
    closing: Vec<Arc<Transfer>>,
    /// Data of removed files that's still to be deleted.
    cleaning: HashSet<PathBuf>,
    /// What to do, once, when everything has finished.
    power: Option<Power>,
    power_at: Option<Instant>,
    /// The files that `power` waits for.
    pending: Vec<u64>,
    /// The part of videos and ordinary downloads in that.
    outside: Vec<(u64, Stage)>,
    proxy_conns: usize,
    offline: bool,
    checking_net: bool,
    last_net_check: Option<Instant>,
    /// Failures since data last arrived.
    misses: usize,
    samples: VecDeque<(Instant, u64)>,
    history: VecDeque<f32>,
    speed: f64,
    save_queue: bool,
    save_settings: bool,
    notice: Option<String>,
}

impl Inner {
    /// Forgets downloads whose files have all been taken off the list.
    fn drop_empty(&mut self) {
        let used: HashSet<u64> = self.items.iter().map(|i| i.e.op).collect();
        self.ops.retain(|o| used.contains(&o.id));
    }

    /// A proxy forged MEGA's certificate. Nothing leaked, as the connection
    /// ended there, but that machine is never used again.
    fn hunt(&mut self, goal: Goal) -> &mut Hunt {
        match goal {
            Goal::Mega => &mut self.mega,
            Goal::Peers => &mut self.peers,
        }
    }

    fn distrust(&mut self, a: &ProxyAddr) {
        self.traps.insert(a.addr.ip());
        self.mega.pool.banish(a.addr.ip());
        self.peers.pool.banish(a.addr.ip());
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Route {
    Direct,
    Proxy(ProxyAddr),
}

pub struct Engine {
    inner: Mutex<Inner>,
    api: Api,
    store: Store,
    limiter: Limiter,
    received: AtomicU64,
    stop: AtomicBool,
    sources: Vec<finder::Source>,
    /// Trackers that show whether a proxy leads to torrents.
    aims: Mutex<Vec<String>>,
    /// Held while writing to disk, so two saves can't mix.
    saving: Mutex<()>,
    act: Mutex<Act>,
}

/// How far something that isn't MEGA's is, for `power`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Coming,
    Paused,
    Ended,
}

/// Sets other downloads' numbers apart from MEGA's files.
const OUTSIDE: u64 = 1 << 63;

type Act = Box<dyn Fn(Power) -> Result<(), String> + Send>;

// ── What the window sees ─────────────────────────────────────────────────────

#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub id: u64,
    /// The download it's part of.
    pub op: u64,
    pub name: String,
    pub folder: PathBuf,
    pub target: PathBuf,
    pub size: u64,
    pub done: u64,
    pub speed: f64,
    pub status: Status,
    pub error: Option<String>,
    pub conns: usize,
    pub high: bool,
    /// When it was last changed, in Unix time; 0 if unknown.
    pub time: u64,
    /// It was an archive; `target` is the folder that came out of it.
    pub extracted: bool,
    /// When it was added and when it finished, in Unix time; 0 if unknown.
    pub added: u64,
    pub finished: u64,
    /// How long it was being downloaded, in milliseconds; 0 if unknown.
    pub took: u64,
}

/// A download: the files added from one link.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct OpRow {
    pub id: u64,
    pub title: String,
    pub files: usize,
    pub finished: usize,
    pub failed: usize,
    /// Files still to come, paused ones included.
    pub left: usize,
    /// Bytes, counted like [`totals`] does.
    pub done: u64,
    pub size: u64,
    pub speed: f64,
    pub conns: usize,
    /// Files being downloaded, and any being downloaded or checked.
    pub running: usize,
    pub active: bool,
    pub queued: bool,
    /// Everything still to come has high priority.
    pub high: bool,
    /// Something in it goes first.
    rush: bool,
    /// The place of the first file that's still to come.
    first: usize,
}

impl OpRow {
    pub fn complete(&self) -> bool {
        self.finished == self.files
    }
}

/// The downloads these files make up. Those with something to do come first,
/// in the order they'll run, then the others, the latest first.
pub fn op_rows(rows: &[Row], ops: &[Op]) -> Vec<OpRow> {
    let mut at = HashMap::new();
    let mut v: Vec<OpRow> = vec![];
    for (n, r) in rows.iter().enumerate() {
        let i = *at.entry(r.op).or_insert_with(|| {
            let title = ops.iter().find(|o| o.id == r.op).map_or_else(|| r.name.clone(), |o| o.title.clone());
            v.push(OpRow { id: r.op, title, ..Default::default() });
            v.len() - 1
        });
        let o = &mut v[i];
        o.files += 1;
        match r.status {
            Status::Done => o.finished += 1,
            Status::Failed => {
                o.failed += 1;
                continue;
            }
            s => {
                if o.left == 0 {
                    (o.first, o.high) = (n, true);
                }
                o.left += 1;
                o.active |= matches!(s, Status::Active | Status::Checking);
                o.running += (s == Status::Active) as usize;
                o.rush |= s == Status::Active && r.high;
                o.high &= r.high;
                o.speed += r.speed;
                o.conns += r.conns;
                o.queued |= s == Status::Queued;
            }
        }
        o.done += if r.status == Status::Checking { r.size } else { r.done };
        o.size += r.size;
    }
    v.sort_by_key(|o| match (o.left, o.failed) {
        (1.., _) => (0, o.first as u64),
        (0, 1..) => (1, u64::MAX - o.id),
        _ => (2, u64::MAX - o.id),
    });
    v
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RouteView {
    Idle,
    Direct,
    /// The user's own connection and proxies at once.
    Both,
    /// Through proxies; `resets_in` is when the user's own limit ends.
    Proxies { resets_in: Option<u64> },
    /// Out of limit with proxies off: waiting.
    Limited { resets_in: Option<u64> },
    Offline,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ProxyRow {
    pub addr: ProxyAddr,
    pub state: State,
    pub conns: usize,
    pub speed: f64,
    pub bytes: u64,
    pub wait: Option<u64>,
    /// Whether MEGA and torrents have use for it.
    pub mega: bool,
    pub torrents: bool,
}

#[derive(Clone, Debug)]
pub struct View {
    pub rows: Vec<Row>,
    pub ops: Vec<OpRow>,
    pub settings: Settings,
    pub speed: f64,
    pub history: Vec<f32>,
    pub route: RouteView,
    pub conns: usize,
    pub proxies: Vec<ProxyRow>,
    pub finder: Finder,
    /// Torrents have to wait until there's a proxy.
    pub peers_wait: bool,
    /// There's something to test proxies with.
    pub can_find: bool,
    pub notice: Option<String>,
    pub power: Option<Power>,
    /// Seconds until `power` happens, once everything has finished.
    pub power_in: Option<u64>,
}

impl View {
    /// The download that's running, or else the next, or else the last one.
    pub fn current(&self) -> Option<&OpRow> {
        let first = |f: fn(&OpRow) -> bool| self.ops.iter().find(|o| f(o));
        first(|o| o.rush)
            .or_else(|| first(|o| o.active))
            .or_else(|| first(|o| o.queued))
            .or_else(|| first(|o| o.left > 0))
            .or_else(|| self.ops.iter().max_by_key(|o| o.id))
    }
}

/// The little that the tray icon tells.
pub struct Brief {
    pub speed: f64,
    pub average: f64,
    pub left: u64,
    pub files: usize,
    pub paused: bool,
    pub power: Option<Power>,
    pub power_in: Option<u64>,
}

impl Engine {
    pub fn start(store: Store, api: Api) -> io::Result<Arc<Engine>> {
        Self::start_with(store, api, finder::default_sources(), |_| {})
    }

    /// `tweak` adjusts the settings before anything runs (command line, tests).
    pub fn start_with(
        store: Store,
        api: Api,
        sources: Vec<String>,
        tweak: impl FnOnce(&mut Settings),
    ) -> io::Result<Arc<Engine>> {
        crate::sys::dial::raise_limit();
        let mut settings: Settings = store.settings();
        tweak(&mut settings);
        // Before anything connects.
        net::set_own(settings.own_proxy.own());
        let mut entries: Vec<Entry> = store.load("queue.json").unwrap_or_default();
        let mut ops: Vec<Op> = store.load("ops.json").unwrap_or_default();
        let old = store.read("queue.json");
        let converted = store::sort_out(&mut entries, &mut ops, &settings.dest);
        if converted {
            // Kept, in case the new list turns out wrong.
            let _ = store.write("queue-old.json", &old.unwrap_or_default());
        }
        let hunt = |file: &str| {
            let mut h = Hunt::default();
            if let Some(d) = store.read(file) {
                h.pool.load(&d, Instant::now());
            }
            h
        };
        let (mega, peers) = (hunt("proxies.json"), hunt("proxies-torrents.json"));
        let items: Vec<Item> = entries
            .into_iter()
            .map(|mut e| {
                if matches!(e.status, Status::Active | Status::Checking) {
                    e.status = Status::Queued;
                }
                Item { e, run: None, sampled: 0, speed: 0.0 }
            })
            .collect();
        store.tidy(&items.iter().map(|i| i.e.id).collect::<Vec<_>>());
        let eng = Arc::new(Engine {
            limiter: {
                let l = Limiter::new(0);
                l.set(settings.limit, settings.snail);
                net::sip(settings.snail);
                l
            },
            inner: Mutex::new(Inner {
                next_id: items.iter().map(|i| i.e.id).max().unwrap_or(0) + 1,
                next_op: ops.iter().map(|o| o.id).max().unwrap_or(0) + 1,
                ops,
                settings,
                items,
                mega,
                peers,
                peers_wanted: false,
                peer_conns: 0,
                direct: Direct::default(),
                again: HashSet::new(),
                traps: HashSet::new(),
                closing: vec![],
                cleaning: HashSet::new(),
                power: None,
                power_at: None,
                pending: vec![],
                outside: vec![],
                proxy_conns: 0,
                offline: false,
                checking_net: false,
                last_net_check: None,
                misses: 0,
                samples: VecDeque::new(),
                history: VecDeque::new(),
                speed: 0.0,
                save_queue: converted,
                save_settings: false,
                notice: None,
            }),
            api,
            store,
            received: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            saving: Mutex::new(()),
            act: Mutex::new(Box::new(crate::power::run)),
            sources: sources.iter().map(|s| finder::Source::new(s)).collect(),
            aims: Mutex::new(if sources.is_empty() { vec![] } else { peers::AIMS.map(String::from).to_vec() }),
        });
        let e = eng.clone();
        spawn("manager", move || e.manage());
        // The drive can keep one waiting for long, above all while a large
        // file is being checked. Nothing else should wait along.
        let e = eng.clone();
        spawn("opener", move || {
            while !e.stop.load(Ordering::Relaxed) {
                e.open_next();
                std::thread::sleep(TICK);
            }
        });
        let e = eng.clone();
        spawn("saver", move || e.keep_saving());
        let e = eng.clone();
        spawn("dates", move || e.learn_dates());
        Ok(eng)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn api(&self) -> &Api {
        &self.api
    }

    // ── Commands ─────────────────────────────────────────────────────────────

    /// Queues files from a link as a download of their own, or with the rest
    /// of that link while it's unfinished. Returns how many were new.
    pub fn add(&self, listing: &Listing, files: &[RemoteFile], dest: &Path) -> usize {
        let mut g = self.lock();
        let mut added = 0;
        let share = listing.files.iter().chain(files).find_map(|f| f.folder.clone());
        let open: HashSet<u64> = g.items.iter().filter(|i| i.e.status != Status::Done).map(|i| i.e.op).collect();
        let same = |o: &&Op| share.is_some() && o.share == share && safe_name(&o.title) == safe_name(&listing.title) && open.contains(&o.id);
        let joined = g.ops.iter().find(same).map(|o| o.id);
        let op = joined.unwrap_or(g.next_op);
        let mut taken: HashSet<PathBuf> = g.items.iter().filter(|i| i.e.status != Status::Done).map(|i| i.e.part.clone()).collect();
        for f in files {
            if g.items.iter().any(|i| i.e.handle == f.handle && i.e.status != Status::Done) {
                continue;
            }
            let (folder, done) = places(listing, f, dest, g.settings.completed_folder);
            let mut name = safe_name(&f.name);
            let mut n = 2;
            while taken.contains(&part_of(&folder, &name)) {
                name = numbered(&safe_name(&f.name), n);
                n += 1;
            }
            let part = part_of(&folder, &name);
            taken.insert(part.clone());
            let id = g.next_id;
            g.next_id += 1;
            g.items.push(Item {
                e: Entry {
                    id,
                    op,
                    target: done.join(&name),
                    name,
                    size: f.size,
                    handle: f.handle.clone(),
                    folder: f.folder.clone(),
                    key: f.key,
                    part,
                    status: Status::Queued,
                    error: None,
                    done: 0,
                    high: false,
                    extracted: false,
                    added: crate::now(),
                    finished: 0,
                    took: 0,
                    time: Some(f.time),
                },
                run: None,
                sampled: 0,
                speed: 0.0,
            });
            added += 1;
        }
        if added > 0 {
            if joined.is_none() {
                g.next_op += 1;
                g.ops.push(Op { id: op, title: listing.title.clone(), share });
            }
            g.save_queue = true;
        }
        added
    }

    /// Unfinished files that these would continue, by their place in `files`:
    /// the same ones, or others with the same contents. Takes a while.
    pub fn kin(&self, files: &[RemoteFile], cancel: &AtomicBool) -> Vec<(usize, Kin)> {
        let (mut out, mut used) = (vec![], HashSet::new());
        let mut asked = 0;
        for (n, f) in files.iter().enumerate() {
            let (same, maybe) = {
                let g = self.lock();
                let kin = |i: &Item, same: bool| Kin {
                    id: i.e.id, name: i.e.name.clone(), done: i.e.done, size: i.e.size, same,
                    going: !g.settings.paused && !matches!(i.e.status, Status::Paused | Status::Failed),
                };
                let left = || g.items.iter().filter(|i| !matches!(i.e.status, Status::Done | Status::Checking) && !used.contains(&i.e.id));
                let same = left().find(|i| i.e.handle == f.handle).map(|i| kin(i, true));
                let name = safe_name(&f.name);
                let mut maybe: Vec<_> = left().filter(|i| i.e.size == f.size && i.e.done > 0).map(|i| (i.e.name == name, kin(i, false), i.e.part.clone(), {
                    // Just stopped: how far it got isn't on the disk yet.
                    i.run.clone().or_else(|| g.closing.iter().rfind(|t| t.id == i.e.id).cloned())
                })).collect();
                maybe.sort_by_key(|m| !m.0);
                (same, maybe)
            };
            let found = same.or_else(|| maybe.into_iter().take(4).find(|(named, k, part, run)| {
                asked += 1;
                // The finished file is checked as a whole in any case.
                let told = if asked > 80 { None } else { self.same_contents(f, k.id, part, run.as_deref(), cancel) };
                told.unwrap_or(*named)
            }).map(|m| m.1));
            if let Some(k) = found {
                used.insert(k.id);
                out.push((n, k));
            }
            if cancel.load(Ordering::Relaxed) {
                break;
            }
        }
        out
    }

    /// Compares a few pieces of an unfinished file with what's on MEGA;
    /// `None` if that can't be done right now.
    fn same_contents(&self, f: &RemoteFile, id: u64, part: &Path, run: Option<&Transfer>, cancel: &AtomicBool) -> Option<bool> {
        const PIECE: u64 = 16 * 1024;
        // This goes over the user's own connection, which may be ruled out.
        if self.with_settings(|s| s.smart() == ProxyMode::Always) {
            return None;
        }
        let spots: Vec<u64> = {
            let have = |b: &Blocks| (0..b.len()).filter(|i| b.has(*i)).map(|i| i as u64 * blocks::BLOCK).collect::<Vec<_>>();
            let all = match run {
                Some(t) => have(&t.blocks.lock().unwrap()),
                None => have(&Blocks::restore(f.size, &self.store.progress(id)?)),
            };
            let mut some = vec![*all.first()?, all[all.len() / 2], *all.last()?];
            some.dedup();
            some
        };
        let file = File::open(part).ok()?;
        let p = Patience { cancel, connect: Duration::from_secs(8), stall: Duration::from_secs(12) };
        let url = Url::parse(&self.api.download_url(&f.handle, f.folder.as_deref(), cancel).ok()?)?;
        let mut conn = net::Conn::open(&url, None, p).ok()?;
        for at in spots {
            let len = PIECE.min(f.size - at);
            let head = conn.request("GET", &format!("{}/{at}-{}", url.path, at + len - 1), None, p).ok()?;
            if !matches!(head.status, 200 | 206) || head.length != Some(len) {
                return None;
            }
            let mut theirs = conn.read_all(&head, PIECE as usize, p).ok()?;
            f.key.apply(at, &mut theirs);
            let mut mine = vec![0; len as usize];
            file.read_exact_at(&mut mine, at).ok()?;
            if mine != theirs {
                return Some(false);
            }
        }
        Some(true)
    }

    /// Continues an unfinished file with this one from MEGA from now on.
    pub fn adopt(&self, id: u64, f: &RemoteFile) {
        let mut g = self.lock();
        let g = &mut *g;
        let Some(it) = g.items.iter_mut().find(|i| i.e.id == id && i.e.status != Status::Checking) else { return };
        if it.e.handle != f.handle {
            g.closing.extend(stop_run(it));
        }
        (it.e.handle, it.e.folder, it.e.key, it.e.error) = (f.handle.clone(), f.folder.clone(), f.key, None);
        if it.run.is_none() {
            it.e.status = Status::Queued;
        }
        let op = it.e.op;
        if g.items.iter().filter(|i| i.e.op == op).count() == 1 {
            g.ops.iter_mut().filter(|o| o.id == op).for_each(|o| o.share = f.folder.clone());
        }
        g.save_queue = true;
    }

    /// Gives a file another link, once that's known to hold the same. Takes a
    /// while.
    pub fn relink(&self, id: u64, text: &str, cancel: &AtomicBool) -> Result<(), String> {
        let link = crate::mega::link::find_all(text).pop().ok_or("That isn't a whole MEGA link")?;
        let l = self.api.list(&link, cancel).map_err(|e| e.to_string())?;
        let e = self.lock().items.iter().find(|i| i.e.id == id).map(|i| i.e.clone()).ok_or("It isn't on the list any more")?;
        let mut same: Vec<RemoteFile> = l.files.iter().filter(|f| f.size == e.size).cloned().collect();
        if same.is_empty() {
            return Err(match &l.files[..] {
                [f] => format!("That's a different file: {} instead of {}", crate::fmt::size(f.size), crate::fmt::size(e.size)),
                _ => "That folder doesn't have this file".into(),
            });
        }
        same.sort_by_key(|f| safe_name(&f.name) != e.name);
        let run = self.lock().items.iter().find(|i| i.e.id == id).and_then(|i| i.run.clone());
        let fits = |f: &&RemoteFile| match self.same_contents(f, id, &e.part, run.as_deref(), cancel) {
            Some(b) => b,
            // Nothing there yet, or no way to tell: the name has to do.
            None => safe_name(&f.name) == e.name || l.files.len() == 1,
        };
        let f = same.iter().take(8).find(fits).ok_or("That's a different file, though it has the same size")?;
        self.adopt(id, f);
        Ok(())
    }

    /// MEGA's ids of everything in the list that isn't finished.
    pub fn handles(&self) -> HashSet<String> {
        self.lock().items.iter().filter(|i| i.e.status != Status::Done).map(|i| i.e.handle.clone()).collect()
    }

    /// Whether a file from this link is already complete in `dest`.
    pub fn already_have(listing: &Listing, f: &RemoteFile, dest: &Path) -> bool {
        [true, false].iter().any(|c| {
            let (_, done) = places(listing, f, dest, *c);
            fs::metadata(done.join(safe_name(&f.name))).is_ok_and(|m| m.is_file() && m.len() == f.size)
        })
    }

    pub fn pause(&self, ids: &[u64]) {
        let mut g = self.lock();
        let g = &mut *g;
        let ids: HashSet<_> = ids.iter().collect();
        for it in g.items.iter_mut().filter(|i| ids.contains(&i.e.id) && matches!(i.e.status, Status::Queued | Status::Active)) {
            g.closing.extend(stop_run(it));
            it.e.status = Status::Paused;
            g.save_queue = true;
        }
    }

    /// Continues paused files, and tries failed ones again.
    pub fn resume(&self, ids: &[u64]) {
        self.with(ids, |it| {
            if matches!(it.e.status, Status::Paused | Status::Failed) {
                it.e.status = Status::Queued;
                it.e.error = None;
            }
        });
    }

    pub fn retry_failed(&self) {
        let failed: Vec<u64> = self.lock().items.iter().filter(|i| i.e.status == Status::Failed).map(|i| i.e.id).collect();
        self.resume(&failed);
    }

    /// Files with high priority start at once, and get every connection they
    /// can use before the others do.
    pub fn set_high(&self, ids: &[u64], high: bool) {
        self.with(ids, |it| it.e.high = high);
    }

    /// Puts these before everything else that's waiting.
    pub fn move_to_top(&self, ids: &[u64]) {
        let mut g = self.lock();
        let ids: HashSet<_> = ids.iter().collect();
        let waits = |i: &Item| matches!(i.e.status, Status::Queued | Status::Paused);
        let Some(at) = g.items.iter().position(waits) else { return };
        let rest = g.items.split_off(at);
        let (first, rest): (Vec<_>, Vec<_>) = rest.into_iter().partition(|i| waits(i) && ids.contains(&i.e.id));
        g.items.extend(first);
        g.items.extend(rest);
        g.save_queue = true;
    }

    /// Takes files off the list. Unfinished data goes with them; finished
    /// files stay on disk.
    pub fn remove(self: &Arc<Self>, ids: &[u64]) {
        let ids: HashSet<_> = ids.iter().collect();
        let gone = {
            let mut g = self.lock();
            let (mut gone, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut g.items).into_iter().partition(|i| ids.contains(&i.e.id));
            g.items = rest;
            g.drop_empty();
            for it in &mut gone {
                stop_run(it);
                if it.e.status != Status::Done {
                    g.cleaning.insert(it.e.part.clone());
                }
            }
            g.save_queue = true;
            gone
        };
        // Deleting may have to wait for the drive; the caller shouldn't.
        let me = self.clone();
        spawn("cleaner", move || {
            for it in gone {
                if it.e.status != Status::Done {
                    // Virus scanners hold on to new files for a moment.
                    for wait in [50, 200, 800, 3000, 0] {
                        match fs::remove_file(&it.e.part) {
                            Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(wait)),
                            _ => break,
                        }
                    }
                    me.lock().cleaning.remove(&it.e.part);
                }
                me.store.drop_progress(it.e.id);
            }
        });
    }

    /// Takes finished downloads off the list. One with files still to come
    /// keeps them all, or it would look less far along than it is.
    /// These files were archives. They're gone, and `to` is what came out.
    pub fn extracted(&self, gone: &[PathBuf], to: &Path) {
        let mut g = self.lock();
        for i in g.items.iter_mut().filter(|i| i.e.status == Status::Done && gone.contains(&i.e.target)) {
            (i.e.target, i.e.extracted) = (to.into(), true);
        }
        g.save_queue = true;
    }

    pub fn clear_done(&self) {
        let mut g = self.lock();
        let open: HashSet<u64> = g.items.iter().filter(|i| i.e.status != Status::Done).map(|i| i.e.op).collect();
        g.items.retain(|i| open.contains(&i.e.op));
        g.drop_empty();
        g.save_queue = true;
    }

    pub fn pause_all(&self, on: bool) {
        let mut g = self.lock();
        let g = &mut *g;
        g.settings.paused = on;
        g.save_settings = true;
        for it in &mut g.items {
            if on && it.e.status == Status::Active {
                g.closing.extend(stop_run(it));
                it.e.status = Status::Queued;
            } else if !on && it.e.status == Status::Paused {
                it.e.status = Status::Queued;
            }
        }
        g.save_queue = true;
    }

    pub fn set(&self, change: impl FnOnce(&mut Settings)) {
        let mut g = self.lock();
        change(&mut g.settings);
        self.limiter.set(g.settings.limit, g.settings.snail);
        net::sip(g.settings.snail);
        net::set_own(g.settings.own_proxy.own());
        g.save_settings = true;
    }

    pub fn with_settings<T>(&self, look: impl FnOnce(&Settings) -> T) -> T {
        look(&self.lock().settings)
    }

    pub fn limiter(&self) -> &Limiter {
        &self.limiter
    }

    /// Other downloads, which `power` waits for as well: videos are `who` 0,
    /// ordinary files 1.
    pub fn set_outside(&self, who: u64, all: Vec<(u64, Stage)>) {
        let tag = OUTSIDE | who << 60;
        let mut g = self.lock();
        g.outside.retain(|(id, _)| id >> 60 != tag >> 60);
        g.outside.extend(all.into_iter().map(|(id, s)| (id | tag, s)));
    }

    /// Looks for more proxies now, whether or not more are needed.
    pub fn find_proxies(&self) {
        let mut g = self.lock();
        (g.mega.finder.asked, g.peers.finder.asked) = (true, true);
    }

    /// Chooses what happens, once, when everything has finished.
    pub fn set_power(&self, power: Option<Power>) {
        let mut g = self.lock();
        g.power = power;
        g.power_at = None;
        g.pending = pending(&g);
    }

    /// Doesn't wait out the countdown.
    pub fn power_now(&self) {
        let mut g = self.lock();
        g.power_at = g.power_at.map(|_| Instant::now());
    }

    /// Replaces what `power` really does, for tests.
    pub fn on_power(&self, act: impl Fn(Power) -> Result<(), String> + Send + 'static) {
        *self.act.lock().unwrap() = Box::new(act);
    }

    /// Shows a message in the window.
    pub fn notify(&self, text: String) {
        self.lock().notice = Some(text);
    }

    pub fn dismiss_notice(&self) {
        self.lock().notice = None;
    }

    /// Stops everything and saves. Call once, before exiting.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        {
            let g = self.lock();
            for t in g.items.iter().filter_map(|i| i.run.as_ref()) {
                t.cancel.store(true, Ordering::Relaxed);
            }
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(2) && { let g = self.lock(); g.direct.conns + g.proxy_conns > 0 || !g.cleaning.is_empty() } {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.save(true);
    }

    fn with(&self, ids: &[u64], f: impl Fn(&mut Item)) {
        let mut g = self.lock();
        let ids: HashSet<_> = ids.iter().collect();
        g.items.iter_mut().filter(|i| ids.contains(&i.e.id)).for_each(f);
        g.save_queue = true;
    }

    pub fn brief(&self) -> Brief {
        let g = self.lock();
        let open = g.items.iter().filter(|i| !matches!(i.e.status, Status::Done | Status::Failed | Status::Checking));
        let (files, left) = open.fold((0, 0), |(n, s), i| (n + 1, s + i.e.size - i.e.done.min(i.e.size)));
        let recent: Vec<f32> = g.history.iter().rev().take(self.limiter.telling(60)).copied().collect();
        Brief { speed: g.speed, average: average(&recent), left, files, paused: g.settings.paused, power: g.power, power_in: countdown(&g) }
    }

    pub fn view(&self) -> View {
        let g = self.lock();
        let now = Instant::now();
        let secs = |t: Instant| t.saturating_duration_since(now).as_secs();
        let rows = g
            .items
            .iter()
            .map(|i| Row {
                id: i.e.id,
                op: i.e.op,
                name: i.e.name.clone(),
                folder: i.e.part.parent().unwrap_or(Path::new("")).into(),
                target: i.e.target.clone(),
                extracted: i.e.extracted,
                added: i.e.added,
                finished: i.e.finished,
                took: i.e.took,
                size: i.e.size,
                done: match (&i.run, i.e.status) {
                    (Some(t), Status::Checking) => t.checked.load(Ordering::Relaxed),
                    (Some(t), _) => t.blocks.lock().unwrap().shown_bytes(i.e.size),
                    (None, Status::Done) => i.e.size,
                    _ => i.e.done,
                },
                speed: i.speed,
                status: i.e.status,
                error: i.e.error.clone(),
                conns: i.run.as_ref().map_or(0, |t| t.workers.load(Ordering::Relaxed)),
                high: i.e.high,
                time: i.e.time.unwrap_or(0),
            })
            .collect::<Vec<_>>();
        let active = rows.iter().any(|r| r.status == Status::Active);
        let resets_in = g.direct.resets.map(secs);
        let route = match g.settings.smart() {
            _ if g.offline => RouteView::Offline,
            _ if !active => RouteView::Idle,
            ProxyMode::Always => RouteView::Proxies { resets_in: None },
            ProxyMode::Auto if g.direct.resets.is_some() => RouteView::Proxies { resets_in },
            ProxyMode::Off if g.direct.resets.is_some() => RouteView::Limited { resets_in },
            ProxyMode::Auto if g.mega.pool.count(State::Good) > 0 => RouteView::Both,
            _ => RouteView::Direct,
        };
        let mut all: HashMap<ProxyAddr, ProxyRow> = HashMap::new();
        for (torrents, (a, p)) in g.mega.pool.iter().map(|x| (false, x)).chain(g.peers.pool.iter().map(|x| (true, x))) {
            let new = ProxyRow { addr: *a, state: p.state, conns: p.conns, speed: p.speed, bytes: p.bytes.load(Ordering::Relaxed), wait: p.until.map(secs), mega: !torrents, torrents };
            all.entry(*a).and_modify(|r| {
                (r.conns, r.speed, r.bytes) = (r.conns + new.conns, r.speed + new.speed, r.bytes + new.bytes);
                // What it's no good for any more doesn't count.
                match (r.state == State::Down, new.state == State::Down) {
                    (_, true) => {}
                    (true, _) => (r.state, r.wait, r.mega, r.torrents) = (new.state, new.wait, false, true),
                    _ => {
                        r.torrents = true;
                        if new.state == State::Good {
                            (r.state, r.wait) = (State::Good, None);
                        }
                    }
                }
            }).or_insert(new);
        }
        let mut proxies: Vec<ProxyRow> = all.into_values().collect();
        let rank = |s: State| [State::Good, State::Ready, State::Limited, State::Down].iter().position(|x| *x == s);
        proxies.sort_by(|a, b| {
            rank(a.state).cmp(&rank(b.state)).then(b.bytes.cmp(&a.bytes)).then(a.wait.cmp(&b.wait)).then(a.addr.cmp(&b.addr))
        });
        View {
            ops: op_rows(&rows, &g.ops),
            rows,
            settings: g.settings.clone(),
            speed: g.speed,
            history: g.history.iter().copied().collect(),
            route,
            conns: g.direct.conns + g.proxy_conns,
            proxies,
            finder: if g.peers.finder.running { g.peers.finder.clone() } else { g.mega.finder.clone() },
            can_find: !g.offline && (active && g.settings.smart() != ProxyMode::Off || g.peers_wanted),
            peers_wait: g.peers_wanted && g.settings.smart() == ProxyMode::Always && g.peers.pool.count(State::Good) + g.peers.pool.count(State::Ready) == 0,
            notice: g.notice.clone(),
            power: g.power,
            power_in: countdown(&g),
        }
    }

    // ── The manager ──────────────────────────────────────────────────────────

    /// Keeps the downloads going. Nothing here may touch the drive.
    fn manage(self: Arc<Self>) {
        let mut sampled = Instant::now();
        while !self.stop.load(Ordering::Relaxed) {
            self.finish_complete();
            self.hire();
            self.hunt_peers();
            self.watch_end();
            if sampled.elapsed() >= Duration::from_millis(500) {
                self.sample(sampled.elapsed().as_secs_f64());
                sampled = Instant::now();
            }
            std::thread::sleep(TICK);
        }
    }

    /// Sleeps or shuts down once the last file has ended, after a countdown.
    /// Pausing or removing the last one isn't an end.
    fn watch_end(self: &Arc<Self>) {
        let power = {
            let mut g = self.lock();
            let Some(power) = g.power else { return };
            let now = pending(&g);
            let before = std::mem::replace(&mut g.pending, now);
            if !g.pending.is_empty() {
                g.power_at = None;
                return;
            }
            let ended = g.items.iter().any(|i| matches!(i.e.status, Status::Done | Status::Failed) && before.contains(&i.e.id));
            if ended || g.outside.iter().any(|(id, s)| *s == Stage::Ended && before.contains(id)) {
                // A command may be anything, and isn't in anyone's way.
                g.power_at = Some(Instant::now() + if power == Power::Command { Duration::ZERO } else { COUNTDOWN });
            }
            match g.power_at {
                Some(t) if t <= Instant::now() => {}
                Some(_) => return,
                None => {
                    if !g.items.iter().any(|i| i.e.status == Status::Paused) && !g.outside.iter().any(|(_, s)| *s == Stage::Paused) {
                        g.power = None; // nothing left to wait for
                    }
                    return;
                }
            }
            (g.power, g.power_at) = (None, None);
            power
        };
        let me = self.clone();
        spawn("power", move || {
            me.save(true);
            let done = match power {
                // It may take as long as it likes.
                Power::Command => crate::power::command(&me.with_settings(|s| s.after_command.clone())),
                p => (me.act.lock().unwrap())(p),
            };
            if let Err(e) = done {
                me.notify(format!("{}: {e}", power.failed()));
            }
        });
    }

    /// Asks MEGA for the dates of files added before Demuse kept them.
    fn learn_dates(&self) {
        let mut want: HashMap<String, HashMap<String, crypto::FileKey>> = HashMap::new();
        for i in self.lock().items.iter().filter(|i| i.e.time.is_none()) {
            if let Some(f) = &i.e.folder {
                want.entry(f.clone()).or_default().insert(i.e.handle.clone(), i.e.key);
            }
        }
        for (folder, files) in want {
            let Ok(dates) = self.api.dates(&folder, &files, &self.stop) else { continue };
            let mut g = self.lock();
            for i in g.items.iter_mut().filter(|i| i.e.time.is_none() && i.e.folder.as_ref() == Some(&folder)) {
                i.e.time = Some(dates.get(&i.e.handle).copied().unwrap_or(0));
            }
            g.save_queue = true;
        }
    }

    fn keep_saving(&self) {
        let mut saved = Instant::now();
        while !self.stop.load(Ordering::Relaxed) {
            if saved.elapsed() >= Duration::from_secs(3) || self.lock().closing.iter().any(|t| t.settled()) {
                self.save(false);
                saved = Instant::now();
            }
            std::thread::sleep(TICK);
        }
    }

    /// Moves waiting files into free slots, opening them on disk. Those with
    /// high priority don't wait for the others' slots.
    fn open_next(&self) {
        loop {
            let entry = {
                let g = self.lock();
                if g.settings.paused {
                    return;
                }
                // One that was just stopped waits until its progress is saved.
                let ready = |i: &&Item| i.e.status == Status::Queued && !g.closing.iter().any(|t| t.id == i.e.id) && !g.cleaning.contains(&i.e.part);
                let next = |high: bool| {
                    let busy = g.items.iter().filter(|i| i.e.status == Status::Active && (i.e.high || !high)).count();
                    g.items.iter().filter(|i| i.e.high == high).find(ready).filter(|_| busy < g.settings.max_files.max(1))
                };
                let Some(i) = next(true).or_else(|| next(false)) else { return };
                i.e.clone()
            };
            let opened = self.open(&entry);
            let mut g = self.lock();
            let Some(it) = g.items.iter_mut().find(|i| i.e.id == entry.id && i.e.status == Status::Queued) else { continue };
            match opened {
                Ok(t) => {
                    it.run = Some(Arc::new(t));
                    it.sampled = 0;
                    it.e.status = Status::Active;
                }
                Err(e) => {
                    it.e.status = Status::Failed;
                    it.e.error = Some(e);
                    g.save_queue = true;
                }
            }
        }
    }

    fn open(&self, e: &Entry) -> Result<Transfer, String> {
        let dir = e.part.parent().ok_or("No folder to save to")?;
        fs::create_dir_all(dir).map_err(|x| disk_error(&x, dir))?;
        let resumed = fs::metadata(&e.part).is_ok_and(|m| m.len() == e.size);
        let blocks = match self.store.progress(e.id).filter(|_| resumed) {
            Some(bits) => Blocks::restore(e.size, &bits),
            None => Blocks::new(e.size),
        };
        let need = e.size - blocks.shown_bytes(e.size);
        if let Some(free) = free_space(dir).filter(|f| *f < need) {
            return Err(format!("Not enough space: needs {}, {} free", crate::fmt::size(need), crate::fmt::size(free)));
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&e.part)
            .and_then(|f| {
                crate::sys::loose(&f);
                f.set_len(e.size).map(|_| f)
            })
            .map_err(|x| disk_error(&x, dir))?;
        Ok(Transfer {
            id: e.id,
            size: e.size,
            key: e.key,
            handle: e.handle.clone(),
            folder: e.folder.clone(),
            file,
            blocks: Mutex::new(blocks),
            start: OnceLock::new(),
            unsure: Mutex::default(),
            url: Mutex::new(None),
            cancel: AtomicBool::new(false),
            workers: AtomicUsize::new(0),
            stopped: Default::default(),
            received: AtomicU64::new(0),
            dirty: AtomicBool::new(true),
            trouble: AtomicUsize::new(0),
            hold: Mutex::new(None),
            checking: AtomicBool::new(false),
            checked: AtomicU64::new(0),
        })
    }

    /// Sends files whose last block has arrived off to be checked.
    fn finish_complete(self: &Arc<Self>) {
        let mut g = self.lock();
        for it in g.items.iter_mut().filter(|i| i.e.status == Status::Active) {
            let Some(t) = it.run.clone() else { continue };
            if t.blocks.lock().unwrap().complete() && !t.checking.swap(true, Ordering::Relaxed) {
                it.e.status = Status::Checking;
                it.speed = 0.0;
                let (me, e) = (self.clone(), it.e.clone());
                spawn("check", move || me.check(t, e));
            }
        }
    }

    /// Compares the finished file with MEGA's checksum, then puts it in place.
    fn check(&self, t: Arc<Transfer>, e: Entry) {
        let result = t.file.sync_all().and_then(|_| {
            crypto::file_mac(&t.file, t.size, &t.key, &t.cancel, &|n| {
                t.checked.fetch_add(n, Ordering::Relaxed);
            })
        });
        let damaged = matches!(result, Ok(Some(mac)) if mac != t.key.mac);
        let outcome = match result {
            Ok(None) => return, // paused or quitting; it's checked again next time
            Ok(Some(mac)) if mac == t.key.mac => place(&e.part, &e.target).map_err(|x| disk_error(&x, &e.target)),
            Ok(Some(_)) => {
                self.store.drop_progress(e.id);
                let _ = fs::remove_file(&e.part);
                Err("The finished file didn't match MEGA's checksum. Retry downloads it again.".into())
            }
            Err(x) => Err(disk_error(&x, &e.part)),
        };
        if outcome.is_ok() {
            self.store.drop_progress(e.id);
        }
        let mut g = self.lock();
        g.save_queue = true;
        // Probably one of the plain proxies changed something. Drop them all.
        let unsure = std::mem::take(&mut *t.unsure.lock().unwrap());
        let again = damaged && !unsure.is_empty() && g.again.insert(e.id);
        if damaged {
            let until = Instant::now() + Duration::from_secs(6 * 3600);
            for a in &unsure {
                g.mega.pool.discard(a);
                g.mega.dead.insert(a.tunnel(), until);
            }
        }
        let Some(it) = g.items.iter_mut().find(|i| i.e.id == e.id) else { return };
        it.run = None;
        match outcome {
            Err(_) if again => {
                it.e.status = Status::Queued;
                it.e.done = 0;
            }
            Ok(target) => {
                it.e.status = Status::Done;
                it.e.done = e.size;
                it.e.target = target;
                it.e.finished = crate::now();
            }
            Err(m) => {
                it.e.status = Status::Failed;
                it.e.done = 0;
                it.e.error = Some(m);
            }
        }
    }

    /// Starts as many connections as there's room and work for.
    fn hire(self: &Arc<Self>) {
        let now = Instant::now();
        let mut g = self.lock();
        let g = &mut *g;
        g.mega.pool.refresh(now);
        let active: Vec<Arc<Transfer>> = g.items.iter().filter(|i| i.e.status == Status::Active).filter_map(|i| i.run.clone()).collect();
        let work = active.iter().any(|t| !t.held(now) && t.blocks.lock().unwrap().has_work(now));

        // A run of failures without any data: is the internet there at all?
        let check_due = g.last_net_check.is_none_or(|t| now.duration_since(t) > Duration::from_secs(5));
        if (g.offline || g.misses >= 6) && !g.checking_net && check_due && !active.is_empty() {
            g.checking_net = true;
            g.last_net_check = Some(now);
            let me = self.clone();
            spawn("net-check", move || me.check_net());
        }
        if active.is_empty() || g.offline {
            return;
        }

        if g.direct.resets.is_some() && g.settings.smart() != ProxyMode::Always && !g.direct.probing && g.direct.next_probe.is_none_or(|t| t <= now) {
            g.direct.probing = true;
            let (me, t) = (self.clone(), active[0].clone());
            spawn("probe", move || me.probe_direct(&t));
        }

        if work && direct_open(g) && g.direct.backoff.is_none_or(|t| t <= now) {
            while g.direct.conns < direct_most(g) {
                g.direct.conns += 1;
                self.hire_one(Route::Direct);
            }
        }
        if work && proxies_open(g) {
            while g.proxy_conns < proxies_most(g) {
                let Some(a) = g.mega.pool.pick() else { break };
                g.proxy_conns += 1;
                self.hire_one(Route::Proxy(a));
            }
        }

        // Keep enough proxies at hand, and look ahead while still direct.
        let left: u64 = active.iter().map(|t| t.size).sum::<u64>() + g.items.iter().filter(|i| i.e.status == Status::Queued).map(|i| i.e.size).sum::<u64>();
        let f = &mut g.mega.finder;
        let others = g.peers.finder.running;
        let since = f.last.map(|t| now.duration_since(t).as_secs());
        let (good, ready) = (g.mega.pool.count(State::Good), g.mega.pool.count(State::Ready));
        let due = match g.settings.smart() {
            ProxyMode::Off => false,
            // The own connection soon has little downloads done by itself.
            _ if g.direct.resets.is_none() && g.settings.smart() == ProxyMode::Auto && left < LITTLE => good + ready < 10 && since.is_none_or(|s| s > 1800),
            // Nothing to download with. Known dead ones aren't tried again, so
            // a fruitless round only has the lists' new entries to go through.
            _ if good + ready == 0 => since.is_none_or(|s| s > [10, 30, 60, 90][f.barren.min(3) as usize]),
            _ => good < 20 && ready < 12 && since.is_none_or(|s| s > 45),
        };
        // Looking for proxies takes more than a snail has.
        let due = due && !(g.settings.snail && (good + ready > 0 || g.direct.resets.is_none()));
        f.waits = due && others;
        // One search at a time is plenty for a home router.
        if !f.running && !others && (due || std::mem::take(&mut f.asked)) {
            (f.running, f.tested, f.total) = (true, 0, 0);
            let (me, files) = (self.clone(), active.iter().take(5).cloned().collect::<Vec<_>>());
            spawn("finder", move || me.find_round(Goal::Mega, &files));
        }
    }

    fn hire_one(self: &Arc<Self>, route: Route) {
        let me = self.clone();
        spawn("download", move || me.work(route));
    }

    fn check_net(&self) {
        let quit = AtomicBool::new(false);
        let p = Patience { cancel: &quit, connect: Duration::from_secs(5), stall: Duration::from_secs(8) };
        let up = match Url::parse(&format!("{}/cs", self.api_base())) {
            Some(u) => net::Conn::open(&u, None, p).is_ok(),
            None => true,
        };
        let mut g = self.lock();
        g.checking_net = false;
        g.misses = 0;
        if !up && !g.offline {
            // They all failed because we did.
            let since = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
            g.mega.pool.forgive(since);
        }
        if up && g.offline {
            g.direct.backoff = None;
            g.direct.fails = 0;
            g.direct.next_probe = None; // likely a new IP address
        }
        g.offline = !up;
    }

    fn api_base(&self) -> &str {
        self.api.base()
    }

    /// Asks for 1 KB over the user's own connection, to see if the limit is over.
    fn probe_direct(&self, t: &Transfer) {
        let p = Patience { cancel: &t.cancel, connect: Duration::from_secs(8), stall: Duration::from_secs(15) };
        let answer = t.url(&self.api).ok().map(|url| finder::probe(&url, None, t.size, p));
        let mut g = self.lock();
        g.direct.probing = false;
        match answer {
            Some(Ok(finder::Probe::Open(_))) => {
                g.direct.resets = None;
                g.direct.next_probe = None;
            }
            Some(Ok(finder::Probe::Limited(left))) => g.direct.limited(left),
            _ => g.direct.next_probe = Some(Instant::now() + Duration::from_secs(30)),
        }
    }

    fn sample(&self, secs: f64) {
        let mut g = self.lock();
        let now = Instant::now();
        g.mega.pool.sample(secs);
        g.peers.pool.sample(secs);
        let total = self.received.load(Ordering::Relaxed);
        g.samples.push_back((now, total));
        while g.samples.len() > 2 && now.duration_since(g.samples[0].0) > Duration::from_secs(3) {
            g.samples.pop_front();
        }
        let (t0, b0) = g.samples[0];
        let span = now.duration_since(t0).as_secs_f64();
        g.speed = if span > 0.0 { (total - b0) as f64 / span } else { 0.0 };
        let s = g.speed as f32;
        g.history.push_back(s);
        while g.history.len() > 120 {
            g.history.pop_front();
        }
        for it in &mut g.items {
            match &it.run {
                Some(t) if it.e.status == Status::Active => {
                    let b = t.received.load(Ordering::Relaxed);
                    let now = b.saturating_sub(std::mem::replace(&mut it.sampled, b)) as f64 / secs;
                    it.speed = it.speed * 0.8 + now * 0.2;
                    it.e.took += (secs * 1000.0) as u64;
                    it.e.done = t.blocks.lock().unwrap().shown_bytes(it.e.size);
                }
                _ => it.speed = 0.0,
            }
        }
    }

    fn save(&self, last: bool) {
        let _one = self.saving.lock().unwrap_or_else(|p| p.into_inner());
        // Progress first: what it claims must already be on the disk itself,
        // or a power cut could leave holes that count as done.
        let (runs, closing) = {
            let g = self.lock();
            (g.items.iter().filter_map(|i| i.run.clone()).collect::<Vec<_>>(), g.closing.iter().filter(|t| last || t.settled()).cloned().collect::<Vec<_>>())
        };
        for t in runs.iter().chain(&closing) {
            if t.dirty.swap(false, Ordering::Relaxed) {
                let bits = t.blocks.lock().unwrap().bitmap();
                if t.file.sync_data().and_then(|_| self.store.save_progress(t.id, &bits)).is_err() {
                    t.dirty.store(true, Ordering::Relaxed);
                }
            }
        }
        let (ops, queue, settings, proxies, peers) = {
            let mut g = self.lock();
            g.closing.retain(|t| !closing.iter().any(|c| Arc::ptr_eq(c, t)));
            for it in &mut g.items {
                if let (Some(t), Status::Active) = (&it.run, it.e.status) {
                    it.e.done = t.blocks.lock().unwrap().shown_bytes(it.e.size);
                }
            }
            let active = g.items.iter().any(|i| i.e.status == Status::Active);
            let queue = (std::mem::take(&mut g.save_queue) || active || last)
                .then(|| serde_json::to_vec(&g.items.iter().map(|i| &i.e).collect::<Vec<_>>()).unwrap_or_default());
            let ops = queue.is_some().then(|| serde_json::to_vec(&g.ops).unwrap_or_default());
            let settings = std::mem::take(&mut g.save_settings).then(|| serde_json::to_vec_pretty(&g.settings).unwrap_or_default());
            let proxies = (active || last).then(|| g.mega.pool.save(Instant::now()));
            let peers = (g.peers_wanted || last && g.peers.pool.iter().next().is_some()).then(|| g.peers.pool.save(Instant::now()));
            (ops, queue, settings, proxies, peers)
        };
        for (name, data) in [("ops.json", ops), ("queue.json", queue), ("settings.json", settings), ("proxies.json", proxies), ("proxies-torrents.json", peers)] {
            let Some(d) = data else { continue };
            if self.store.read(name).as_deref() == Some(&d[..]) {
                continue;
            }
            if let Err(e) = self.store.write(name, &d) {
                self.lock().notice = Some(format!("Couldn't save the download list: {e}"));
            }
        }
    }
}

impl Direct {
    fn limited(&mut self, left: Option<u64>) {
        let now = Instant::now();
        let left = Duration::from_secs(left.unwrap_or(3600));
        self.resets = Some(now + left);
        self.next_probe = Some(now + (left + Duration::from_secs(3)).min(RECHECK));
    }
}

fn direct_open(g: &Inner) -> bool {
    !g.settings.paused && g.settings.smart() != ProxyMode::Always && g.direct.resets.is_none()
}

fn running(g: &Inner) -> usize {
    g.items.iter().filter(|i| i.e.status == Status::Active).count()
}

/// How many connections to have at most.
fn direct_most(g: &Inner) -> usize {
    let each = if g.settings.snail { 1 } else { g.settings.conns_per_file.max(1) };
    (each * running(g)).min(64)
}

fn proxies_most(g: &Inner) -> usize {
    match g.settings.snail {
        true if direct_open(g) => 0,
        true => running(g).min(4),
        // Torrents have a share of it.
        false => g.settings.proxy_conns.saturating_sub(g.peer_conns).max(g.settings.proxy_conns / 2).max(1),
    }
}

fn proxies_open(g: &Inner) -> bool {
    !g.settings.paused
        && g.settings.smart() != ProxyMode::Off
}

/// The files that are still on their way.
fn pending(g: &Inner) -> Vec<u64> {
    let own = g.items.iter().filter(|i| matches!(i.e.status, Status::Queued | Status::Active | Status::Checking)).map(|i| i.e.id);
    own.chain(g.outside.iter().filter(|(_, s)| *s == Stage::Coming).map(|(id, _)| *id)).collect()
}

fn countdown(g: &Inner) -> Option<u64> {
    g.power_at.map(|t| t.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u64)
}

/// Bytes per second over some samples, for steady estimates.
pub fn average(of: &[f32]) -> f64 {
    if of.is_empty() { 0.0 } else { of.iter().map(|s| *s as f64).sum::<f64>() / of.len() as f64 }
}

impl Transfer {
    /// Its connections have written what they had, or take too long.
    fn settled(&self) -> bool {
        self.workers.load(Ordering::Relaxed) == 0 || self.stopped.get().is_none_or(|t| t.elapsed() > Duration::from_secs(2))
    }
}

/// Ends a file's connections; the caller decides whether its progress is kept.
fn stop_run(it: &mut Item) -> Option<Arc<Transfer>> {
    it.speed = 0.0;
    let t = it.run.take()?;
    t.cancel.store(true, Ordering::Relaxed);
    let _ = t.stopped.set(Instant::now());
    it.e.done = t.blocks.lock().unwrap().shown_bytes(it.e.size);
    Some(t)
}

pub(crate) fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).stack_size(512 * 1024).spawn(f);
}

/// The folder a file downloads into, and the one it ends up in.
fn places(l: &Listing, f: &RemoteFile, dest: &Path, completed: bool) -> (PathBuf, PathBuf) {
    if !l.is_folder {
        return (dest.into(), dest.into());
    }
    let base = dest.join(safe_name(&l.title));
    // A share often holds just one folder named like itself; don't nest them.
    let again = f.path.first() == Some(&l.title);
    let sub: PathBuf = f.path.iter().skip(again as usize).map(|p| safe_name(p)).collect();
    let done = if completed { base.join("Completed") } else { base.clone() };
    (base.join(&sub), done.join(&sub))
}

fn part_of(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.part"))
}

pub(crate) fn numbered(name: &str, n: usize) -> String {
    match name.rsplit_once('.') {
        Some((a, b)) if !a.is_empty() => format!("{a} ({n}).{b}"),
        _ => format!("{name} ({n})"),
    }
}

/// Moves a finished file to its place without replacing anything there.
pub(crate) fn place(part: &Path, target: &Path) -> io::Result<PathBuf> {
    if let Some(d) = target.parent() {
        fs::create_dir_all(d)?;
    }
    let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // One at a time: two that finish together would both find the name free, and
    // the second would replace the first.
    static MOVING: Mutex<()> = Mutex::new(());
    let _one = MOVING.lock().unwrap_or_else(|p| p.into_inner());
    let mut to = target.to_path_buf();
    let mut n = 2;
    while to.exists() {
        to = target.with_file_name(numbered(&name, n));
        n += 1;
    }
    crate::sys::rename(part, &to)?;
    Ok(to)
}

pub(crate) fn disk_error(e: &io::Error, at: &Path) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull => "The disk is full".into(),
        io::ErrorKind::PermissionDenied => format!("Not allowed to write to {}", at.display()),
        io::ErrorKind::ReadOnlyFilesystem => "The drive is read-only".into(),
        io::ErrorKind::NotFound => "The folder has gone, or its drive isn't connected".into(),
        _ => format!("Disk error: {e}"),
    }
}

pub(crate) use crate::sys::free_space;

/// How a piece of work ended, for the parts of the engine that keep score.
#[derive(Debug)]
pub(crate) enum End {
    Ok,
    Cancelled,
    Limited(Option<u64>),
    Net,
    Slow,
    /// MEGA refused the URL; a new one may work.
    Refused(u16),
    Api(crate::mega::api::ApiError),
    Disk(String),
    /// Not MEGA at all: the certificate was forged.
    Forged,
}

impl From<NetError> for End {
    fn from(e: NetError) -> End {
        match e {
            NetError::Cancelled => End::Cancelled,
            NetError::Failed(_) | NetError::Own(_) => End::Net,
            NetError::Forged => End::Forged,
        }
    }
}

/// Bytes done, bytes in all and files by status. Failed files don't count
/// towards the bytes, as nothing more will come of them.
pub fn totals(rows: &[Row]) -> (u64, u64, HashMap<Status, usize>) {
    let mut counts = HashMap::new();
    let (mut done, mut size) = (0, 0);
    for r in rows {
        *counts.entry(r.status).or_insert(0) += 1;
        if r.status == Status::Failed {
            continue;
        }
        done += if r.status == Status::Checking { r.size } else { r.done };
        size += r.size;
    }
    (done, size, counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_drive_holds_up_nothing_else() {
        let dir = std::env::temp_dir().join(format!("demuse-busy-{}", std::process::id()));
        let e = Engine::start_with(Store::open(dir.clone()).unwrap(), Api::at("http://127.0.0.1:1"), vec![], |_| {}).unwrap();
        let drive = e.saving.lock().unwrap(); // as if saving took forever
        std::thread::sleep(Duration::from_millis(3600));
        let before = e.view().history.len();
        std::thread::sleep(Duration::from_millis(1400));
        assert!(e.view().history.len() >= before + 2, "the speed is still measured");
        drop(drive);
        e.shutdown();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn those_that_finish_together_dont_replace_each_other() {
        let d = std::env::temp_dir().join(format!("demuse-place-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        for round in 0..30 {
            let to = d.join(format!("{round}/Same.mp4"));
            let start = std::sync::Barrier::new(8);
            let mut all: Vec<PathBuf> = std::thread::scope(|s| {
                let one = |n: usize| {
                    let part = d.join(format!("{round}-{n}.part"));
                    fs::write(&part, n.to_string()).unwrap();
                    start.wait();
                    place(&part, &to).unwrap()
                };
                let runs: Vec<_> = (0..8).map(|n| s.spawn(move || one(n))).collect();
                runs.into_iter().map(|r| r.join().unwrap()).collect()
            });
            let mut what: Vec<String> = all.iter().map(|f| fs::read_to_string(f).unwrap_or_default()).collect();
            what.sort();
            all.sort();
            all.dedup();
            assert_eq!((all.len(), what.concat().as_str()), (8, "01234567"), "round {round}");
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_folder_named_like_its_share_isnt_nested() {
        let file = |path: &[&str]| RemoteFile {
            handle: "h".into(),
            folder: None,
            name: "a.bin".into(),
            path: path.iter().map(|s| s.to_string()).collect(),
            size: 1,
            key: crate::mega::crypto::FileKey::from_bytes(&[0; 32]).unwrap(),
            print: None,
            thumb: None,
            time: 0,
        };
        let l = Listing { title: "Share".into(), is_folder: true, files: vec![] };
        let at = |path: &[&str]| places(&l, &file(path), Path::new("/d"), true);
        assert_eq!(at(&["Share"]), ("/d/Share".into(), "/d/Share/Completed".into()));
        assert_eq!(at(&["Share", "x"]), ("/d/Share/x".into(), "/d/Share/Completed/x".into()));
        assert_eq!(at(&["x"]), ("/d/Share/x".into(), "/d/Share/Completed/x".into()));
    }
}
