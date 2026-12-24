//! Videos from YouTube and the many other sites yt-dlp knows. They have a list
//! and slots of their own, next to MEGA's, and share its speed limit. They
//! never go through the free proxies.

pub mod extra;
pub mod link;
pub mod relay;
pub mod vod;
pub mod weigh;
pub mod ytdlp;

use crate::engine::store::{safe_name, Status, Store};
use crate::engine::{average, disk_error, free_space, place, spawn, Engine, Stage};
use crate::web::Kin;
use extra::{Extra, Sponsors};
use relay::{Meter, Relay};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use ytdlp::{Item, Order, Quality, Said, Subs, Tools, Trouble};

const TICK: Duration = Duration::from_millis(200);
/// Unfinished videos are kept in here, inside the folder they're for.
const WORK: &str = ".demuse";
const LIST: &str = "videos.json";

/// One video on the list, as saved.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    pub url: String,
    #[serde(default)]
    pub index: Option<usize>,
    pub title: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub secs: Option<u64>,
    #[serde(default)]
    pub thumb: Option<String>,
    pub quality: Quality,
    #[serde(default)]
    pub subs: Option<Subs>,
    #[serde(default)]
    pub extra: Extra,
    /// Opened with the user's login.
    #[serde(default)]
    pub login: bool,
    /// The playlist it came with: its number and name.
    #[serde(default)]
    pub set: Option<(u64, String)>,
    /// What the file will be called, without its ending.
    pub name: String,
    pub dest: PathBuf,
    /// Its own folder for unfinished data.
    pub work: PathBuf,
    pub status: Status,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub done: u64,
    /// 0 while it isn't known.
    #[serde(default)]
    pub size: u64,
    /// The resolution it really has.
    #[serde(default)]
    pub lines: Option<u32>,
    #[serde(default)]
    pub target: Option<PathBuf>,
    /// Goes before those that aren't, without waiting for a slot.
    #[serde(default)]
    pub high: bool,
    /// Something the user should know, though it worked.
    #[serde(default)]
    pub note: Option<String>,
    /// The recording of a live stream.
    #[serde(default)]
    pub vod: bool,
    /// Its size is what the site said, not a guess.
    #[serde(default)]
    pub sure: bool,
    /// What was done to it, if that's worth knowing.
    #[serde(default)]
    pub info: Option<String>,
    /// The same for every link to this video.
    #[serde(default)]
    pub key: String,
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
    /// What it's called on the list; parts of the same video differ.
    pub fn label(&self) -> String {
        match self.extra.part {
            Some((a, b)) => format!("{} ({} to {})", self.title, crate::fmt::clock(a), crate::fmt::clock(b)),
            None => self.title.clone(),
        }
    }

    /// How long it is, or the part that's wanted.
    pub fn length(&self) -> Option<u64> {
        self.extra.part.map(|(a, b)| b - a).or(self.secs)
    }

    /// What it is, in a word: its resolution, or the kind of sound file.
    pub fn kind(&self) -> String {
        let end = self.target.as_ref().and_then(|t| t.extension()).map(|e| e.to_string_lossy().to_lowercase());
        match end {
            // Some sites only have sound, whatever was asked for.
            Some(e) if e == "srt" => "Subtitles".into(),
            Some(e) if ["m4a", "mp3", "opus", "ogg", "aac", "flac", "wav"].contains(&e.as_str()) => if e == "opus" { "Opus".into() } else { e.to_uppercase() },
            _ => self.lines.map_or(self.quality, Quality::Lines).name(),
        }
    }
}

/// A yt-dlp at work.
struct Run {
    meter: Arc<Meter>,
    parts: Mutex<Parts>,
    /// How far the sync is fixed, in percent from 1 on.
    synced: AtomicU32,
    size: Mutex<Weight>,
}

/// What's known about the size of a recording.
#[derive(Clone, Copy, Default, PartialEq)]
enum Weight {
    /// Only what the progress lets guess.
    #[default]
    Unknown,
    /// It's being asked for, so nothing is guessed meanwhile.
    Asked,
    Known(u64),
}

/// The streams of one video: picture and sound are often apart.
#[derive(Default)]
struct Parts(Vec<Part>);

#[derive(Default)]
struct Part {
    format: String,
    done: u64,
    size: u64,
    /// How many of its pieces were finished when its size was last guessed.
    pieces: u64,
}

/// Pieces that are being fetched count among the bytes, but not among those
/// that are finished: with four at a time, about this many.
const UNDERWAY: f64 = 1.5;

impl Parts {
    fn expect(&mut self, of: Vec<(String, Option<u64>)>) {
        self.0 = of.into_iter().map(|(format, s)| Part { format, size: s.unwrap_or(0), ..Default::default() }).collect();
    }

    fn progress(&mut self, format: String, done: u64, total: Option<u64>, pieces: Option<(u64, u64)>, finished: bool) {
        let p = match self.0.iter_mut().position(|p| p.format == format) {
            Some(i) => &mut self.0[i],
            None => {
                self.0.push(Part { format, ..Default::default() });
                self.0.last_mut().expect("just added")
            }
        };
        p.done = p.done.max(done);
        // Only when a piece is finished, and only if it changes something: a
        // size that's a bit off is better than one that never rests.
        let guess = pieces.filter(|(at, _)| *at > 0 && *at != p.pieces).map(|(at, of)| {
            p.pieces = at;
            (p.done as f64 * (of as f64 / (at as f64 + UNDERWAY)).max(1.0)) as u64
        });
        let guess = guess.filter(|n| n.abs_diff(p.size) > p.size / 20);
        p.size = if finished { done } else { total.or(guess).unwrap_or(p.size).max(p.done) };
    }

    fn sum(&self) -> (u64, u64) {
        self.0.iter().fold((0, 0), |(d, s), p| (d + p.done, s + p.size))
    }
}

/// What came out of one attempt.
#[derive(Default, PartialEq)]
struct Got {
    files: Vec<PathBuf>,
    note: Option<String>,
    info: Option<String>,
}

/// What yt-dlp said about what it made.
#[derive(Default)]
struct Heard {
    file: Option<PathBuf>,
    secs: Option<f64>,
    /// How long it is without what was cut out.
    cut: Option<f64>,
    language: Option<String>,
}

struct Slot {
    j: Job,
    run: Option<Arc<Run>>,
    sampled: u64,
    speed: f64,
    /// Attempts in a row that brought nothing, and when the next one is due.
    tries: u32,
    after: Option<Instant>,
}

struct Inner {
    jobs: Vec<Slot>,
    next_id: u64,
    /// Work folders still in use by a yt-dlp that's stopping, or being deleted.
    busy: HashSet<PathBuf>,
    samples: VecDeque<(Instant, u64)>,
    received: u64,
    history: VecDeque<f32>,
    speed: f64,
    save: bool,
}

pub struct Videos {
    inner: Mutex<Inner>,
    eng: Arc<Engine>,
    store: Store,
    relay: Arc<Relay>,
    tools: Tools,
    stop: AtomicBool,
    saving: Mutex<()>,
}

/// What the window sees of one video.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub j: Job,
    pub speed: f64,
    /// Seconds until it's tried again.
    pub again: Option<u64>,
    /// How far its sync is fixed, in percent.
    pub synced: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    /// In the order they'll run.
    pub rows: Vec<Row>,
    pub speed: f64,
    pub history: Vec<f32>,
}

impl View {
    /// Bytes still to come, as far as that's known.
    pub fn left(&self) -> u64 {
        self.rows.iter().filter(|r| open(r.j.status) && r.j.status != Status::Paused).map(|r| r.j.size.saturating_sub(r.j.done)).sum()
    }
}

/// Not finished yet, and not given up either.
pub fn open(s: Status) -> bool {
    !matches!(s, Status::Done | Status::Failed)
}

/// What the user chose for the videos of one link.
#[derive(Clone, Debug)]
pub struct Wish {
    pub quality: Quality,
    pub subs: Option<Subs>,
    pub extra: Extra,
    pub dest: PathBuf,
    /// The playlist's name, to put them in a folder of their own.
    pub folder: Option<String>,
    /// The playlist's name, to show them together.
    pub list: Option<String>,
    /// How many it has, those not chosen included.
    pub total: usize,
    /// They only go on the list for now.
    pub later: bool,
}

impl Wish {
    fn folder(&self) -> PathBuf {
        self.folder.as_ref().map_or_else(|| self.dest.clone(), |f| self.dest.join(safe_name(f)))
    }

    /// A video's file name, without its ending. Numbered in a playlist's
    /// folder, so that a course stays in order.
    fn name(&self, i: &Item) -> String {
        let title = if i.title.is_empty() { "Video" } else { &i.title };
        let width = self.total.to_string().len().max(2);
        let name = stem(&if self.folder.is_some() && i.place > 0 { format!("{:0width$} {title}", i.place) } else { title.into() });
        match self.extra.part {
            Some((a, b)) => format!("{name} ({} - {})", crate::fmt::clock(a), crate::fmt::clock(b)).replace(':', "."),
            None => name,
        }
    }
}

impl Videos {
    pub fn start(store: Store, eng: Arc<Engine>) -> io::Result<Arc<Videos>> {
        Self::start_with(store, eng, Tools::default())
    }

    pub fn start_with(store: Store, eng: Arc<Engine>, tools: Tools) -> io::Result<Arc<Videos>> {
        let mut jobs: Vec<Job> = store.load(LIST).unwrap_or_default();
        for j in jobs.iter_mut().filter(|j| matches!(j.status, Status::Active | Status::Checking)) {
            j.status = Status::Queued;
        }
        let me = Arc::new(Videos {
            inner: Mutex::new(Inner {
                next_id: jobs.iter().flat_map(|j| [j.id, j.set.as_ref().map_or(0, |s| s.0)]).max().unwrap_or(0) + 1,
                jobs: jobs.into_iter().map(|j| Slot { j, run: None, sampled: 0, speed: 0.0, tries: 0, after: None }).collect(),
                busy: HashSet::new(),
                samples: VecDeque::new(),
                received: 0,
                history: VecDeque::new(),
                speed: 0.0,
                save: false,
            }),
            relay: Relay::start(eng.clone())?,
            eng,
            store,
            tools,
            stop: AtomicBool::new(false),
            saving: Mutex::new(()),
        });
        let v = me.clone();
        spawn("videos", move || v.manage());
        Ok(me)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn tools(&self) -> &Tools {
        *self.tools.browser.lock().unwrap_or_else(|p| p.into_inner()) = self.eng.with_settings(|s| s.browser.clone());
        &self.tools
    }

    /// Puts videos on the list; returns how many weren't on it yet.
    pub fn add(&self, items: &[Item], w: &Wish) -> usize {
        let mut g = self.lock();
        let g = &mut *g;
        let set = w.list.as_ref().map(|name| {
            g.next_id += 1;
            (g.next_id - 1, name.clone())
        });
        let dest = w.folder();
        let before = g.jobs.len();
        for i in items {
            if g.jobs.iter().any(|s| open(s.j.status) && s.j.url == i.url && s.j.index == i.index && s.j.quality == w.quality && s.j.extra == w.extra) {
                continue;
            }
            let id = g.next_id;
            g.next_id += 1;
            let size = match w.quality {
                Quality::Subs | Quality::Flac => None,
                q if q.audio() => i.audio,
                Quality::Best => i.choices.first().and_then(|c| c.size),
                Quality::Lines(q) => i.choices.iter().find(|c| c.short <= q).and_then(|c| c.size),
                _ => i.audio,
            };
            let size = size.map(|n| share(n, w.extra.part, i.secs));
            let title = if i.title.is_empty() { "Video".to_string() } else { i.title.clone() };
            g.jobs.push(Slot {
                j: Job {
                    id,
                    url: i.url.clone(),
                    index: i.index,
                    title,
                    by: i.by.clone(),
                    site: i.site.clone(),
                    secs: i.secs,
                    thumb: i.thumb.clone(),
                    quality: w.quality,
                    subs: w.subs.clone().filter(|_| !w.quality.audio()),
                    extra: w.extra.clone(),
                    login: i.login,
                    set: set.clone(),
                    name: w.name(i),
                    work: dest.join(WORK).join(format!("{id}-{:08x}", fastrand::u32(..))),
                    dest: dest.clone(),
                    status: if w.later { Status::Paused } else { Status::Queued },
                    error: None,
                    done: 0,
                    size: size.unwrap_or(0),
                    lines: None,
                    target: None,
                    high: false,
                    note: None,
                    vod: i.vod,
                    sure: false,
                    added: crate::now(),
                    finished: 0,
                    took: 0,
                    info: None,
                    key: i.key.clone(),
                },
                run: None,
                sampled: 0,
                speed: 0.0,
                tries: 0,
                after: None,
            });
        }
        g.save = true;
        g.jobs.len() - before
    }

    /// Which of these are in their folder already.
    pub fn have(&self, items: &[&Item], w: &Wish) -> Vec<bool> {
        let dir = w.folder();
        let ends: &[&str] = match w.quality {
            Quality::Lines(_) | Quality::Best => &["mp4", "mkv", "webm"],
            Quality::Subs => &["srt"],
            q => &[q.sound().unwrap_or("m4a")],
        };
        let there: HashSet<std::ffi::OsString> = fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.file_name()).collect();
        items.iter().map(|i| {
            let name = w.name(i);
            ends.iter().any(|e| there.contains(std::ffi::OsStr::new(&format!("{name}.{e}"))))
        }).collect()
    }

    /// Whether this is on the list and still to come.
    pub fn waiting_for(&self, i: &Item) -> bool {
        self.lock().jobs.iter().any(|s| open(s.j.status) && s.j.url == i.url && s.j.index == i.index)
    }

    /// The unfinished video that this link would continue.
    pub fn kin(&self, i: &Item) -> Option<Kin> {
        let going = !self.eng.with_settings(|s| s.videos_paused);
        let g = self.lock();
        let left: Vec<&Slot> = g.jobs.iter().filter(|s| s.j.status != Status::Done && s.j.index == i.index).collect();
        let s = left.iter().find(|s| s.j.url == i.url).or_else(|| left.iter().find(|s| alike(&s.j, i)))?;
        Some(Kin { id: s.j.id, name: s.j.title.clone(), done: s.j.done, size: s.j.size, same: s.j.url == i.url, going: going && s.j.status != Status::Paused && s.j.status != Status::Failed })
    }

    /// Continues a video with this link from now on.
    pub fn adopt(&self, id: u64, i: &Item) {
        let mut g = self.lock();
        let Some(n) = g.jobs.iter().position(|s| s.j.id == id) else { return };
        if g.jobs[n].j.url != i.url {
            halt(&mut g, n);
            g.jobs[n].j.sure = false;
        }
        let s = &mut g.jobs[n];
        (s.j.url, s.j.login) = (i.url.clone(), i.login);
        if !i.key.is_empty() {
            s.j.key = i.key.clone();
        }
        if s.run.is_none() {
            s.j.status = Status::Queued;
        }
        (s.j.error, s.tries, s.after) = (None, 0, None);
        g.save = true;
    }

    /// Gives a video another link, if that leads to the same one. Takes a while.
    pub fn relink(&self, id: u64, text: &str, cancel: &AtomicBool) -> Result<(), String> {
        let link = link::find_all(text).pop().ok_or("That isn't a link")?;
        let mut r = ytdlp::probe(self.tools(), &link, false, cancel);
        if r == Err(Trouble::Login) && self.eng.with_settings(|s| s.login) {
            r = ytdlp::probe(self.tools(), &link, true, cancel);
        }
        let found = r.map_err(|t| t.to_string())?;
        let j = self.lock().jobs.iter().find(|s| s.j.id == id).map(|s| s.j.clone()).ok_or("It isn't on the list any more")?;
        let i = found.items.iter().find(|i| i.url == j.url || alike(&j, i)).or(found.items.first()).ok_or("There's no video at this link")?;
        // Without a number to go by, its length has to do.
        let known = !j.key.is_empty() && !i.key.is_empty() && j.key.split(':').next() == i.key.split(':').next();
        let close = j.secs.zip(i.secs).is_none_or(|(a, b)| a.abs_diff(b) <= 2);
        if known && j.key != i.key || !close {
            return Err(format!("That's a different video: {}", i.title));
        }
        self.adopt(id, i);
        Ok(())
    }

    pub fn pause(&self, ids: &[u64]) {
        self.with(ids, |g, i| {
            if matches!(g.jobs[i].j.status, Status::Queued | Status::Active) {
                halt(g, i);
                g.jobs[i].j.status = Status::Paused;
            }
        });
    }

    /// Continues paused videos, and tries failed ones again.
    pub fn resume(&self, ids: &[u64]) {
        self.with(ids, |g, i| {
            let s = &mut g.jobs[i];
            if matches!(s.j.status, Status::Paused | Status::Failed) {
                (s.j.status, s.j.error, s.tries, s.after) = (Status::Queued, None, 0, None);
            }
        });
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
        self.eng.set(|s| s.videos_paused = on);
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

    /// Takes videos off the list. Unfinished data goes with them; finished
    /// files stay on disk.
    pub fn remove(self: &Arc<Self>, ids: &[u64]) {
        let mut g = self.lock();
        for i in (0..g.jobs.len()).rev().filter(|i| ids.contains(&g.jobs[*i].j.id)).collect::<Vec<_>>() {
            let running = g.jobs[i].run.is_some();
            halt(&mut g, i);
            let j = g.jobs.remove(i).j;
            self.forget(j.id);
            // A yt-dlp that's still stopping clears up after itself.
            if !running && j.status != Status::Done && g.busy.insert(j.work.clone()) {
                let me = self.clone();
                spawn("cleaner", move || {
                    clear(&j.work);
                    me.lock().busy.remove(&j.work);
                });
            }
        }
        g.save = true;
    }

    pub fn clear_done(&self) {
        let mut g = self.lock();
        g.jobs.retain(|s| {
            let keep = s.j.status != Status::Done;
            if !keep {
                self.forget(s.j.id);
            }
            keep
        });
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
                j: s.j.clone(),
                speed: s.speed,
                synced: s.run.as_ref().map(|r| r.synced.load(Ordering::Relaxed)).filter(|n| *n > 0),
                again: s.after.filter(|_| s.j.status == Status::Queued).map(|t| t.saturating_duration_since(now).as_secs() + 1),
            }).collect(),
            speed: g.speed,
            history: g.history.iter().copied().collect(),
        }
    }

    /// Speed, average speed, bytes left and videos left, for the tray icon.
    pub fn brief(&self) -> (f64, f64, u64, usize) {
        let g = self.lock();
        let recent: Vec<f32> = g.history.iter().rev().take(self.eng.limiter().telling(60)).copied().collect();
        let left = g.jobs.iter().filter(|s| open(s.j.status) && s.j.status != Status::Checking);
        let (n, b) = left.fold((0, 0), |(n, b), s| (n + 1, b + s.j.size.saturating_sub(s.j.done)));
        (g.speed, average(&recent), b, n)
    }

    // ── Thumbnails, kept because many sites' links to them expire ────────────

    fn thumb_file(&self, id: u64) -> PathBuf {
        self.store.dir.join("thumbs").join(id.to_string())
    }

    /// The picture of a video on the list; fetched once, then kept.
    pub fn thumb(&self, id: u64, url: &str) -> Option<Vec<u8>> {
        let f = self.thumb_file(id);
        if let Ok(b) = fs::read(&f) {
            return Some(b);
        }
        let b = picture(url)?;
        // Unless it was taken off the list meanwhile.
        if self.lock().jobs.iter().any(|s| s.j.id == id) {
            let _ = fs::create_dir_all(f.parent()?).and_then(|_| fs::write(f, &b));
        }
        Some(b)
    }

    fn forget(&self, id: u64) {
        let _ = fs::remove_file(self.thumb_file(id));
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
        let (paused, most) = self.eng.with_settings(|s| (s.videos_paused, s.max_videos.max(1)));
        if paused {
            return;
        }
        let mut g = self.lock();
        let now = Instant::now();
        loop {
            let ready = |s: &Slot| s.j.status == Status::Queued && s.after.is_none_or(|t| t <= now) && !g.busy.contains(&s.j.work);
            let running = g.jobs.iter().filter(|s| s.run.is_some() && !s.j.high).count();
            let next = g.jobs.iter().position(|s| s.j.high && ready(s)).or_else(|| g.jobs.iter().position(ready).filter(|_| running < most));
            let Some(i) = next else { return };
            let run = Arc::new(Run { meter: Arc::default(), parts: Mutex::default(), synced: AtomicU32::new(0), size: Mutex::default() });
            let s = &mut g.jobs[i];
            if s.j.sure && s.j.size > 0 {
                *run.size.lock().unwrap() = Weight::Known(s.j.size);
            }
            (s.run, s.sampled, s.after, s.j.status, s.j.error) = (Some(run.clone()), 0, None, Status::Active, None);
            let (me, j, n) = (self.clone(), s.j.clone(), s.tries);
            g.busy.insert(j.work.clone());
            spawn("video", move || me.work(j, run, n));
        }
    }

    /// Lets the engine know what "when everything has finished" waits for.
    fn report(&self) {
        let g = self.lock();
        self.eng.set_outside(0, g.jobs.iter().map(|s| (s.j.id, match s.j.status {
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
            let b = r.meter.received.load(Ordering::Relaxed);
            let new = b.saturating_sub(std::mem::replace(&mut s.sampled, b));
            g.received += new;
            s.j.took += (secs * 1000.0) as u64;
            s.speed = s.speed * 0.7 + new as f64 / secs * 0.3;
            // ffmpeg fetches those, and says nothing meanwhile.
            if s.j.extra.part.is_some() {
                s.j.done = b.min(s.j.size / 100 * 99);
            } else if s.j.done == 0 {
                // That was only the page, not the video.
                s.speed = 0.0;
            }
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
                self.eng.notify(format!("Couldn't save the list of videos: {e}"));
            }
        }
    }

    /// Stops everything and saves. Call once, before the engine's shutdown.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        for s in &self.lock().jobs {
            if let Some(r) = &s.run {
                r.meter.cancel.store(true, Ordering::Relaxed);
            }
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) && !self.lock().busy.is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.lock().save = true;
        self.save();
    }

    /// One attempt at a video, from start to end.
    fn work(self: Arc<Self>, mut j: Job, run: Arc<Run>, attempt: u32) {
        let mut end = self.download(&j, &run, attempt);
        if end == Err(Trouble::Sponsors) {
            j.extra.sponsors = Sponsors::Keep;
            end = self.download(&j, &run, attempt).map(|g| Got { note: Some("Its sponsors are still in it: SponsorBlock didn't answer".into()), ..g });
        }
        if end == Err(Trouble::Subs) && j.quality == Quality::Subs {
            end = Err(Trouble::Passing(Trouble::Subs.to_string()));
        }
        if end == Err(Trouble::Subs) {
            // The video matters more.
            j.subs = None;
            end = self.download(&j, &run, attempt).map(|g| Got { note: Some("Without subtitles: the site didn't hand them out".into()), ..g });
        }
        if end == Err(Trouble::Login) && !j.login && self.eng.with_settings(|s| s.login) {
            j.login = true;
            end = self.download(&j, &run, attempt);
        }
        let end = end.and_then(|mut g| {
            let several = g.files.len() > 1;
            for (n, f) in g.files.iter_mut().enumerate() {
                let ext = f.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                let part = if several { format!(" (part {})", n + 1) } else { String::new() };
                *f = place(f, &j.dest.join(format!("{}{part}{ext}", j.name))).map_err(|e| Trouble::Final(disk_error(&e, &j.dest)))?;
            }
            clear(&j.work);
            Ok(g)
        });
        let offline = matches!(end, Err(Trouble::Passing(_))) && !run.meter.cancel.load(Ordering::Relaxed) && !crate::net::online();
        let mut g = self.lock();
        let g = &mut *g;
        g.busy.remove(&j.work);
        g.save = true;
        let at = g.jobs.iter().position(|s| s.j.id == j.id);
        let Some(s) = at.map(|i| &mut g.jobs[i]) else {
            clear(&j.work); // taken off the list meanwhile
            return;
        };
        // Paused meanwhile, or even started again.
        let mine = s.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, &run));
        if mine {
            s.run = None;
            s.speed = 0.0;
            s.j.login = j.login;
        }
        match end {
            Ok(g) => {
                let size = g.files.iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum();
                (s.j.status, s.j.size, s.j.done, s.j.error) = (Status::Done, size, size, None);
                (s.j.target, s.j.note, s.j.info, s.j.finished) = (g.files.into_iter().next(), g.note, g.info, crate::now());
            }
            Err(_) if !mine => {}
            Err(Trouble::Cancelled) => s.j.status = Status::Queued,
            Err(t) => {
                // Bytes arriving mean that trying helps.
                // The whole connection being gone says nothing about the video.
                let useful = offline || run.meter.received.load(Ordering::Relaxed) > 4 << 20 && t != Trouble::Incomplete;
                s.tries = if useful { 0 } else { s.tries + 1 };
                let most = match t {
                    Trouble::Incomplete => 4,
                    Trouble::Passing(_) => 8,
                    _ => 0,
                };
                if t == Trouble::Incomplete {
                    clear(&j.work); // or it would count as finished again
                    s.j.done = 0;
                }
                s.j.error = Some(match t {
                    _ if offline => crate::net::offline().into(),
                    Trouble::Login if !j.login => "Needs a login. Turn on “Use my browser's login” in the settings".into(),
                    Trouble::Login => "Needs a login, and the browser's didn't do".into(),
                    _ => t.to_string(),
                });
                if s.tries < most {
                    s.j.status = Status::Queued;
                    s.after = Some(Instant::now() + Duration::from_secs(if offline { 5 } else { 3 << s.tries.min(5) }));
                } else {
                    s.j.status = Status::Failed;
                }
            }
        }
    }

    fn download(&self, j: &Job, run: &Arc<Run>, attempt: u32) -> Result<Got, Trouble> {
        fs::create_dir_all(&j.work).map_err(|e| Trouble::Final(disk_error(&e, &j.dest)))?;
        // Only whole recordings come as they were sent.
        let vod = j.vod && j.extra.part.is_none();
        let proxy = self.relay.admit(&run.meter);
        let common = self.eng.with_settings(|s| s.video_common);
        let order = Order { url: &j.url, index: j.index, quality: j.quality, common, subs: j.subs.as_ref(), proxy: &proxy, work: &j.work, attempt, vod, extra: &j.extra };
        let mut c = self.tools().command(j.login);
        c.args(ytdlp::arguments(&order));
        let end = self.follow(run, &mut c, vod);
        self.relay.dismiss(&run.meter);
        let said = end?;
        if j.quality == Quality::Subs {
            let found = fs::read_dir(&j.work).into_iter().flatten().flatten().map(|f| f.path());
            let mut files: Vec<PathBuf> = found.filter(|f| f.extension().is_some_and(|e| ["srt", "vtt", "ass", "ttml"].iter().any(|k| e == *k))).collect();
            files.sort();
            files.truncate(1);
            return if files.is_empty() { Err(Trouble::Final("There are no subtitles in that language".into())) } else { Ok(Got { files, ..Default::default() }) };
        }
        let mut file = said.file.ok_or(Trouble::Final("yt-dlp stopped without saying why".into()))?;
        // As long as what's left of it, if anything was left out.
        let (long, full) = (j.secs.map(|s| s as f64), said.secs);
        let secs = match j.extra.part {
            Some((a, b)) => Some(full.or(long).map_or(b, |s| b.min(s as u64)).saturating_sub(a) as f64),
            None => said.cut.or(full),
        };
        if vod {
            return self.sync(j, run, file, secs.or(j.secs.map(|s| s as f64)));
        }
        if !ytdlp::whole(&self.tools, &file, secs.or(j.secs.map(|s| s as f64)), j.quality.audio(), &run.meter.cancel) {
            return Err(if run.meter.cancel.load(Ordering::Relaxed) { Trouble::Cancelled } else { Trouble::Incomplete });
        }
        if let (true, true, Some(t)) = (j.extra.cover, j.quality.audio(), &j.thumb) {
            // A song without its cover is still one.
            file = extra::picture(t).and_then(|p| extra::cover(&self.tools, &file, &p, &run.meter.cancel)).unwrap_or(file);
        }
        let other = |v: &extra::Voice| said.language.as_ref().is_some_and(|l| !l.split('+').any(|l| extra::root(l) == extra::root(&v.code)));
        let note = j.extra.voice.as_ref().filter(|v| other(v)).map(|v| format!("It isn't available in {}", v.name));
        let info = said.cut.filter(|_| j.extra.sponsors == Sponsors::Cut).map(|c| match full.or(long).map(|f| f - c) {
            Some(s) if s >= 1.0 => format!("{} of sponsors cut out", crate::fmt::clock(s as u64)),
            _ => "No sponsors marked in it".into(),
        });
        Ok(Got { files: vec![file], note, info })
    }

    /// Makes a live stream's recording fit for editing; see [`vod`].
    fn sync(&self, j: &Job, run: &Arc<Run>, file: PathBuf, secs: Option<f64>) -> Result<Got, Trouble> {
        let cancel = &run.meter.cancel;
        let tell = |from: f64, to: f64| move |part: f64| run.synced.store(((from + (to - from) * part) as u32).clamp(1, 99), Ordering::Relaxed);
        {
            let mut g = self.lock();
            if let Some(s) = g.jobs.iter_mut().find(|s| s.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, run))) {
                s.j.status = Status::Checking;
            }
        }
        let sound = j.quality.sound();
        let work = || -> Result<Result<Got, Trouble>, vod::Hitch> {
            let plan = vod::plan(&file, cancel, &tell(1.0, 10.0))?;
            if secs.is_some_and(|s| s > 60.0 && plan.length().1 < s * 0.8) {
                return Ok(Err(Trouble::Incomplete));
            }
            let (need, free) = (fs::metadata(&file)?.len(), free_space(&j.work));
            if sound.is_none() && free.is_some_and(|f| f < need) {
                return Ok(Err(Trouble::Final(format!("Fixing the sync needs {} of free space for a while", crate::fmt::size(need)))));
            }
            let make = vod::Make { sound, title: &j.title, by: &j.by, url: &j.url };
            let (files, off) = vod::make(&self.tools, &file, &plan, &make, &j.work, cancel, &tell(10.0, 100.0))?;
            let note = (off > 0.2).then(|| format!("Sound and picture may be {off:.1} s apart at the end"));
            Ok(Ok(Got { files, info: note.is_none().then(|| plan.note(sound.is_none())).filter(|s| !s.is_empty()), note }))
        };
        match work() {
            Ok(end) => end,
            Err(_) if cancel.load(Ordering::Relaxed) => Err(Trouble::Cancelled),
            Err(vod::Hitch::Missing) => Err(Trouble::Final("ffmpeg isn't installed".into())),
            Err(vod::Hitch::Disk(e)) => Err(Trouble::Final(disk_error(&e, &j.dest))),
            Err(vod::Hitch::Odd(why)) if sound.is_some() => Err(Trouble::Final(format!("Couldn't get the sound out of it: {why}"))),
            // Hours of downloading aren't thrown away for that.
            Err(_) => {
                let stream = fs::File::open(&file).and_then(|mut f| { let mut b = [0]; f.read_exact(&mut b).map(|_| b[0] == 0x47) }).unwrap_or(false);
                let to = file.with_extension("ts");
                let file = if stream && fs::rename(&file, &to).is_ok() { to } else { file };
                Ok(Got { files: vec![file], note: Some("As the site sent it: fixing its sync didn't work".into()), info: None })
            }
        }
    }

    /// Runs yt-dlp and keeps the list up to date with what it says.
    fn follow(&self, run: &Arc<Run>, c: &mut std::process::Command, vod: bool) -> Result<Heard, Trouble> {
        let cancel = &run.meter.cancel;
        let mut child = ytdlp::launch(c).map_err(|_| Trouble::Missing)?;
        let (out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
        let err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        });
        let update = |f: &dyn Fn(&mut Job)| {
            let mut g = self.lock();
            if let Some(s) = g.jobs.iter_mut().find(|s| s.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, run))) {
                f(&mut s.j);
            }
        };
        let over = AtomicBool::new(false);
        let weigh = &|link: String| {
            let known = weigh::weigh(&link, &over, &|n, sure| {
                *run.size.lock().unwrap() = Weight::Known(n);
                update(&|j| (j.size, j.sure) = (n.max(j.done), sure));
            });
            if !known {
                *run.size.lock().unwrap() = Weight::Unknown;
            }
        };
        let (status, found) = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut heard = Heard::default();
                for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
                    for said in ytdlp::hear(String::from_utf8_lossy(&line).trim_end()) {
                        match said {
                            Said::Parts(p) => run.parts.lock().unwrap().expect(p),
                            Said::Stream(link) => {
                                let fresh = vod && {
                                    let mut w = run.size.lock().unwrap();
                                    let fresh = *w == Weight::Unknown;
                                    if fresh {
                                        *w = Weight::Asked;
                                    }
                                    fresh
                                };
                                if fresh {
                                    // What the site says about a recording may be half of it.
                                    update(&|j| if j.done == 0 { j.size = 0 });
                                    s.spawn(move || weigh(link));
                                }
                            }
                            Said::Progress { format, done, total, pieces, finished } => {
                                let (d, n) = {
                                    let mut p = run.parts.lock().unwrap();
                                    p.progress(format, done, total, pieces, finished);
                                    p.sum()
                                };
                                let w = *run.size.lock().unwrap();
                                update(&|j| {
                                    let n = match w {
                                        _ if finished => n,
                                        Weight::Unknown => n,
                                        Weight::Asked if j.size == 0 => 0,
                                        Weight::Asked => j.size.max(d),
                                        Weight::Known(n) => n.max(d),
                                    };
                                    (j.done, j.size, j.status) = (d, n, Status::Active);
                                });
                            }
                            Said::About { lines, secs, language } => {
                                heard.secs = secs.or(heard.secs);
                                heard.language = language;
                                update(&|j| j.lines = lines.filter(|_| !j.quality.audio()));
                            }
                            Said::Finishing => update(&|j| j.status = Status::Checking),
                            Said::Length(n) => heard.cut = Some(n),
                            Said::Done(p) => heard.file = Some(p),
                        }
                    }
                }
                heard
            });
            let status = ytdlp::wait(&mut child, cancel, None);
            over.store(true, Ordering::Relaxed);
            (status, reader.join().unwrap_or_default())
        });
        let err = err.join().unwrap_or_default();
        if cancel.load(Ordering::Relaxed) {
            return Err(Trouble::Cancelled);
        }
        match (status, found) {
            (Ok(Some(s)), heard) if s.success() => Ok(heard),
            _ => Err(ytdlp::judge(&err)),
        }
    }
}

/// What a part of something this large takes up.
pub fn share(size: u64, part: Option<(u64, u64)>, secs: Option<u64>) -> u64 {
    match part.zip(secs.filter(|s| *s > 0)) {
        Some(((a, b), all)) => (size as f64 * (b.min(all).saturating_sub(a) as f64 / all as f64)) as u64,
        None => size,
    }
}

/// Whether this is the video on the list, by its number on the site or, for
/// those without one, by its name and length.
fn alike(j: &Job, i: &Item) -> bool {
    if !j.key.is_empty() && !i.key.is_empty() {
        return j.key == i.key;
    }
    j.site == i.site && !i.title.is_empty() && j.title == i.title && j.secs.is_some() && j.secs == i.secs
}

/// Stops what a video has running. Its work folder stays busy until that ends.
fn halt(g: &mut Inner, i: usize) {
    let s = &mut g.jobs[i];
    (s.speed, s.after) = (0.0, None);
    if let Some(r) = s.run.take() {
        r.meter.cancel.store(true, Ordering::Relaxed);
    }
}

/// Deletes one video's unfinished data, and the folder around it if that was
/// the last.
fn clear(work: &Path) {
    let ours = work.parent().filter(|p| p.file_name().is_some_and(|n| n == WORK));
    if let Some(all) = ours {
        let _ = fs::remove_dir_all(work);
        let _ = fs::remove_dir(all);
    }
}

/// A file name for a title. Dots in it aren't the start of an ending.
fn stem(title: &str) -> String {
    let mut s = safe_name(title);
    let mut n = s.len().min(180);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s.truncate(n);
    s.trim_start_matches('.').trim_end().to_string()
}

/// Downloads a small picture.
pub fn picture(url: &str) -> Option<Vec<u8>> {
    use crate::net;
    let quit = AtomicBool::new(false);
    let p = net::Patience { cancel: &quit, connect: Duration::from_secs(8), stall: Duration::from_secs(12) };
    let (head, body) = net::get(&net::Url::parse(url)?, 8 << 20, p).ok()?;
    (head.status == 200 && !body.is_empty()).then_some(body)
}
