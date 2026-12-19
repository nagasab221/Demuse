//! The download engine. One manager thread decides what runs; each connection
//! is a worker thread that claims blocks, fetches, decrypts and writes them.
//! The window only ever reads a [`View`] and calls the methods on [`Engine`].

pub mod blocks;
mod finder;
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
use blocks::Blocks;
use limiter::Limiter;
use pool::{Pool, State};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};
use store::{safe_name, Entry, ProxyMode, Settings, Status, Store};

const TICK: Duration = Duration::from_millis(200);
/// Look again at least this often, in case the IP address changed.
const RECHECK: Duration = Duration::from_secs(15 * 60);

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
    /// Rounds in a row that found nothing.
    barren: u32,
}

struct Inner {
    settings: Settings,
    items: Vec<Item>,
    next_id: u64,
    pool: Pool,
    direct: Direct,
    finder: Finder,
    /// Proxies that recently didn't work, and since when.
    /// Addresses that didn't work, and when to try them again.
    dead: HashMap<ProxyAddr, Instant>,
    /// Files downloaded again after failing their check, once each.
    again: HashSet<u64>,
    scores: finder::Scores,
    /// Machines caught posing as MEGA.
    traps: HashSet<std::net::IpAddr>,
    /// Stopped transfers whose last progress is still to be saved.
    closing: Vec<Arc<Transfer>>,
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
    /// A proxy forged MEGA's certificate. Nothing leaked, as the connection
    /// ended there, but that machine is never used again.
    fn distrust(&mut self, a: &ProxyAddr) {
        self.traps.insert(a.addr.ip());
        self.pool.banish(a.addr.ip());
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
    /// Held while writing to disk, so two saves can't mix.
    saving: Mutex<()>,
}

// ── What the window sees ─────────────────────────────────────────────────────

#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub id: u64,
    pub name: String,
    pub folder: PathBuf,
    pub target: PathBuf,
    pub size: u64,
    pub done: u64,
    pub speed: f64,
    pub status: Status,
    pub error: Option<String>,
    pub conns: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RouteView {
    Idle,
    Direct,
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
}

#[derive(Clone, Debug)]
pub struct View {
    pub rows: Vec<Row>,
    pub settings: Settings,
    pub speed: f64,
    pub history: Vec<f32>,
    pub route: RouteView,
    pub conns: usize,
    pub proxies: Vec<ProxyRow>,
    pub finder: Finder,
    pub notice: Option<String>,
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
        scan::raise_file_limit();
        let mut settings: Settings = store.load("settings.json").unwrap_or_default();
        tweak(&mut settings);
        let entries: Vec<Entry> = store.load("queue.json").unwrap_or_default();
        let mut pool = Pool::default();
        if let Some(d) = store.read("proxies.json") {
            pool.load(&d, Instant::now());
        }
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
            limiter: Limiter::new(settings.limit),
            inner: Mutex::new(Inner {
                next_id: items.iter().map(|i| i.e.id).max().unwrap_or(0) + 1,
                settings,
                items,
                pool,
                direct: Direct::default(),
                finder: Finder::default(),
                dead: HashMap::new(),
                again: HashSet::new(),
                scores: Default::default(),
                traps: HashSet::new(),
                closing: vec![],
                proxy_conns: 0,
                offline: false,
                checking_net: false,
                last_net_check: None,
                misses: 0,
                samples: VecDeque::new(),
                history: VecDeque::new(),
                speed: 0.0,
                save_queue: false,
                save_settings: false,
                notice: None,
            }),
            api,
            store,
            received: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            saving: Mutex::new(()),
            sources: sources.iter().map(|s| finder::Source::new(s)).collect(),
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
        Ok(eng)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn api(&self) -> &Api {
        &self.api
    }

    // ── Commands ─────────────────────────────────────────────────────────────

    /// Queues files from a link; returns how many were new.
    pub fn add(&self, listing: &Listing, files: &[RemoteFile], dest: &Path) -> usize {
        let mut g = self.lock();
        let mut added = 0;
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
                },
                run: None,
                sampled: 0,
                speed: 0.0,
            });
            added += 1;
        }
        g.save_queue |= added > 0;
        added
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

    pub fn pause(&self, id: u64) {
        let mut g = self.lock();
        let g = &mut *g;
        if let Some(it) = g.items.iter_mut().find(|i| i.e.id == id && matches!(i.e.status, Status::Queued | Status::Active)) {
            g.closing.extend(stop_run(it));
            it.e.status = Status::Paused;
            g.save_queue = true;
        }
    }

    /// Continues a paused file, or tries a failed one again.
    pub fn resume(&self, id: u64) {
        self.with(id, |it| {
            if matches!(it.e.status, Status::Paused | Status::Failed) {
                it.e.status = Status::Queued;
                it.e.error = None;
            }
        });
    }

    pub fn move_to_top(&self, id: u64) {
        let mut g = self.lock();
        if let Some(i) = g.items.iter().position(|i| i.e.id == id) {
            let it = g.items.remove(i);
            let at = g.items.iter().position(|i| matches!(i.e.status, Status::Queued | Status::Paused)).unwrap_or(0);
            g.items.insert(at.min(i), it);
            g.save_queue = true;
        }
    }

    /// Takes a file off the list. Unfinished data goes with it; a finished
    /// file stays on disk.
    pub fn remove(&self, id: u64) {
        let gone = {
            let mut g = self.lock();
            g.save_queue = true;
            g.items.iter().position(|i| i.e.id == id).map(|i| g.items.remove(i))
        };
        if let Some(mut it) = gone {
            stop_run(&mut it);
            if it.e.status != Status::Done {
                let _ = fs::remove_file(&it.e.part);
            }
            self.store.drop_progress(id);
        }
    }

    pub fn clear_done(&self) {
        let mut g = self.lock();
        g.items.retain(|i| i.e.status != Status::Done);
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
        self.limiter.set(g.settings.limit);
        g.save_settings = true;
    }

    /// Looks for more proxies now, whether or not more are needed.
    pub fn find_proxies(&self) {
        self.lock().finder.asked = true;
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
        while t.elapsed() < Duration::from_secs(2) && { let g = self.lock(); g.direct.conns + g.proxy_conns > 0 } {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.save(true);
    }

    fn with(&self, id: u64, f: impl FnOnce(&mut Item)) {
        let mut g = self.lock();
        if let Some(it) = g.items.iter_mut().find(|i| i.e.id == id) {
            f(it);
            g.save_queue = true;
        }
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
                name: i.e.name.clone(),
                folder: i.e.part.parent().unwrap_or(Path::new("")).into(),
                target: i.e.target.clone(),
                size: i.e.size,
                done: match (&i.run, i.e.status) {
                    (Some(t), Status::Checking) => t.checked.load(Ordering::Relaxed),
                    (Some(t), _) => t.blocks.lock().unwrap().done_bytes(i.e.size),
                    (None, Status::Done) => i.e.size,
                    _ => i.e.done,
                },
                speed: i.speed,
                status: i.e.status,
                error: i.e.error.clone(),
                conns: i.run.as_ref().map_or(0, |t| t.workers.load(Ordering::Relaxed)),
            })
            .collect::<Vec<_>>();
        let active = rows.iter().any(|r| r.status == Status::Active);
        let resets_in = g.direct.resets.map(secs);
        let route = match g.settings.proxy_mode {
            _ if g.offline => RouteView::Offline,
            _ if !active => RouteView::Idle,
            ProxyMode::Always => RouteView::Proxies { resets_in: None },
            ProxyMode::Auto if g.direct.resets.is_some() => RouteView::Proxies { resets_in },
            ProxyMode::Off if g.direct.resets.is_some() => RouteView::Limited { resets_in },
            _ => RouteView::Direct,
        };
        let mut proxies: Vec<ProxyRow> = g
            .pool
            .iter()
            .map(|(a, p)| ProxyRow {
                addr: *a,
                state: p.state,
                conns: p.conns,
                speed: p.speed,
                bytes: p.bytes.load(Ordering::Relaxed),
                wait: p.until.map(secs),
            })
            .collect();
        let rank = |s: State| [State::Good, State::Ready, State::Limited, State::Down].iter().position(|x| *x == s);
        proxies.sort_by(|a, b| {
            rank(a.state).cmp(&rank(b.state)).then(b.bytes.cmp(&a.bytes)).then(a.wait.cmp(&b.wait)).then(a.addr.cmp(&b.addr))
        });
        View {
            rows,
            settings: g.settings.clone(),
            speed: g.speed,
            history: g.history.iter().copied().collect(),
            route,
            conns: g.direct.conns + g.proxy_conns,
            proxies,
            finder: g.finder.clone(),
            notice: g.notice.clone(),
        }
    }

    // ── The manager ──────────────────────────────────────────────────────────

    /// Keeps the downloads going. Nothing here may touch the drive.
    fn manage(self: Arc<Self>) {
        let mut sampled = Instant::now();
        while !self.stop.load(Ordering::Relaxed) {
            self.finish_complete();
            self.hire();
            if sampled.elapsed() >= Duration::from_millis(500) {
                self.sample(sampled.elapsed().as_secs_f64());
                sampled = Instant::now();
            }
            std::thread::sleep(TICK);
        }
    }

    fn keep_saving(&self) {
        let mut saved = Instant::now();
        while !self.stop.load(Ordering::Relaxed) {
            if saved.elapsed() >= Duration::from_secs(3) || !self.lock().closing.is_empty() {
                self.save(false);
                saved = Instant::now();
            }
            std::thread::sleep(TICK);
        }
    }

    /// Moves waiting files into free slots, opening them on disk.
    fn open_next(&self) {
        loop {
            let entry = {
                let g = self.lock();
                let busy = g.items.iter().filter(|i| i.e.status == Status::Active).count();
                if g.settings.paused || busy >= g.settings.max_files.max(1) {
                    return;
                }
                // One that was just stopped waits until its progress is saved.
                let ready = |i: &&Item| i.e.status == Status::Queued && !g.closing.iter().any(|t| t.id == i.e.id);
                let Some(i) = g.items.iter().find(ready) else { return };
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
        let need = e.size - blocks.done_bytes(e.size);
        if let Some(free) = free_space(dir).filter(|f| *f < need) {
            return Err(format!("Not enough space: needs {}, {} free", crate::fmt::size(need), crate::fmt::size(free)));
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&e.part)
            .and_then(|f| f.set_len(e.size).map(|_| f))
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
                g.pool.discard(a);
                g.dead.insert(a.tunnel(), until);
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
        g.pool.refresh(now);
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

        if g.direct.resets.is_some() && g.settings.proxy_mode != ProxyMode::Always && !g.direct.probing && g.direct.next_probe.is_none_or(|t| t <= now) {
            g.direct.probing = true;
            let (me, t) = (self.clone(), active[0].clone());
            spawn("probe", move || me.probe_direct(&t));
        }

        if work && direct_open(g) && g.direct.backoff.is_none_or(|t| t <= now) {
            let want = (g.settings.conns_per_file.max(1) * active.len()).min(64);
            while g.direct.conns < want {
                g.direct.conns += 1;
                self.hire_one(Route::Direct);
            }
        }
        if work && proxies_open(g) {
            while g.proxy_conns < g.settings.proxy_conns.max(1) {
                let Some(a) = g.pool.pick() else { break };
                g.proxy_conns += 1;
                self.hire_one(Route::Proxy(a));
            }
        }

        // Keep enough proxies at hand, and look ahead while still direct.
        let f = &mut g.finder;
        let since = f.last.map(|t| now.duration_since(t).as_secs());
        let (good, ready) = (g.pool.count(State::Good), g.pool.count(State::Ready));
        let due = match g.settings.proxy_mode {
            ProxyMode::Off => false,
            _ if g.direct.resets.is_none() && g.settings.proxy_mode == ProxyMode::Auto => good + ready < 10 && since.is_none_or(|s| s > 1800),
            // Nothing to download with. Known dead ones aren't tried again, so
            // a fruitless round only has the lists' new entries to go through.
            _ if good + ready == 0 => since.is_none_or(|s| s > [10, 30, 60, 90][f.barren.min(3) as usize]),
            _ => good < 20 && ready < 12 && since.is_none_or(|s| s > 45),
        };
        if !f.running && (due || std::mem::take(&mut f.asked)) {
            (f.running, f.tested, f.total) = (true, 0, 0);
            let (me, files) = (self.clone(), active.iter().take(5).cloned().collect::<Vec<_>>());
            spawn("finder", move || me.find_round(&files));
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
            g.pool.forgive(since);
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
        g.pool.sample(secs);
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
                    it.e.done = t.blocks.lock().unwrap().done_bytes(it.e.size);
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
            (g.items.iter().filter_map(|i| i.run.clone()).collect::<Vec<_>>(), g.closing.clone())
        };
        for t in runs.iter().chain(&closing) {
            if t.dirty.swap(false, Ordering::Relaxed) {
                let bits = t.blocks.lock().unwrap().bitmap();
                if t.file.sync_data().and_then(|_| self.store.save_progress(t.id, &bits)).is_err() {
                    t.dirty.store(true, Ordering::Relaxed);
                }
            }
        }
        let (queue, settings, proxies) = {
            let mut g = self.lock();
            g.closing.retain(|t| !closing.iter().any(|c| Arc::ptr_eq(c, t)));
            for it in &mut g.items {
                if let (Some(t), Status::Active) = (&it.run, it.e.status) {
                    it.e.done = t.blocks.lock().unwrap().done_bytes(it.e.size);
                }
            }
            let active = g.items.iter().any(|i| i.e.status == Status::Active);
            let queue = (std::mem::take(&mut g.save_queue) || active || last)
                .then(|| serde_json::to_vec(&g.items.iter().map(|i| &i.e).collect::<Vec<_>>()).unwrap_or_default());
            let settings = std::mem::take(&mut g.save_settings).then(|| serde_json::to_vec_pretty(&g.settings).unwrap_or_default());
            let proxies = (active || last).then(|| g.pool.save(Instant::now()));
            (queue, settings, proxies)
        };
        for (name, data) in [("queue.json", queue), ("settings.json", settings), ("proxies.json", proxies)] {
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
    !g.settings.paused && g.settings.proxy_mode != ProxyMode::Always && g.direct.resets.is_none()
}

fn proxies_open(g: &Inner) -> bool {
    !g.settings.paused
        && match g.settings.proxy_mode {
            ProxyMode::Off => false,
            ProxyMode::Always => true,
            ProxyMode::Auto => g.direct.resets.is_some(),
        }
}

/// Ends a file's connections; the caller decides whether its progress is kept.
fn stop_run(it: &mut Item) -> Option<Arc<Transfer>> {
    it.speed = 0.0;
    let t = it.run.take()?;
    t.cancel.store(true, Ordering::Relaxed);
    it.e.done = t.blocks.lock().unwrap().done_bytes(it.e.size);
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

fn numbered(name: &str, n: usize) -> String {
    match name.rsplit_once('.') {
        Some((a, b)) if !a.is_empty() => format!("{a} ({n}).{b}"),
        _ => format!("{name} ({n})"),
    }
}

/// Moves a finished file to its place without replacing anything there.
fn place(part: &Path, target: &Path) -> io::Result<PathBuf> {
    if let Some(d) = target.parent() {
        fs::create_dir_all(d)?;
    }
    let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut to = target.to_path_buf();
    let mut n = 2;
    while to.exists() {
        to = target.with_file_name(numbered(&name, n));
        n += 1;
    }
    fs::rename(part, &to)?;
    Ok(to)
}

fn disk_error(e: &io::Error, at: &Path) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull => "The disk is full".into(),
        io::ErrorKind::PermissionDenied => format!("Not allowed to write to {}", at.display()),
        io::ErrorKind::ReadOnlyFilesystem => "The drive is read-only".into(),
        io::ErrorKind::NotFound => "The folder has gone, or its drive isn't connected".into(),
        _ => format!("Disk error: {e}"),
    }
}

fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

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
            NetError::Failed(_) => End::Net,
            NetError::Forged => End::Forged,
        }
    }
}

/// Totals for the status bar, worked out from the rows.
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
        };
        let l = Listing { title: "Share".into(), is_folder: true, files: vec![] };
        let at = |path: &[&str]| places(&l, &file(path), Path::new("/d"), true);
        assert_eq!(at(&["Share"]), ("/d/Share".into(), "/d/Share/Completed".into()));
        assert_eq!(at(&["Share", "x"]), ("/d/Share/x".into(), "/d/Share/Completed/x".into()));
        assert_eq!(at(&["x"]), ("/d/Share/x".into(), "/d/Share/Completed/x".into()));
    }
}
