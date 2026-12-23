//! Ordinary downloads: any file behind a web link, Google Drive's included.
//! They have a list of their own next to the videos' and MEGA's, share the
//! speed limit, and never go through the free proxies.

pub mod drive;
pub mod get;
pub mod http;
pub mod hub;
pub mod zip;

use crate::engine::blocks::{Blocks, BLOCK};
use crate::engine::store::{safe_name, Status, Store};
use crate::engine::{average, disk_error, free_space, numbered, place, spawn, Engine, Stage};
use crate::net::{self, Patience};
use get::{Go, Part, Same, Source};
use http::Session;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(150);
const LIST: &str = "downloads.json";
/// The ending of unfinished files.
const PART: &str = "demuse";
/// Failures in a row, without a byte in between, before it's given up.
const TRIES: u32 = 12;

/// Why something didn't work, as far as it matters what to do about it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Trouble {
    Cancelled,
    /// Likely to work later, maybe only after some time.
    Passing(String, Option<Duration>),
    /// The link has stopped working; another one is needed.
    Stale(String),
    /// Refused without a reason: too old, or without a login.
    Refused,
    Login,
    /// It leads to a different file now.
    Changed(String),
    Final(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Trouble::Cancelled => "Stopped",
            Trouble::Refused => "The site refused this link. It may have expired, or need a login",
            Trouble::Login => "The site only gives this to people who are logged in",
            Trouble::Passing(s, _) | Trouble::Stale(s) | Trouble::Changed(s) | Trouble::Final(s) => s,
        })
    }
}

/// What a site has to see to hand a file out as it did to the browser.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Pass {
    /// In the format of cookies.txt.
    pub cookies: String,
    pub referer: String,
    pub agent: String,
    /// Which Firefox it was, by its helper's number; 0 if it can't be told
    /// anything.
    #[serde(skip_serializing_if = "none")]
    pub from: u8,
}

fn none(n: &u8) -> bool {
    *n == 0
}

/// One download on the list, as saved.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    /// The link as it was given; where it leads may change every time.
    pub url: String,
    pub name: String,
    pub dest: PathBuf,
    pub part: PathBuf,
    #[serde(default)]
    pub target: Option<PathBuf>,
    /// 0 while it isn't known.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub done: u64,
    /// What the server marked the file with when this began.
    #[serde(default)]
    pub mark: Option<String>,
    #[serde(default)]
    pub login: bool,
    /// It came from the browser. Forgotten once it's finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<Box<Pass>>,
    pub status: Status,
    #[serde(default)]
    pub error: Option<String>,
    /// Only a new link helps.
    #[serde(default)]
    pub stale: bool,
    /// Something the user should know, though it worked.
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub high: bool,
    /// The folder it came with: its number and name.
    #[serde(default)]
    pub set: Option<(u64, String)>,
    /// It was an archive; `target` is the folder that came out of it.
    #[serde(default)]
    pub extracted: bool,
    /// It's only this file out of the ZIP at the link.
    #[serde(default)]
    pub inner: Option<zip::Member>,
    /// When it was added and when it finished, in Unix time; 0 if unknown.
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub finished: u64,
    /// How long it was being downloaded, in milliseconds; 0 if unknown.
    #[serde(default)]
    pub took: u64,
}

impl Job {
    /// Where it's from, in a word.
    pub fn site(&self) -> String {
        site(&self.url)
    }
}

pub fn site(link: &str) -> String {
    if drive::place(link).is_some() {
        return "Google Drive".into();
    }
    if ["https://huggingface.co/", "https://hf.co/"].iter().any(|h| link.starts_with(h)) {
        return "Hugging Face".into();
    }
    http::Address::parse(link).map_or(String::new(), |a| a.url.host.trim_start_matches("www.").to_string())
}

/// A file that a link offers.
#[derive(Clone, Default)]
pub struct Entry {
    pub link: String,
    pub name: String,
    /// The folders it's in, for one out of a shared folder.
    pub path: Vec<String>,
    pub login: bool,
    /// Only this file out of the ZIP that the link leads to.
    pub inner: Option<zip::Member>,
    /// Its size, if that was said along with its name.
    pub known: Option<u64>,
    /// Once its server was asked.
    pub source: Option<Source>,
}

impl Entry {
    pub fn size(&self) -> Option<u64> {
        if let Some(m) = &self.inner {
            return Some(m.size);
        }
        self.source.as_ref().and_then(|s| s.size).or(self.known)
    }
}

/// What a link leads to.
pub enum Found {
    File(Entry),
    Folder(drive::Listing),
    /// A web page. There may be a video on it.
    Page(Entry),
}

/// An unfinished download that a link could continue.
#[derive(Clone, PartialEq, Debug)]
pub struct Kin {
    pub id: u64,
    pub name: String,
    pub done: u64,
    pub size: u64,
    /// It's the very same link.
    pub same: bool,
    /// It's already running or about to.
    pub going: bool,
}

/// One go at a download.
#[derive(Default)]
struct Run {
    cancel: AtomicBool,
    received: AtomicU64,
    again: AtomicU32,
    part: OnceLock<Arc<Part>>,
}

struct Slot {
    j: Job,
    run: Option<Arc<Run>>,
    sampled: u64,
    speed: f64,
    tries: u32,
    after: Option<Instant>,
}

impl Slot {
    fn new(j: Job) -> Slot {
        Slot { j, run: None, sampled: 0, speed: 0.0, tries: 0, after: None }
    }

    fn done(&self) -> u64 {
        self.run.as_ref().and_then(|r| r.part.get()).map_or(self.j.done, |p| p.kept())
    }
}

struct Inner {
    jobs: Vec<Slot>,
    next_id: u64,
    /// Downloads whose last go is still ending, or whose data is being deleted.
    busy: HashSet<u64>,
    /// What the server just said about them, so it needn't be asked again.
    fresh: HashMap<u64, (Instant, Source)>,
    /// What came along with links from the browser, the latest last.
    passes: Vec<(String, Pass)>,
    samples: VecDeque<(Instant, u64)>,
    received: u64,
    history: VecDeque<f32>,
    speed: f64,
    save: bool,
}

pub struct Files {
    inner: Mutex<Inner>,
    eng: Arc<Engine>,
    store: Store,
    /// yt-dlp, which can read browsers' logins.
    ytdlp: PathBuf,
    stop: AtomicBool,
    saving: Mutex<()>,
}

/// What the window sees of one download.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub j: Job,
    pub speed: f64,
    /// Seconds until it's tried again.
    pub again: Option<u64>,
    /// How far it is with fetching what it has once more, in percent.
    pub passing: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub rows: Vec<Row>,
    pub speed: f64,
    pub history: Vec<f32>,
}

/// Not finished yet, and not given up either.
fn open(s: Status) -> bool {
    !matches!(s, Status::Done | Status::Failed)
}

fn patience(cancel: &AtomicBool) -> Patience<'_> {
    Patience { cancel, connect: Duration::from_secs(12), stall: Duration::from_secs(30) }
}

impl Files {
    pub fn start(store: Store, eng: Arc<Engine>) -> io::Result<Arc<Files>> {
        Self::start_with(store, eng, "yt-dlp".into())
    }

    /// `store` has to be a folder of its own.
    pub fn start_with(store: Store, eng: Arc<Engine>, ytdlp: PathBuf) -> io::Result<Arc<Files>> {
        let mut jobs: Vec<Job> = store.load(LIST).unwrap_or_default();
        for j in jobs.iter_mut().filter(|j| matches!(j.status, Status::Active | Status::Checking)) {
            j.status = Status::Queued;
        }
        store.tidy(&jobs.iter().filter(|j| j.status != Status::Done).map(|j| j.id).collect::<Vec<_>>());
        let me = Arc::new(Files {
            inner: Mutex::new(Inner {
                next_id: jobs.iter().flat_map(|j| [j.id, j.set.as_ref().map_or(0, |s| s.0)]).max().unwrap_or(0) + 1,
                passes: jobs.iter().filter_map(|j| Some((j.url.clone(), *j.pass.clone()?))).collect(),
                jobs: jobs.into_iter().map(Slot::new).collect(),
                busy: HashSet::new(),
                fresh: HashMap::new(),
                samples: VecDeque::new(),
                received: 0,
                history: VecDeque::new(),
                speed: 0.0,
                save: false,
            }),
            eng,
            store,
            ytdlp,
            stop: AtomicBool::new(false),
            saving: Mutex::new(()),
        });
        let f = me.clone();
        spawn("downloads", move || f.manage());
        Ok(me)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ── Links ────────────────────────────────────────────────────────────────

    /// Remembers how a browser asked for a link, so that it's asked for the
    /// same way here.
    pub fn trust(&self, link: &str, pass: Pass) {
        let mut g = self.lock();
        g.passes.retain(|p| p.0 != link);
        for s in g.jobs.iter_mut().filter(|s| s.j.url == link && s.j.status != Status::Done) {
            s.j.pass = Some(Box::new(pass.clone()));
        }
        g.passes.push((link.into(), pass));
        // Those that never became a download needn't be kept.
        if g.passes.len() > 200 {
            let g = &mut *g;
            let i = g.passes.iter().position(|p| !g.jobs.iter().any(|s| s.j.pass.is_some() && s.j.url == p.0)).unwrap_or(0);
            g.passes.remove(i);
        }
    }

    /// The Firefox that a link is from and could go back to, and the page it
    /// was on.
    pub fn caught(&self, link: &str) -> Option<(u8, String)> {
        self.pass(link).filter(|p| p.from > 0).map(|p| (p.from, p.referer))
    }

    fn pass(&self, link: &str) -> Option<Pass> {
        self.lock().passes.iter().find(|p| p.0 == link).map(|p| p.1.clone())
    }

    /// Does something without the user's login first, and with it if a site
    /// asks for one and it's allowed. Says whether the login was used.
    fn signed<T>(&self, link: &str, login: bool, cancel: &AtomicBool, wants: impl Fn(&Result<T, Trouble>) -> bool, f: impl Fn(&Arc<Session>) -> Result<T, Trouble>) -> (Result<T, Trouble>, bool) {
        if let Some(p) = self.pass(link) {
            let r = f(&Arc::new(Session::like(&p)));
            if !wants(&r) {
                return (r, false);
            }
        }
        let first = if login { Err(Trouble::Login) } else { f(&Arc::default()) };
        let (allowed, key) = self.eng.with_settings(|s| (s.login, s.browser.clone()));
        if !wants(&first) || !allowed {
            return if login { (f(&Arc::default()), false) } else { (first, false) };
        }
        let jar = crate::login::chosen(&key).and_then(|b| crate::login::cookies(&self.ytdlp, &b.source, cancel));
        match jar {
            Some(j) => (f(&Arc::new(Session::with(j))), true),
            None => (first, false),
        }
    }

    fn resolve(&self, link: &str, login: bool, cancel: &AtomicBool) -> (Result<Source, Trouble>, bool) {
        // A page where a file should be is often one for logging in.
        let file = link.split(['?', '#']).next().and_then(|l| l.rsplit('/').next()).and_then(|n| n.rsplit_once('.')).is_some_and(|(_, e)| (2..=5).contains(&e.len()) && !e.starts_with("htm") && !matches!(e, "php" | "asp" | "aspx" | "jsp" | "com" | "org" | "net"));
        let wants = |r: &Result<Source, Trouble>| matches!(r, Err(Trouble::Login | Trouble::Refused)) || file && matches!(r, Ok(s) if s.page);
        self.signed(link, login, cancel, wants, |s| get::resolve(s, link, patience(cancel)))
    }

    /// Asks what's at a link.
    pub fn look(&self, link: &str, cancel: &AtomicBool) -> Result<Found, Trouble> {
        let offline = |t: Trouble| match t {
            Trouble::Passing(..) if !net::online() => Trouble::Passing(net::offline().into(), None),
            t => t,
        };
        if let Some(drive::Place::Folder(id, key)) = drive::place(link) {
            let wants = |r: &Result<_, Trouble>| matches!(r, Err(Trouble::Login));
            let (r, login) = self.signed(link, false, cancel, wants, |s| drive::list(s, &id, key.as_deref(), patience(cancel)));
            let mut all = r.map_err(offline)?;
            all.files.iter_mut().for_each(|e| e.login = login);
            if all.files.is_empty() {
                return Err(Trouble::Final("This folder is empty, or it isn't shared".into()));
            }
            return Ok(Found::Folder(all));
        }
        if let Some(repo) = hub::place(link) {
            let a = self.hub(&repo, cancel).map_err(offline)?;
            if a.files.is_empty() {
                return Err(Trouble::Final("There's nothing in it".into()));
            }
            let files = a.entries(&(0..a.files.len()).collect::<Vec<_>>());
            return Ok(Found::Folder(drive::Listing { name: a.repo.name().into(), files, missing: 0 }));
        }
        let (r, login) = self.resolve(link, false, cancel);
        let s = r.map_err(offline)?;
        let page = s.page;
        let e = Entry { link: drive::place(link).map_or_else(|| link.into(), |p| p.link()), name: s.name.clone(), path: vec![], login, source: Some(s), ..Default::default() };
        Ok(if page { Found::Page(e) } else { Found::File(e) })
    }

    /// What's in a model or the like on Hugging Face.
    pub fn hub(&self, repo: &hub::Repo, cancel: &AtomicBool) -> Result<hub::About, Trouble> {
        self.signed("", false, cancel, |r| matches!(r, Err(Trouble::Login)), |s| hub::about(s, repo, patience(cancel))).0
    }

    /// Finds models there.
    pub fn models(&self, words: &str, gguf: bool, cancel: &AtomicBool) -> Result<Vec<hub::Model>, Trouble> {
        hub::find(&Session::default(), words, gguf, patience(cancel)).map_err(|t| match t {
            Trouble::Passing(..) if !net::online() => Trouble::Passing(net::offline().into(), None),
            t => t,
        })
    }

    /// Fetches something small, such as a torrent file, all at once.
    pub fn small(&self, link: &str, limit: usize, cancel: &AtomicBool) -> Result<Vec<u8>, Trouble> {
        let get = |s: &Arc<Session>| {
            let p = patience(cancel);
            let mut r = s.open(link, None, p)?;
            match r.head.status {
                200 => r.conn.read_all(&r.head, limit, p).map_err(http::unreachable),
                401 => Err(Trouble::Login),
                403 => Err(Trouble::Refused),
                404 | 410 => Err(Trouble::Stale("There's nothing at this link any more".into())),
                n => Err(Trouble::Passing(format!("The site answered with error {n}"), None)),
            }
        };
        self.signed(link, false, cancel, |r| matches!(r, Err(Trouble::Login | Trouble::Refused)), get).0
    }

    /// Asks a server about one file of a folder.
    pub fn detail(&self, e: &Entry, cancel: &AtomicBool) -> Option<Source> {
        self.resolve(&e.link, e.login, cancel).0.ok()
    }

    /// The unfinished download that this would continue, if there's one: the
    /// same link, or a file of the same size with the same contents.
    pub fn kin(&self, e: &Entry, cancel: &AtomicBool) -> Option<Kin> {
        if e.inner.is_some() {
            return None;
        }
        let src = e.source.as_ref();
        let size = e.size().unwrap_or(0);
        let base = safe_name(&e.name).to_lowercase();
        let found = |s: &Slot, same: bool| Kin { id: s.j.id, name: s.j.name.clone(), done: s.done(), size: s.j.size.max(size), same, going: matches!(s.j.status, Status::Active | Status::Queued | Status::Checking) && !self.eng.with_settings(|x| x.downloads_paused) };
        let (same, mut maybe): (Option<Kin>, Vec<(bool, Kin)>) = {
            let g = self.lock();
            let left = || g.jobs.iter().filter(|s| s.j.status != Status::Done && s.j.inner.is_none());
            let alike = |s: &Slot| {
                let named = s.j.name.to_lowercase() == base;
                let fits = if s.j.size > 0 && size > 0 { s.j.size == size } else { named };
                (fits && (named || s.done() > 0)).then_some(named)
            };
            (left().find(|s| s.j.url == e.link).map(|s| found(s, true)), left().filter(|s| s.j.status != Status::Checking).filter_map(|s| Some((alike(s)?, found(s, false)))).collect())
        };
        if same.is_some() {
            return same;
        }
        let src = src?;
        maybe.sort_by_key(|(named, k)| (!named, std::cmp::Reverse(k.done)));
        maybe.into_iter().take(5).find(|(named, k)| match self.part_of(k.id).map(|p| get::compare(&p, src, patience(cancel))) {
            Some(Ok(Same::Yes)) => true,
            Some(Ok(Same::No)) => false,
            // Its name and size have to do then.
            _ => *named && size > 0,
        }).map(|(_, k)| k)
    }

    /// Opens what's there of a download, for reading.
    fn part_of(&self, id: u64) -> Option<Arc<Part>> {
        let (part, size, done) = {
            let g = self.lock();
            let s = g.jobs.iter().find(|s| s.j.id == id)?;
            if let Some(p) = s.run.as_ref().and_then(|r| r.part.get()) {
                return Some(p.clone());
            }
            (s.j.part.clone(), s.j.size, s.j.done)
        };
        let file = fs::File::open(part).ok()?;
        let blocks = self.store.progress(id).map_or_else(|| Blocks::new(size), |b| Blocks::restore(size, &b));
        Some(Arc::new(Part { file, size, blocks: Mutex::new(blocks), first: AtomicU64::new(done / BLOCK), came: AtomicU64::new(0), dirty: AtomicBool::new(false) }))
    }

    /// Continues a download with this link from now on.
    pub fn adopt(&self, id: u64, e: &Entry) {
        let mut g = self.lock();
        let g = &mut *g;
        let Some(i) = g.jobs.iter().position(|s| s.j.id == id) else { return };
        if g.jobs[i].j.url != e.link {
            halt(g, i);
        }
        let s = &mut g.jobs[i];
        (s.j.url, s.j.login) = (e.link.clone(), e.login || s.j.login && s.j.url == e.link);
        s.j.pass = g.passes.iter().find(|p| p.0 == e.link).map(|p| Box::new(p.1.clone()));
        if let Some(src) = &e.source {
            s.j.mark = src.mark.clone();
            if e.inner.is_some() {
                s.j.inner = e.inner.clone();
            } else {
                s.j.size = src.size.unwrap_or(s.j.size);
            }
            g.fresh.insert(id, (Instant::now(), src.clone()));
        }
        if s.run.is_none() {
            s.j.status = Status::Queued;
        }
        (s.j.error, s.j.stale, s.tries, s.after) = (None, false, 0, None);
        g.save = true;
    }

    /// Gives a download another link, once that's known to lead to the same
    /// file. Takes a while.
    pub fn relink(&self, id: u64, text: &str, cancel: &AtomicBool) -> Result<(), String> {
        let link = crate::video::link::find_all(text).pop().ok_or("That isn't a link")?;
        let mut e = match self.look(&link, cancel) {
            Ok(Found::File(e)) => e,
            Ok(Found::Page(_)) => return Err("That's a web page, not the file itself".into()),
            Ok(Found::Folder(..)) => return Err("That's a folder, not a file".into()),
            Err(t) => return Err(t.to_string()),
        };
        let j = self.lock().jobs.iter().find(|s| s.j.id == id).map(|s| s.j.clone()).ok_or("It isn't on the list any more")?;
        if let (Some(m), Some(s)) = (&j.inner, &e.source) {
            // It may be packed again, but has to be the same inside.
            let all = zip::list(s, patience(cancel)).map_err(|t| t.to_string())?;
            let same = all.files.into_iter().find(|x| x.crc == m.crc && x.size == m.size && (x.packed == m.packed || j.done == 0) && x.path.rsplit('/').next() == m.path.rsplit('/').next());
            e.inner = Some(same.ok_or("This file isn't in the ZIP at that link")?);
            self.adopt(id, &e);
            return Ok(());
        }
        if let (Some(a), true) = (e.size(), j.size > 0) {
            if a != j.size {
                return Err(format!("That's a different file: {} instead of {}", crate::fmt::size(a), crate::fmt::size(j.size)));
            }
        }
        let same = match (self.part_of(id), &e.source) {
            (Some(p), Some(s)) if j.done > 0 => get::compare(&p, s, patience(cancel)).map_err(|t| t.to_string())?,
            _ => Same::Unclear,
        };
        if same == Same::No {
            return Err("That's a different file, though it has the same size".into());
        }
        self.adopt(id, &e);
        Ok(())
    }

    // ── The list ─────────────────────────────────────────────────────────────

    /// Puts files on the list; returns how many weren't on it yet. `folder` is
    /// the shared folder they're from, which they keep to.
    pub fn add(&self, items: &[Entry], dest: &Path, folder: Option<&str>) -> usize {
        self.put(items, dest, folder, false)
    }

    /// The same; with `later` they only go on the list for now.
    pub fn put(&self, items: &[Entry], dest: &Path, folder: Option<&str>, later: bool) -> usize {
        let mut g = self.lock();
        let g = &mut *g;
        let set = folder.map(|name| {
            g.next_id += 1;
            (g.next_id - 1, name.to_string())
        });
        let mut added = 0;
        for e in items {
            if g.jobs.iter().any(|s| open(s.j.status) && s.j.url == e.link && s.j.inner == e.inner) {
                continue;
            }
            let mut dir = dest.to_path_buf();
            if let Some(f) = folder {
                dir.push(safe_name(f));
                dir.extend(e.path.iter().map(|p| safe_name(p)));
            }
            let first = safe_name(&e.name);
            let (mut name, mut n) = (first.clone(), 2);
            let part = loop {
                let part = dir.join(format!("{name}.{PART}"));
                if !part.exists() && !g.jobs.iter().any(|s| s.j.part == part) {
                    break part;
                }
                name = numbered(&first, n);
                n += 1;
            };
            let id = g.next_id;
            g.next_id += 1;
            if let Some(s) = &e.source {
                g.fresh.insert(id, (Instant::now(), s.clone()));
            }
            let pass = g.passes.iter().find(|p| p.0 == e.link).map(|p| Box::new(p.1.clone()));
            g.jobs.push(Slot::new(Job {
                id, url: e.link.clone(), name, dest: dir, part, target: None, size: e.inner.as_ref().map_or(e.size().unwrap_or(0), |m| m.packed), done: 0, mark: e.source.as_ref().and_then(|s| s.mark.clone()),
                login: e.login, pass, status: if later { Status::Paused } else { Status::Queued }, error: None, stale: false, note: None, high: false, set: set.clone(), extracted: false, inner: e.inner.clone(), added: crate::now(), finished: 0, took: 0,
            }));
            added += 1;
        }
        g.save = true;
        added
    }

    /// Whether this is already complete in its folder.
    pub fn have(e: &Entry, dest: &Path, folder: Option<&str>) -> bool {
        let mut f = dest.to_path_buf();
        if let Some(d) = folder {
            f.push(safe_name(d));
            f.extend(e.path.iter().map(|p| safe_name(p)));
        }
        fs::metadata(f.join(safe_name(&e.name))).is_ok_and(|m| m.is_file() && e.size().is_none_or(|s| s == m.len()))
    }

    pub fn pause(&self, ids: &[u64]) {
        self.with(ids, |g, i| {
            if matches!(g.jobs[i].j.status, Status::Queued | Status::Active) {
                halt(g, i);
                g.jobs[i].j.status = Status::Paused;
            }
        });
    }

    /// Continues paused downloads, and tries failed ones again.
    pub fn resume(&self, ids: &[u64]) {
        self.with(ids, |g, i| {
            let s = &mut g.jobs[i];
            if matches!(s.j.status, Status::Paused | Status::Failed) {
                (s.j.status, s.j.error, s.j.stale, s.tries, s.after) = (Status::Queued, None, false, 0, None);
            }
        });
    }

    /// Throws away what's there and begins anew.
    pub fn restart(&self, ids: &[u64]) {
        let mut g = self.lock();
        for i in 0..g.jobs.len() {
            let (id, status) = (g.jobs[i].j.id, g.jobs[i].j.status);
            // While one is still ending, it would write on.
            if ids.contains(&id) && matches!(status, Status::Failed | Status::Paused) && !g.busy.contains(&id) {
                let j = &mut g.jobs[i].j;
                let _ = fs::remove_file(&j.part);
                self.store.drop_progress(id);
                (j.done, j.size, j.mark, j.took) = (0, 0, None, 0);
            }
        }
        drop(g);
        self.resume(ids);
    }

    pub fn retry_failed(&self) {
        let ids: Vec<u64> = self.lock().jobs.iter().filter(|s| s.j.status == Status::Failed).map(|s| s.j.id).collect();
        self.resume(&ids);
    }

    pub fn set_high(&self, ids: &[u64], on: bool) {
        self.with(ids, |g, i| g.jobs[i].j.high = on);
    }

    /// Puts these before everything else that's waiting.
    pub fn move_to_top(&self, ids: &[u64]) {
        let mut g = self.lock();
        let waits = |s: &Slot| matches!(s.j.status, Status::Queued | Status::Paused);
        let Some(at) = g.jobs.iter().position(waits) else { return };
        let rest = g.jobs.split_off(at);
        let (first, rest): (Vec<_>, Vec<_>) = rest.into_iter().partition(|s| waits(s) && ids.contains(&s.j.id));
        g.jobs.extend(first);
        g.jobs.extend(rest);
        g.save = true;
    }

    pub fn pause_all(&self, on: bool) {
        self.eng.set(|s| s.downloads_paused = on);
        let mut g = self.lock();
        for i in 0..g.jobs.len() {
            if on && g.jobs[i].j.status == Status::Active {
                halt(&mut g, i);
                g.jobs[i].j.status = Status::Queued;
            } else if !on && g.jobs[i].j.status == Status::Paused {
                g.jobs[i].j.status = Status::Queued;
            }
        }
        g.save = true;
    }

    /// Takes downloads off the list. Unfinished data goes with them; finished
    /// files stay on disk.
    pub fn remove(self: &Arc<Self>, ids: &[u64]) {
        let mut g = self.lock();
        let mut gone = vec![];
        for i in (0..g.jobs.len()).rev().filter(|i| ids.contains(&g.jobs[*i].j.id)).collect::<Vec<_>>() {
            halt(&mut g, i);
            let j = g.jobs.remove(i).j;
            g.fresh.remove(&j.id);
            // One that's still ending clears up after itself.
            if j.status != Status::Done && g.busy.insert(j.id) {
                gone.push(j);
            }
        }
        g.save = true;
        drop(g);
        let me = self.clone();
        spawn("cleaner", move || {
            for j in gone {
                me.clear(&j);
                me.lock().busy.remove(&j.id);
            }
        });
    }

    fn clear(&self, j: &Job) {
        let _ = fs::remove_file(&j.part);
        if j.inner.is_some() {
            let _ = fs::remove_file(out(&j.part));
        }
        self.store.drop_progress(j.id);
    }

    /// These files were archives. They're gone, and `to` is what came out.
    pub fn extracted(&self, gone: &[PathBuf], to: &Path, note: Option<String>) {
        let mut g = self.lock();
        for s in g.jobs.iter_mut().filter(|s| s.j.status == Status::Done && s.j.target.as_ref().is_some_and(|t| gone.contains(t))) {
            (s.j.target, s.j.extracted, s.j.note) = (Some(to.into()), true, note.clone());
        }
        g.save = true;
    }

    pub fn clear_done(&self) {
        let mut g = self.lock();
        g.jobs.retain(|s| s.j.status != Status::Done);
        g.save = true;
    }

    fn with(&self, ids: &[u64], f: impl Fn(&mut Inner, usize)) {
        let mut g = self.lock();
        for i in 0..g.jobs.len() {
            if ids.contains(&g.jobs[i].j.id) {
                f(&mut g, i);
            }
        }
        g.save = true;
    }

    pub fn view(&self) -> View {
        let g = self.lock();
        let now = Instant::now();
        View {
            rows: g.jobs.iter().map(|s| Row {
                j: Job { done: s.run.as_ref().and_then(|r| r.part.get()).map_or(s.j.done, |p| p.shown()), ..s.j.clone() },
                speed: s.speed,
                again: s.after.filter(|_| s.j.status == Status::Queued).map(|t| t.saturating_duration_since(now).as_secs() + 1),
                passing: s.run.as_ref().map(|r| r.again.load(Ordering::Relaxed)).filter(|n| *n > 0),
            }).collect(),
            speed: g.speed,
            history: g.history.iter().copied().collect(),
        }
    }

    /// Speed, average speed, bytes left and downloads left, for the tray icon.
    pub fn brief(&self) -> (f64, f64, u64, usize) {
        let g = self.lock();
        let recent: Vec<f32> = g.history.iter().rev().take(self.eng.limiter().telling(60)).copied().collect();
        let left = g.jobs.iter().filter(|s| open(s.j.status) && s.j.status != Status::Checking);
        let (n, b) = left.fold((0, 0), |(n, b), s| (n + 1, b + s.j.size.saturating_sub(s.done())));
        (g.speed, average(&recent), b, n)
    }

    // ── Behind the scenes ────────────────────────────────────────────────────

    fn manage(self: Arc<Self>) {
        let (mut sampled, mut saved) = (Instant::now(), Instant::now());
        while !self.stop.load(Ordering::Relaxed) {
            self.start_next();
            self.report();
            if sampled.elapsed() >= Duration::from_millis(500) {
                self.sample(sampled.elapsed().as_secs_f64());
                sampled = Instant::now();
            }
            if saved.elapsed() >= Duration::from_secs(2) {
                self.save();
                saved = Instant::now();
            }
            std::thread::sleep(TICK);
        }
    }

    fn start_next(self: &Arc<Self>) {
        let (paused, most) = self.eng.with_settings(|s| (s.downloads_paused, s.max_downloads.max(1)));
        if paused {
            return;
        }
        let mut g = self.lock();
        let g = &mut *g;
        let now = Instant::now();
        loop {
            let ready = |s: &Slot| s.j.status == Status::Queued && s.after.is_none_or(|t| t <= now) && !g.busy.contains(&s.j.id);
            let running = g.jobs.iter().filter(|s| s.run.is_some() && !s.j.high).count();
            let next = g.jobs.iter().position(|s| s.j.high && ready(s)).or_else(|| g.jobs.iter().position(ready).filter(|_| running < most));
            let Some(i) = next else { return };
            let run = Arc::new(Run::default());
            let s = &mut g.jobs[i];
            (s.run, s.sampled, s.after, s.j.status, s.j.error) = (Some(run.clone()), 0, None, Status::Active, None);
            let fresh = g.fresh.remove(&s.j.id).filter(|(t, _)| t.elapsed() < Duration::from_secs(120)).map(|f| f.1);
            let (me, j) = (self.clone(), s.j.clone());
            g.busy.insert(j.id);
            spawn("file", move || me.work(j, run, fresh));
        }
    }

    /// Lets the engine know what "when everything has finished" waits for.
    fn report(&self) {
        let g = self.lock();
        self.eng.set_outside(1, g.jobs.iter().map(|s| (s.j.id, match s.j.status {
            Status::Done | Status::Failed => Stage::Ended,
            Status::Paused => Stage::Paused,
            _ => Stage::Coming,
        })).collect());
    }

    fn sample(&self, secs: f64) {
        let mut g = self.lock();
        let g = &mut *g;
        let now = Instant::now();
        for s in &mut g.jobs {
            let Some(r) = s.run.as_ref().filter(|_| s.j.status == Status::Active) else {
                s.speed = 0.0;
                continue;
            };
            let b = r.received.load(Ordering::Relaxed);
            let new = b.saturating_sub(std::mem::replace(&mut s.sampled, b));
            g.received += new;
            s.j.took += (secs * 1000.0) as u64;
            s.speed = s.speed * 0.7 + new as f64 / secs * 0.3;
        }
        g.samples.push_back((now, g.received));
        while g.samples.len() > 2 && now.duration_since(g.samples[0].0) > Duration::from_secs(3) {
            g.samples.pop_front();
        }
        let (t0, b0) = g.samples[0];
        let span = now.duration_since(t0).as_secs_f64();
        g.speed = if span > 0.0 { (g.received - b0) as f64 / span } else { 0.0 };
        g.history.push_back(g.speed as f32);
        while g.history.len() > 120 {
            g.history.pop_front();
        }
    }

    fn save(&self) {
        let _one = self.saving.lock().unwrap_or_else(|p| p.into_inner());
        let data = {
            let mut g = self.lock();
            let active = g.jobs.iter().any(|s| s.run.is_some());
            if !std::mem::take(&mut g.save) && !active {
                return;
            }
            serde_json::to_vec(&g.jobs.iter().map(|s| &s.j).collect::<Vec<_>>()).unwrap_or_default()
        };
        if self.store.read(LIST).as_deref() != Some(&data[..]) {
            if let Err(e) = self.store.write(LIST, &data) {
                self.eng.notify(format!("Couldn't save the list of downloads: {e}"));
            }
        }
    }

    /// Stops everything and saves. Call once, before the engine's shutdown.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        for s in &self.lock().jobs {
            if let Some(r) = &s.run {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) && !self.lock().busy.is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.lock().save = true;
        self.save();
    }

    /// Changes a download, as long as this is still its current go.
    fn update(&self, run: &Arc<Run>, f: impl FnOnce(&mut Job)) {
        let mut g = self.lock();
        if let Some(s) = g.jobs.iter_mut().find(|s| s.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, run))) {
            f(&mut s.j);
        }
        g.save = true;
    }

    /// Writes down how far a download is. The data has to be on the disk first,
    /// or a power cut could leave holes that count as done.
    fn keep(&self, id: u64, run: &Arc<Run>, p: &Part) {
        if !p.dirty.swap(false, Ordering::Relaxed) {
            return;
        }
        let (done, bits) = (p.kept(), p.blocks.lock().unwrap().bitmap());
        if p.file.sync_data().and_then(|_| if p.size > 0 { self.store.save_progress(id, &bits) } else { Ok(()) }).is_err() {
            p.dirty.store(true, Ordering::Relaxed);
            return;
        }
        let mut g = self.lock();
        if let Some(s) = g.jobs.iter_mut().find(|s| s.j.id == id && s.run.as_ref().is_none_or(|r| Arc::ptr_eq(r, run))) {
            s.j.done = done;
        }
        g.save = true;
    }

    fn work(self: Arc<Self>, mut j: Job, run: Arc<Run>, fresh: Option<Source>) {
        let mut end = self.attempt(&mut j, &run, fresh);
        if let Some(p) = run.part.get() {
            self.keep(j.id, &run, p);
        }
        let mut placed = None;
        if let Ok(note) = &end {
            let from = if j.inner.is_some() { out(&j.part) } else { j.part.clone() };
            match place(&from, &j.dest.join(&j.name)) {
                Ok(t) => {
                    if from != j.part {
                        let _ = fs::remove_file(&j.part);
                    }
                    placed = Some((t, note.clone()));
                }
                Err(e) => end = Err(Trouble::Final(disk_error(&e, &j.dest))),
            }
        }
        // Not our fault if the whole connection is gone.
        let offline = matches!(end, Err(Trouble::Passing(..))) && !run.cancel.load(Ordering::Relaxed) && !net::online();
        let mut g = self.lock();
        let g = &mut *g;
        g.busy.remove(&j.id);
        g.save = true;
        let at = g.jobs.iter().position(|s| s.j.id == j.id);
        let Some(s) = at.map(|i| &mut g.jobs[i]) else {
            self.clear(&j); // taken off the list meanwhile
            return;
        };
        // Paused meanwhile, or even started again.
        let mine = s.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, &run));
        if mine {
            s.run = None;
            s.speed = 0.0;
        }
        if let Some((target, note)) = placed {
            let size = fs::metadata(&target).map_or(s.j.size, |m| m.len());
            (s.j.status, s.j.size, s.j.done, s.j.target, s.j.note) = (Status::Done, size, size, Some(target), note);
            (s.j.error, s.j.stale, s.j.finished) = (None, false, crate::now());
            if s.j.pass.take().is_some() {
                g.passes.retain(|p| p.0 != j.url);
            }
            self.store.drop_progress(j.id);
            return;
        }
        if !mine {
            return;
        }
        let useful = run.received.load(Ordering::Relaxed) > 0 && run.part.get().is_some_and(|p| p.kept() > j.done);
        // A limit that lasts for hours isn't a failure.
        let long = matches!(end, Err(Trouble::Passing(_, Some(d))) if d.as_secs() >= 1800);
        s.tries = if useful || offline || long { 0 } else { s.tries + 1 };
        let Err(t) = end else { return };
        s.j.error = Some(if offline { net::offline().into() } else { t.to_string() });
        let wait = |s: &mut Slot, d: Duration| {
            s.j.status = Status::Queued;
            s.after = Some(Instant::now() + d);
        };
        match t {
            Trouble::Cancelled => (s.j.status, s.j.error) = (Status::Queued, None),
            Trouble::Passing(..) if offline => wait(s, Duration::from_secs(4)),
            Trouble::Passing(_, d) if s.tries < TRIES => wait(s, d.unwrap_or_else(|| Duration::from_secs(1 << s.tries.min(6)))),
            t => {
                s.j.status = Status::Failed;
                s.j.stale = matches!(t, Trouble::Stale(_) | Trouble::Refused | Trouble::Passing(..));
                let settled = self.eng.with_settings(|s| s.login);
                s.j.error = Some(match t {
                    Trouble::Login if !settled => "Needs a login. Turn on “Use my browser's login” in the settings".into(),
                    Trouble::Login => "Needs a login, and the browser's didn't do".into(),
                    Trouble::Stale(_) | Trouble::Refused if s.j.done > 0 => "This link has stopped working. Paste a new one to continue".into(),
                    t => t.to_string(),
                });
            }
        }
    }

    /// One attempt from start to end. What it returns is a note.
    fn attempt(&self, j: &mut Job, run: &Arc<Run>, fresh: Option<Source>) -> Result<Option<String>, Trouble> {
        let cancel = &run.cancel;
        let src = match fresh {
            Some(s) => s,
            None => {
                let (r, login) = self.resolve(&j.url, j.login, cancel);
                j.login = login;
                r?
            }
        };
        if src.page && !j.name.to_lowercase().ends_with(".html") {
            return Err(Trouble::Stale("There's only a web page at this link now".into()));
        }
        let src = match &j.inner {
            Some(m) if !src.ranges => return Err(Trouble::Final(format!("The site only hands out the whole ZIP now, not {} alone", m.path))),
            Some(m) => zip::only(&src, m, patience(cancel))?,
            None => src,
        };
        let disk = |e: io::Error| Trouble::Final(disk_error(&e, &j.dest));
        fs::create_dir_all(&j.dest).map_err(disk)?;
        let there = fs::metadata(&j.part).map_or(0, |m| m.len());
        let have = j.done > 0 && there > 0;
        let size = match src.size {
            Some(n) if have && j.size > 0 && n != j.size => return Err(Trouble::Changed(format!("The file at this link is a different one now: {} instead of {}", crate::fmt::size(n), crate::fmt::size(j.size)))),
            // It began without a size, so it goes on by its blocks from the start.
            Some(n) => n,
            None if have => j.size,
            None => 0,
        };
        let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&j.part).map_err(disk)?;
        let grown = have && j.size == 0;
        let first = j.done.min(there) / BLOCK;
        let blocks = match self.store.progress(j.id) {
            _ if !have => Blocks::new(size),
            _ if grown => {
                let mut b = Blocks::new(size);
                (0..first as usize).filter(|i| ((*i as u64 + 1) * BLOCK) <= size).for_each(|i| _ = b.finish(0, i, Instant::now()));
                b
            }
            Some(bits) if there == size => Blocks::restore(size, &bits),
            _ => Blocks::new(size),
        };
        let part = Arc::new(Part { file, size, blocks: Mutex::new(blocks), first: AtomicU64::new(if have { first } else { 0 }), came: AtomicU64::new(0), dirty: AtomicBool::new(true) });
        if part.shown() > 0 && (j.mark.is_none() || j.mark != src.mark) {
            match get::compare(&part, &src, patience(cancel))? {
                Same::No => return Err(Trouble::Changed("The file at this link is a different one now".into())),
                Same::Unclear => part.blocks.lock().unwrap().forget_begun(),
                Same::Yes => {}
            }
        }
        let need = size.saturating_sub(part.shown()) + j.inner.as_ref().map_or(0, |m| m.size);
        if let Some(free) = free_space(&j.dest).filter(|f| *f < need) {
            return Err(Trouble::Final(format!("Not enough space: needs {}, {} free", crate::fmt::size(need), crate::fmt::size(free))));
        }
        if size > 0 {
            crate::sys::loose(&part.file);
            part.file.set_len(size).map_err(disk)?;
        }
        let _ = run.part.set(part.clone());
        self.update(run, |x| (x.size, x.mark, x.login) = (size, src.mark.clone(), j.login));
        self.keep(j.id, run, &part);
        let conns = self.eng.with_settings(|s| s.conns_per_download);
        if j.inner.is_none() || size > 0 {
            Go { part: &part, src: &src, conns, limiter: self.eng.limiter(), cancel, received: &run.received, again: &run.again, save: &|| self.keep(j.id, run, &part) }.run()?;
        }
        self.update(run, |x| x.status = Status::Checking);
        part.file.sync_all().map_err(disk)?;
        if let Some(m) = &j.inner {
            return match zip::unpack(&j.part, &out(&j.part), m, cancel).map_err(disk)? {
                Some(true) => Ok(None),
                Some(false) => Err(Trouble::Changed("It didn't come out whole: the ZIP is damaged, or has changed".into())),
                None => Err(Trouble::Cancelled),
            };
        }
        let mut note = None;
        if let Some(sum) = &src.sum {
            match get::matches(&part.file, sum, cancel).map_err(disk)? {
                None => return Err(Trouble::Cancelled),
                Some(true) => {}
                Some(false) => note = Some("Doesn't match the checksum from the site, so it may be damaged".into()),
            }
        }
        Ok(note)
    }
}

/// Where a file out of a ZIP is unpacked to.
fn out(part: &Path) -> PathBuf {
    let mut p = part.as_os_str().to_owned();
    p.push("-out");
    p.into()
}

/// Stops what a download has running. It stays busy until that ends.
fn halt(g: &mut Inner, i: usize) {
    let s = &mut g.jobs[i];
    s.j.done = s.done();
    (s.speed, s.after) = (0.0, None);
    if let Some(r) = s.run.take() {
        r.cancel.store(true, Ordering::Relaxed);
    }
}
