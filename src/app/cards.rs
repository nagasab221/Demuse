//! Downloads as the list sees them. Files, videos, MEGA and torrents all
//! become a [`Card`], and what belongs together becomes one [`Line`].

use super::list::{open_path, show_files, thousands};
use super::*;
use crate::order::{natural, Column, Sort};
use crate::torrent;
use crate::unpack::{self, List, Progress, State};
use crate::web;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One download, wherever it's from; of a MEGA folder it's one of its files.
#[derive(Default)]
pub struct Card {
    pub side: Side,
    pub id: u64,
    /// Empty for what MEGA has, whose links lead to whole folders.
    pub url: String,
    pub name: String,
    pub status: Option<Status>,
    pub error: Option<String>,
    pub note: Option<String>,
    pub size: u64,
    pub done: u64,
    pub speed: f64,
    pub again: Option<u64>,
    /// Something else it's busy with, and how far that is in percent.
    pub task: Option<(&'static str, u32)>,
    pub stale: bool,
    pub high: bool,
    pub set: Option<(u64, String)>,
    /// Where it's downloaded to.
    pub dest: PathBuf,
    pub target: Option<PathBuf>,
    pub added: u64,
    pub finished: u64,
    /// How long it was being downloaded, in milliseconds; 0 if unknown.
    pub took: u64,
    /// Firefox handed it over and would take it back.
    pub caught: bool,
    /// When a file on MEGA was last changed, 0 if unknown.
    pub time: u64,
    pub conns: usize,
    /// What's special about a video.
    pub video: Option<Box<video::Job>>,
    /// And about a torrent.
    pub torrent: Option<Box<torrent::Row>>,
    /// It's an archive that can be extracted, or already was.
    pub packed: bool,
    pub extracted: bool,
    pub unpack: Option<State>,
    /// It finished, but isn't there any more.
    pub gone: bool,
    /// Whether it stays when the list is cleaned up, if that's done at all.
    pub kept: Option<bool>,
}

impl Card {
    pub fn is(&self, s: Status) -> bool {
        self.status == Some(s)
    }

    /// Still to come.
    pub fn open(&self) -> bool {
        !self.is(Status::Done) && !self.is(Status::Failed)
    }

    pub fn busy(&self) -> bool {
        self.is(Status::Active) || self.is(Status::Checking) || self.extracting().is_some()
    }

    /// What remembers it, or the folder that it came in, between sessions.
    pub fn tag(&self) -> String {
        let kind = ["files", "videos", "mega", "torrents"][self.side as usize];
        match &self.set {
            Some((id, _)) => format!("{kind} set {id}"),
            None => format!("{kind} {}", self.id),
        }
    }

    /// What extracting it takes; a question if it needs a password.
    pub fn can_extract(&self) -> bool {
        self.packed && !self.extracted && !self.gone && self.is(Status::Done) && self.extracting().is_none()
    }

    pub fn extracting(&self) -> Option<Progress> {
        match self.unpack {
            Some(State::Running(p)) => Some(p),
            Some(State::Waiting) => Some(Progress::default()),
            _ => None,
        }
    }

    pub fn shares(&self) -> bool {
        self.torrent.as_ref().is_some_and(|t| t.j.sharing)
    }

    /// Settles what's to be said about extracting.
    fn unpacking(mut self, s: Option<&State>) -> Card {
        self.unpack = s.cloned();
        match s {
            Some(State::Password(wrong)) => self.note = Some(if *wrong { "That password is wrong" } else { "Needs a password to be extracted" }.into()),
            Some(State::Failed(e)) => self.note = Some(e.clone()),
            _ => {}
        }
        self
    }

    fn list(&self) -> List {
        match self.side {
            Side::Torrents => List::Torrents,
            Side::Mega => List::Mega,
            _ => List::Files,
        }
    }

    pub fn icon(&self) -> Icon {
        match self.side {
            _ if self.extracted => Icon::Folder,
            Side::Torrents => Icon::Magnet,
            Side::Videos if self.video.as_ref().is_some_and(|v| v.quality.audio()) => Icon::Sound,
            Side::Videos => Icon::Video,
            _ if self.packed => Icon::Extract,
            Side::Mega => Icon::Mega,
            Side::Files => icon_for(&self.name),
        }
    }

    /// The folder it's in, as far as it's known.
    fn place(&self) -> &Path {
        match &self.target {
            Some(t) if self.extracted => t,
            Some(t) if self.is(Status::Done) => t.parent().unwrap_or(t),
            _ => &self.dest,
        }
    }
}

/// Everything of one kind.
pub struct Cards {
    pub side: Side,
    pub rows: Vec<Card>,
    pub speed: f64,
    /// The speed to count on.
    pub average: f64,
    pub history: Vec<f32>,
    pub paused: bool,
    pub up: f64,
}

type Busy = HashMap<(List, u64), State>;

impl Cards {
    pub fn videos(v: video::View, paused: bool, telling: usize) -> Cards {
        Cards {
            side: Side::Videos, speed: v.speed, average: average(&lately(&v.history, telling)), paused, up: 0.0, history: v.history,
            rows: v.rows.into_iter().map(|r| {
                let j = r.j;
                Card {
                    side: Side::Videos, id: j.id, url: j.url.clone(), name: j.label(), status: Some(j.status), error: j.error.clone(), note: j.note.clone(), size: j.size, done: j.done, speed: r.speed, again: r.again,
                    task: r.synced.map(|n| ("Fixing the sync", n)), high: j.high, set: j.set.clone(), dest: j.dest.clone(), target: j.target.clone(), added: j.added, finished: j.finished, took: j.took, video: Some(Box::new(j)), ..Default::default()
                }
            }).collect(),
        }
    }

    pub fn torrents(v: torrent::View, paused: bool, telling: usize, busy: &Busy) -> Cards {
        Cards {
            side: Side::Torrents, speed: v.speed, average: average(&lately(&v.history, telling)), paused, up: v.up, history: v.history,
            rows: v.rows.into_iter().map(|r| {
                let j = &r.j;
                Card {
                    side: Side::Torrents, id: j.id, url: j.magnet.clone(), name: j.name.clone(), status: Some(j.status.0), error: j.error.clone(), note: j.note.clone(), size: j.size, done: j.done, speed: r.speed, again: r.again,
                    task: r.task, high: j.high, dest: j.dest.clone(), target: j.extracted.clone(), packed: r.packed, extracted: j.extracted.is_some(), added: j.added, finished: j.finished, took: j.took, torrent: Some(Box::new(r.clone())), ..Default::default()
                }.unpacking(busy.get(&(List::Torrents, r.j.id)))
            }).collect(),
        }
    }

    pub fn files(v: web::View, paused: bool, telling: usize, busy: &Busy) -> Cards {
        Cards {
            side: Side::Files, speed: v.speed, average: average(&lately(&v.history, telling)), paused, up: 0.0, history: v.history,
            rows: v.rows.into_iter().map(|r| {
                let j = r.j;
                let (packed, id) = (unpack::is_archive(&j.name), j.id);
                Card {
                    side: Side::Files, id: j.id, url: j.url, name: j.name, status: Some(j.status), error: j.error, note: j.note, size: j.size, done: j.done, speed: r.speed, again: r.again,
                    task: r.passing.map(|n| ("Catching up", n)), stale: j.stale, high: j.high, set: j.set, dest: j.dest, target: j.target, extracted: j.extracted, packed, caught: j.pass.as_ref().is_some_and(|p| p.from > 0), added: j.added, finished: j.finished, took: j.took, ..Default::default()
                }.unpacking(busy.get(&(List::Files, id)))
            }).collect(),
        }
    }

    /// Takes the files out of `v`.
    pub fn mega(v: &mut View, average: f64, busy: &Busy) -> Cards {
        // A link to one file has no folder around it.
        let titles: HashMap<u64, &OpRow> = v.ops.iter().map(|o| (o.id, o)).collect();
        // A file with high priority is taking the connections.
        let yielding = v.rows.iter().any(|r| r.high && r.status == Status::Active && r.conns > 0);
        let place: HashMap<u64, usize> = v.ops.iter().enumerate().map(|(n, o)| (o.id, n)).collect();
        let mut rows = std::mem::take(&mut v.rows);
        rows.sort_by_key(|r| place.get(&r.op).copied());
        Cards {
            side: Side::Mega, speed: v.speed, average, paused: v.settings.paused, up: 0.0, history: v.history.clone(),
            rows: rows.into_iter().map(|r| {
                let set = titles.get(&r.op).filter(|o| o.files > 1 || o.title != r.name).map(|o| (o.id, o.title.clone()));
                let id = r.id;
                let idle = r.status == Status::Active && r.conns == 0 && yielding && !r.high;
                Card {
                    side: Side::Mega, id, packed: unpack::is_archive(&r.name), name: r.name, status: Some(if idle { Status::Queued } else { r.status }), error: r.error, size: r.size, done: r.done, speed: r.speed, high: r.high, set,
                    task: (r.status == Status::Checking && r.size > 0).then(|| ("Checking", (r.done * 100 / r.size) as u32)),
                    dest: r.folder, target: Some(r.target), extracted: r.extracted, time: r.time, conns: r.conns, added: r.added, finished: r.finished, took: r.took, ..Default::default()
                }.unpacking(busy.get(&(List::Mega, id)))
            }).collect(),
        }
    }

    pub fn coming(&self) -> bool {
        self.rows.iter().any(Card::open)
    }

    /// Without anything on its way, what's left of the measured speed is old.
    pub fn running(&self) -> bool {
        self.rows.iter().any(|r| r.is(Status::Active))
    }

    pub fn failed(&self) -> usize {
        self.rows.iter().filter(|r| r.is(Status::Failed)).count()
    }

    /// A download's share of the speed above, so the two never disagree.
    pub fn speed_of(&self, rows: &[&Card]) -> f64 {
        self.part_of(rows, self.speed)
    }

    /// The same of the speed to count on.
    pub fn average_of(&self, rows: &[&Card]) -> f64 {
        self.part_of(rows, self.average)
    }

    fn part_of(&self, rows: &[&Card], whole: f64) -> f64 {
        let all: f64 = self.rows.iter().map(|r| r.speed).sum();
        if all > 0.0 {
            return whole * rows.iter().map(|r| r.speed).sum::<f64>() / all;
        }
        // The next file has only just begun, and has no speed of its own yet.
        let on = |r: &Card| r.is(Status::Active);
        let n = self.rows.iter().filter(|r| on(r)).count();
        if n > 0 { whole * rows.iter().filter(|r| on(r)).count() as f64 / n as f64 } else { 0.0 }
    }
}

/// Data comes in bursts, with the site being asked in between, so only the
/// moments that it came count.
fn lately(history: &[f32], telling: usize) -> Vec<f32> {
    history.iter().rev().take(telling.min(40)).copied().filter(|s| *s > 2048.0).collect()
}

/// "ZIP file", from its name.
pub(super) fn kind_of(name: &str) -> String {
    Path::new(name).extension().filter(|e| e.len() <= 5).map_or("File".into(), |e| format!("{} file", e.to_string_lossy().to_uppercase()))
}

pub(super) fn icon_for(name: &str) -> Icon {
    let e = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase());
    match e.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" => Icon::Video,
        "mp3" | "flac" | "m4a" | "ogg" | "opus" | "wav" => Icon::Sound,
        _ => Icon::File,
    }
}

// ── Lines ────────────────────────────────────────────────────────────────────

/// What a line is about: one download, or several that came together.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    One(Side, u64),
    Set(Side, u64),
}

pub struct Line<'a> {
    pub key: Key,
    pub name: &'a str,
    pub rows: Vec<&'a Card>,
}

/// The tabs at the top.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Active,
    Waiting,
    Done,
    Failed,
}

impl Line<'_> {
    pub fn side(&self) -> Side {
        self.rows[0].side
    }

    pub fn has(&self, s: Status) -> bool {
        self.rows.iter().any(|r| r.is(s))
    }

    pub fn busy(&self) -> bool {
        self.rows.iter().any(|r| r.busy())
    }

    pub fn finished(&self) -> bool {
        self.rows.iter().all(|r| r.is(Status::Done))
    }

    pub fn is_in(&self, f: Filter) -> bool {
        match f {
            Filter::All => true,
            Filter::Active => self.busy(),
            Filter::Waiting => !self.busy() && self.rows.iter().any(|r| r.open()),
            Filter::Done => self.finished() && !self.busy(),
            Filter::Failed => self.has(Status::Failed),
        }
    }

    pub fn added(&self) -> u64 {
        self.rows.iter().map(|r| r.added).max().unwrap_or(0)
    }

    /// The size, once it's known of all.
    pub fn size(&self) -> Option<u64> {
        self.rows.iter().map(|r| (r.size > 0).then_some(r.size)).sum()
    }
}

/// How far these are. Counted by files if not all of their sizes are known.
pub fn part(rows: &[&Card]) -> f64 {
    let done = |r: &&Card| if r.is(Status::Done) { r.size } else { r.done.min(r.size) };
    if rows.iter().all(|r| r.size > 0) {
        rows.iter().map(done).sum::<u64>() as f64 / rows.iter().map(|r| r.size).sum::<u64>() as f64
    } else {
        rows.iter().map(|r| if r.is(Status::Done) { 1.0 } else { r.done as f64 / r.size.max(r.done).max(1) as f64 }).sum::<f64>() / rows.len().max(1) as f64
    }
}

/// Everything as lines, what came together in one.
pub fn lines(all: &[Cards; 4]) -> Vec<Line<'_>> {
    let mut out: Vec<Line> = vec![];
    for c in all {
        let mut at: HashMap<u64, usize> = HashMap::new();
        for r in &c.rows {
            match &r.set {
                Some((id, name)) => {
                    let i = *at.entry(*id).or_insert_with(|| {
                        out.push(Line { key: Key::Set(c.side, *id), name, rows: vec![] });
                        out.len() - 1
                    });
                    out[i].rows.push(r);
                }
                None => out.push(Line { key: Key::One(c.side, r.id), name: &r.name, rows: vec![r] }),
            }
        }
    }
    // One left of several is just itself.
    for l in out.iter_mut().filter(|l| l.rows.len() == 1 && l.side() != Side::Mega) {
        (l.key, l.name) = (Key::One(l.side(), l.rows[0].id), &l.rows[0].name);
    }
    out
}

pub fn sort(lines: &mut [Line], all: &[Cards; 4], by: Sort) {
    let newest = |l: &Line| (l.added(), l.rows.iter().map(|r| r.id).max());
    let speed = |l: &Line| all[l.side() as usize].speed_of(&l.rows);
    let left = |l: &Line| {
        let s = all[l.side() as usize].average_of(&l.rows);
        let n: u64 = l.rows.iter().filter(|r| r.open()).map(|r| r.size.saturating_sub(r.done)).sum();
        if s > 2048.0 { (n as f64 / s) as u64 } else { u64::MAX }
    };
    let rank = |l: &Line| [Filter::Active, Filter::Waiting, Filter::Failed].iter().position(|f| l.is_in(*f)).unwrap_or(3);
    macro_rules! by {
        ($f:expr) => {{
            let mut k: Vec<_> = lines.iter().map($f).enumerate().map(|(i, k)| (k, i)).collect();
            k.sort_by(|a, b| { let o = a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal); if by.desc { o.reverse() } else { o } });
            k.into_iter().map(|k| k.1).collect::<Vec<usize>>()
        }};
    }
    lines.sort_by_key(|l| std::cmp::Reverse(newest(l)));
    let order = match by.by {
        Column::Name => {
            lines.sort_by(|a, b| { let o = natural(a.name, b.name); if by.desc { o.reverse() } else { o } });
            return;
        }
        Column::Added => {
            if !by.desc {
                lines.reverse();
            }
            return;
        }
        Column::Size => by!(|l: &Line| l.rows.iter().map(|r| r.size).sum::<u64>()),
        Column::Status => by!(rank),
        Column::Speed => by!(speed),
        Column::Left => by!(left),
    };
    let mut place = vec![0; order.len()];
    order.iter().enumerate().for_each(|(n, i)| place[*i] = n);
    let mut n = 0;
    lines.sort_by_cached_key(|_| { n += 1; place[n - 1] });
}

// ── What a line says ─────────────────────────────────────────────────────────

/// What the column for the state shows.
pub enum Stat {
    Bar(f64, Color32),
    Word(String, Color32),
}

/// A line's words, for the list as well as for a folder's files.
pub struct Look {
    pub icon: Icon,
    pub name: String,
    pub high: bool,
    /// Said beside the name.
    pub note: Option<(String, Color32)>,
    pub size: String,
    pub stat: Stat,
    pub speed: (String, Color32),
    pub left: String,
    pub extract: bool,
    pub added: String,
    /// What the icon turns into under the pointer.
    pub turn: Option<Turn>,
}

/// The button in place of a row's icon.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Turn {
    Pause,
    Start,
    /// It waits for its turn, or for another try, and needn't.
    Now,
    Again,
}

impl Turn {
    /// What fits these. Nothing for those that have finished, or are about to.
    fn of(paused: bool, rows: &[&Card]) -> Option<Turn> {
        let any = |s: Status| rows.iter().any(|r| r.is(s));
        match () {
            _ if rows.iter().any(|r| r.extracting().is_some()) => None,
            _ if any(Status::Active) || any(Status::Checking) && rows[0].side == Side::Torrents && !paused => Some(Turn::Pause),
            _ if any(Status::Queued) && !paused => Some(Turn::Now),
            _ if any(Status::Queued) || any(Status::Paused) => Some(Turn::Start),
            _ if any(Status::Checking) => None,
            _ => any(Status::Failed).then_some(Turn::Again),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Turn::Pause => Icon::Pause,
            Turn::Start | Turn::Now => Icon::Play,
            Turn::Again => Icon::Retry,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Turn::Pause => "Pause",
            Turn::Start => "Start",
            Turn::Now => "Start now",
            Turn::Again => "Try again",
        }
    }

    pub fn does(self) -> Do {
        match self {
            Turn::Pause => Do::Pause,
            Turn::Start | Turn::Again => Do::Resume,
            Turn::Now => Do::Now,
        }
    }
}

/// `all` is everything of the same kind.
pub fn look(p: &Palette, all: &Cards, name: &str, rows: &[&Card]) -> Look {
    let r = rows[0];
    let one = rows.len() == 1;
    let n = rows.len();
    let count = |f: &dyn Fn(&Card) -> bool| rows.iter().filter(|r| f(r)).count();
    let (done, failed, open) = (count(&|r| r.is(Status::Done)), count(&|r| r.is(Status::Failed)), count(&|r| r.open()));
    let part = part(rows);
    let mut l = Look {
        icon: if one { r.icon() } else if r.side == Side::Mega { Icon::Mega } else if r.side == Side::Videos { Icon::Video } else { Icon::Folder },
        name: name.into(),
        high: open > 0 && rows.iter().filter(|r| r.open()).all(|r| r.high),
        note: None,
        size: if rows.iter().all(|r| r.size > 0) { fmt::size(rows.iter().map(|r| r.size).sum()) } else { String::new() },
        stat: Stat::Word(String::new(), p.sub),
        speed: (String::new(), p.sub),
        left: String::new(),
        extract: rows.iter().any(|r| r.can_extract()),
        added: fmt::day(rows.iter().map(|r| r.added).max().unwrap_or(0)),
        turn: Turn::of(all.paused, rows),
    };
    // The one that's being extracted has the word, however many there are.
    if let Some((r, x)) = rows.iter().filter_map(|r| Some((r, r.extracting()?))).max_by_key(|x| x.1.size) {
        l.extract = false;
        l.note = Some((if one { extracting_line(x) } else { format!("{}, {}", extracting_line(x), r.name) }, p.sub));
        l.stat = if x.size == 0 { Stat::Word("Waiting".into(), p.sub) } else { Stat::Bar(x.done as f64 / x.size as f64, p.accent) };
        if x.size > 0 && x.done > 0 && x.done < x.size {
            l.speed = if x.still { ("Disk is busy".into(), p.sub) } else { (fmt::speed(x.speed), p.ink) };
            l.left = x.left.map(|s| fmt::time(s.max(1))).unwrap_or_default();
        }
        return l;
    }
    let far = if n == 1 { None } else if done == 0 || done == n { Some(format!("{} {}", thousands(n), things(r.side))) } else { Some(format!("{} of {} {}", thousands(done), thousands(n), things(r.side))) };
    if open == 0 {
        if failed == 0 {
            let up: f64 = rows.iter().filter_map(|r| r.torrent.as_ref()).map(|t| t.up).sum();
            let shares = rows.iter().any(|r| r.shares()) && !all.paused;
            let gone = count(&|r| r.gone);
            l.stat = if gone == n { Stat::Word(if one { "File missing" } else { "Files missing" }.into(), p.warn) } else if shares { Stat::Word("Sharing".into(), p.ok) } else { Stat::Word(if rows.iter().all(|r| r.extracted) { "Extracted" } else { "Done" }.into(), p.faint) };
            if shares && up > 512.0 {
                l.speed = (format!("{} up", fmt::speed(up)), p.sub);
            }
            l.note = match rows.iter().find_map(|r| r.note.clone()) {
                _ if gone > 0 && !one && gone < n => Some((format!("{} of {} {} missing", thousands(gone), thousands(n), things(r.side)), p.warn)),
                Some(s) => Some((s, p.warn)),
                None => far.map(|f| (f, p.sub)),
            };
        } else {
            // How far it got, as with one that's paused.
            if part > 0.0 {
                l.stat = Stat::Bar(part, p.danger);
                l.speed = ("Failed".into(), p.danger);
            } else {
                l.stat = Stat::Word("Failed".into(), p.danger);
            }
            l.note = if one { r.error.clone().map(|e| (e, p.danger)) } else { Some((format!("{} of {} {} failed", thousands(failed), thousands(n), things(r.side)), p.danger)) };
        }
        return l;
    }
    let speed = all.speed_of(rows);
    let average = all.average_of(rows);
    let busy = rows.iter().any(|r| r.busy());
    if part > 0.0 || rows.iter().any(|r| r.done > 0) {
        l.stat = Stat::Bar(part, if busy { p.accent } else { p.faint });
    }
    l.note = far.map(|f| (if failed > 0 { format!("{f}, {} failed", thousands(failed)) } else { f }, p.sub));
    let word = if busy {
        if speed > 512.0 {
            l.speed = (fmt::speed(speed), p.ink);
            let left: u64 = rows.iter().filter(|r| r.open()).map(|r| r.size.saturating_sub(r.done)).sum();
            if average > 2048.0 && left > 0 && !all.paused {
                l.left = fmt::time((left as f64 / average) as u64);
            }
            None
        } else if let (true, Some((t, x))) = (one, r.task) {
            l.stat = Stat::Bar(x as f64 / 100.0, p.accent);
            l.note = Some((t.into(), p.sub));
            None
        } else if rows.iter().all(|r| !r.is(Status::Active)) {
            Some(if r.side == Side::Videos { "Finishing" } else { "Checking" }.to_string())
        } else if r.torrent.is_some() {
            // Too long for a column.
            let s = torrents::doing(r.torrent.as_deref());
            if s.len() > 16 {
                l.note = Some((s.into(), p.sub));
                Some("Starting".into())
            } else {
                Some(s.into())
            }
        } else if r.done > 0 || r.conns > 0 {
            Some("Connecting".into())
        } else {
            Some("Starting".into())
        }
    } else {
        if let Some(e) = r.error.as_ref().filter(|_| one) {
            l.note = Some((e.clone(), p.warn));
        }
        Some(match r.again.filter(|_| one && r.is(Status::Queued) && !all.paused) {
            Some(s) => format!("Again in {}", fmt::time(s)),
            None if all.paused || rows.iter().filter(|r| r.open()).all(|r| r.is(Status::Paused)) => "Paused".into(),
            None => "Waiting".into(),
        })
    };
    if let Some(w) = word {
        if let Stat::Word(s, _) = &mut l.stat { *s = w } else { l.speed.0 = w }
    }
    l
}

/// What a kind of download is called when there are several.
pub(super) fn things(side: Side) -> &'static str {
    match side {
        Side::Videos => "videos",
        Side::Torrents => "torrents",
        _ => "files",
    }
}

/// What's said beside the name of an archive meanwhile.
pub(super) fn extracting_line(x: Progress) -> String {
    let n = |n: u64| thousands(n as usize);
    match x.files {
        _ if x.size == 0 => "Waiting to be extracted".into(),
        _ if x.done >= x.size => "Finishing".into(),
        _ if x.at.1 > 1 => format!("Extracting {} of {}", x.at.0, x.at.1),
        (a, b) if b > 1 => format!("Extracting, {} of {} files", n(a), n(b)),
        (a, _) if a > 1 => format!("Extracting, {} files", n(a)),
        _ => "Extracting".into(),
    }
}

// ── What can be done ─────────────────────────────────────────────────────────

/// What every kind of download can be told.
pub trait Keeper {
    fn pause(&self, ids: &[u64]);
    fn resume(&self, ids: &[u64]);
    fn set_high(&self, ids: &[u64], on: bool);
    fn move_to_top(&self, ids: &[u64]);
    fn remove(&self, ids: &[u64]);
    fn pause_all(&self, on: bool);
    fn retry_failed(&self);
    fn clear_done(&self);
}

macro_rules! keeper {
    ($($t:ty),*) => {$(impl Keeper for Arc<$t> {
        fn pause(&self, ids: &[u64]) { <$t>::pause(self, ids) }
        fn resume(&self, ids: &[u64]) { <$t>::resume(self, ids) }
        fn set_high(&self, ids: &[u64], on: bool) { <$t>::set_high(self, ids, on) }
        fn move_to_top(&self, ids: &[u64]) { <$t>::move_to_top(self, ids) }
        fn remove(&self, ids: &[u64]) { <$t>::remove(self, ids) }
        fn pause_all(&self, on: bool) { <$t>::pause_all(self, on) }
        fn retry_failed(&self) { <$t>::retry_failed(self) }
        fn clear_done(&self) { <$t>::clear_done(self) }
    })*};
}
keeper!(Videos, web::Files, torrent::Torrents, Engine);

#[derive(Clone, Copy, PartialEq)]
pub enum Do {
    Open,
    Folder,
    Pause,
    Resume,
    /// Without waiting for a turn.
    Now,
    Restart,
    High(bool),
    Next,
    Relink,
    /// Firefox downloads it instead.
    Firefox,
    CopyLink,
    CopyName,
    Remove,
    Extract,
    StopExtracting,
    /// Into another format.
    Convert,
    /// For torrents only.
    Play,
    Share(bool),
    KeepSharing(bool),
    InOrder(bool),
    Recheck,
    Announce,
    Track,
    Move,
    Rename,
    /// With its files.
    Trash,
    /// On the list, however old it gets.
    Keep(bool),
}

/// The ids of each kind among these.
fn apart(rows: &[&Card]) -> Vec<(Side, Vec<u64>)> {
    Side::ALL.into_iter().map(|s| (s, rows.iter().filter(|r| r.side == s).map(|r| r.id).collect::<Vec<_>>())).filter(|x| !x.1.is_empty()).collect()
}

impl App {
    pub(super) fn keeper(&self, side: Side) -> &dyn Keeper {
        match side {
            Side::Videos => &self.vids,
            Side::Torrents => &self.torrents,
            Side::Files => &self.files,
            Side::Mega => &self.eng,
        }
    }

    pub(super) fn set_paused(&self, side: Side, on: bool) {
        self.eng.set(|s| match side {
            Side::Files => s.downloads_paused = on,
            Side::Videos => s.videos_paused = on,
            Side::Mega => s.paused = on,
            Side::Torrents => s.torrents_paused = on,
        });
    }

    /// Whether these can be started, and paused.
    pub(super) fn can(all: &[Cards; 4], rows: &[&Card]) -> (bool, bool) {
        let held = |r: &Card| all[r.side as usize].paused;
        (
            rows.iter().any(|r| r.is(Status::Paused) || r.is(Status::Failed) || r.is(Status::Queued) && held(r)),
            rows.iter().any(|r| r.is(Status::Active) || (r.is(Status::Queued) || r.is(Status::Checking) && r.side == Side::Torrents) && !held(r)),
        )
    }

    /// Starts these, and only these: if everything was paused, the rest stays
    /// so.
    pub(super) fn start(&self, all: &[Cards; 4], rows: &[&Card]) {
        for (side, ids) in apart(rows) {
            self.release(&all[side as usize], &ids);
            self.keeper(side).resume(&ids);
        }
    }

    fn release(&self, c: &Cards, but: &[u64]) {
        if c.paused {
            let others: Vec<u64> = c.rows.iter().filter(|r| r.is(Status::Queued) && !but.contains(&r.id)).map(|r| r.id).collect();
            self.keeper(c.side).pause(&others);
            self.set_paused(c.side, false);
        }
    }

    /// Something new of this kind is about to be added, which should start
    /// even if everything was paused.
    pub(super) fn wake(&self, side: Side) {
        let v = &mut self.view();
        if let Some(c) = self.lists(v).iter().find(|c| c.side == side) {
            self.release(c, &[]);
        }
    }

    /// Where a download is, or will be.
    fn where_it_is(&self, r: &Card) -> Option<PathBuf> {
        if r.side == Side::Torrents { self.torrents.target(r.id) } else { r.target.clone() }
    }

    fn open_folder(&self, rows: &[&Card]) {
        // Before a download is done, a file of its name would be another one.
        let files: Option<Vec<PathBuf>> = rows.iter().map(|r| self.where_it_is(r).filter(|_| r.is(Status::Done))).collect();
        if files.is_some_and(show_files) {
            return;
        }
        let mut at: Option<PathBuf> = None;
        for r in rows {
            let here = match self.where_it_is(r) {
                // A torrent's own folder is what's meant.
                Some(t) if r.side == Side::Torrents && t.is_dir() => t,
                Some(t) if r.side == Side::Torrents => t.parent().filter(|d| d.is_dir()).unwrap_or(&r.dest).into(),
                _ => r.place().to_path_buf(),
            };
            match &mut at {
                Some(c) => while !here.starts_with(&*c) && c.pop() {},
                None => at = Some(here),
            }
        }
        if let Some(d) = at {
            // One that hasn't been made yet has a folder around it.
            open_path(d.ancestors().find(|d| d.exists()).unwrap_or(&d));
        }
    }

    pub(super) fn act(&mut self, ctx: &egui::Context, all: &[Cards; 4], rows: &[&Card], act: Do) {
        let Some(first) = rows.first() else { return };
        let each = apart(rows);
        // For what only one kind can do.
        let ids: Vec<u64> = rows.iter().map(|r| r.id).collect();
        match act {
            Do::Open if first.gone => self.eng.notify(format!("{} isn't in its folder any more. It was moved, renamed or deleted.", first.name)),
            Do::Open => self.where_it_is(first).iter().for_each(|t| open_path(t)),
            Do::Folder => self.open_folder(rows),
            Do::Extract => match rows {
                [r] if matches!(r.unpack, Some(State::Password(_))) => self.prompt = Some(torrents::Prompt::password(r.list(), r.id, &r.name)),
                _ => rows.iter().filter(|r| r.can_extract()).for_each(|r| self.unpacker.add(r.list(), r.id, None)),
            },
            Do::Convert => {
                let files: Vec<PathBuf> = rows.iter().filter_map(|r| self.where_it_is(r)).collect();
                self.convert(&files);
            }
            Do::StopExtracting => rows.iter().for_each(|r| self.unpacker.cancel(r.list(), r.id)),
            Do::Play => if let Err(e) = self.torrents.play(first.id, None) {
                self.eng.notify(e);
            },
            Do::Share(on) => self.torrents.share(&ids, on),
            Do::KeepSharing(on) => self.torrents.set_share(&ids, on.then_some(crate::engine::store::Share::Forever)),
            Do::InOrder(on) => self.torrents.set_sequential(&ids, on),
            Do::Recheck => self.torrents.recheck(&ids),
            Do::Announce => self.torrents.announce(&ids),
            Do::Track => self.prompt = Some(torrents::Prompt::trackers(ids, &first.name)),
            Do::Rename => self.prompt = Some(torrents::Prompt::rename(first.id, &self.where_it_is(first).and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or(first.name.clone()))),
            Do::Move => {
                self.panel.moving = ids;
                self.choose_folder(ctx, &first.dest, Folder::Move);
            }
            Do::Trash => {
                let trash = self.rubbish(rows);
                if rows.len() == 1 {
                    self.trash(trash);
                } else {
                    let name = rows[0].set.as_ref().filter(|s| rows.iter().all(|r| r.side == first.side && r.set.as_ref().is_some_and(|x| x.0 == s.0))).map(|s| format!("{}, {} {}", s.1, thousands(rows.len()), things(first.side)));
                    let name = name.unwrap_or_else(|| format!("{} {}", thousands(rows.len()), if each.len() == 1 { things(first.side) } else { "downloads" }));
                    self.removing = Some(Removal { gone: each, question: if cfg!(windows) { "Move these to the Recycle Bin?" } else { "Move these to the trash?" }, name, lost: 0, kept: 0, anew: false, files: None, trash });
                }
            }
            Do::Keep(on) => {
                let tags: Vec<String> = rows.iter().map(|r| r.tag()).collect();
                self.eng.set(|s| if on { s.kept.extend(tags) } else { s.kept.retain(|k| !tags.contains(k)) });
            }
            Do::Pause => each.iter().for_each(|(s, ids)| self.keeper(*s).pause(ids)),
            Do::Resume => self.start(all, rows),
            Do::Now => {
                let waits: Vec<&Card> = rows.iter().filter(|r| r.is(Status::Queued)).copied().collect();
                // Those that would try again later do so at once. The others
                // only start before their turn with high priority.
                let (again, turn): (Vec<&Card>, Vec<&Card>) = waits.into_iter().partition(|r| r.again.is_some());
                for (s, ids) in apart(&again) {
                    self.keeper(s).pause(&ids);
                    self.keeper(s).resume(&ids);
                }
                apart(&turn).iter().for_each(|(s, ids)| self.keeper(*s).set_high(ids, true));
            }
            Do::High(on) => each.iter().for_each(|(s, ids)| self.keeper(*s).set_high(ids, on)),
            Do::Next => each.iter().for_each(|(s, ids)| self.keeper(*s).move_to_top(ids)),
            Do::Restart => {
                let (name, lost) = (if rows.len() == 1 { first.name.clone() } else { format!("{} files", rows.len()) }, rows.iter().map(|r| r.done).sum());
                self.removing = Some(Removal { gone: each, question: "Start over?", name, lost, kept: 0, anew: true, files: None, trash: vec![] });
            }
            Do::Relink => self.relink = Some(relink::Relink::new(first.side, first.id, &first.name)),
            Do::Firefox => {
                let links: Vec<String> = rows.iter().map(|r| r.url.clone()).collect();
                if self.to_firefox(&links) {
                    each.iter().for_each(|(s, ids)| self.keeper(*s).pause(ids));
                    self.ask_remove(rows);
                }
            }
            Do::CopyLink => ctx.copy_text(rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>().join("\n")),
            Do::CopyName => ctx.copy_text(rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join("\n")),
            Do::Remove => self.ask_remove(rows),
        }
    }

    /// Takes these off the list, after a question if that loses anything.
    fn ask_remove(&mut self, rows: &[&Card]) {
        let gone = apart(rows);
        let left: Vec<&&Card> = rows.iter().filter(|r| !r.is(Status::Done)).collect();
        // What was there before a torrent came isn't its to delete.
        let whole = left.len() == rows.len() && !rows.iter().any(|r| r.torrent.as_ref().is_some_and(|t| t.j.found));
        let files = left.iter().any(|r| r.side == Side::Torrents && r.done > 0).then_some(whole);
        let lost: u64 = left.iter().filter(|r| r.side != Side::Torrents).map(|r| r.done).sum();
        if files.is_none() && lost <= 20 << 20 && left.len() < 2 {
            gone.iter().for_each(|(s, ids)| self.keeper(*s).remove(ids));
            return;
        }
        let set = rows[0].set.as_ref().filter(|s| rows.iter().all(|r| r.side == rows[0].side && r.set.as_ref().is_some_and(|x| x.0 == s.0)));
        let name = match set {
            _ if rows.len() == 1 => rows[0].name.clone(),
            Some(s) => s.1.clone(),
            None if gone.len() == 1 => format!("{} {}", rows.len(), things(rows[0].side)),
            None => format!("{} downloads", rows.len()),
        };
        let question = if rows.len() == 1 || set.is_some() { "Remove this download?" } else { "Remove these downloads?" };
        self.removing = Some(Removal { gone, question, name, lost, kept: rows.len() - left.len(), anew: false, files, trash: vec![] });
    }
}

/// What can be done with these, in the menu's order.
pub(super) fn doable(all: &[Cards; 4], rows: &[&Card]) -> Vec<(&'static str, Do, Mark<'static>)> {
    if rows.is_empty() {
        return vec![];
    }
    let every = |f: &dyn Fn(&Card) -> bool| rows.iter().all(|r| f(r));
    let some = |f: &dyn Fn(&Card) -> bool| rows.iter().any(|r| f(r));
    let one = rows.len() == 1;
    let (start, pause) = App::can(all, rows);
    let all_done = every(&|r| r.is(Status::Done));
    let coming: Vec<_> = rows.iter().filter(|r| r.open() && !r.is(Status::Checking)).collect();
    let high = coming.iter().all(|r| r.high);
    let torrent = every(&|r| r.side == Side::Torrents);
    let video = rows[0].side == Side::Videos;
    let whole = every(&|r| !r.extracted);
    let shares = some(&|r| r.shares());
    let gone = every(&|r| r.gone);
    let kept = rows[0].kept.map(|_| every(&|r| r.kept == Some(true)));
    let forever = |t: &torrent::Row| t.j.share == Some(crate::engine::store::Share::Forever);
    let all_t = |f: &dyn Fn(&torrent::Row) -> bool| every(&|r| r.torrent.as_ref().is_some_and(|t| f(t)));
    let failed = every(&|r| r.is(Status::Failed));
    let links = every(&|r| !r.url.is_empty());
    [
        (some(&|r| r.extracting().is_some()), "Stop extracting", Do::StopExtracting, Mark::None),
        (some(&|r| r.can_extract()), "Extract", Do::Extract, Mark::None),
        (all_done && !gone && whole && every(&|r| r.side == Side::Videos && r.video.as_ref().is_some_and(|v| v.quality != video::ytdlp::Quality::Subs) || super::convert::converts(&r.name)), "Convert…", Do::Convert, Mark::None),
        (one && torrent && whole && !gone && all_t(&|t| t.film), if all_done { "Play" } else { "Play while it downloads" }, Do::Play, Mark::None),
        (one && all_done && !gone, if video { "Play" } else { "Open" }, Do::Open, Mark::None),
        (true, "Open folder", Do::Folder, Mark::None),
        (start, if failed { "Try again" } else { "Start" }, Do::Resume, Mark::None),
        (pause, "Pause", Do::Pause, Mark::None),
        (!coming.is_empty(), if high { "Normal priority" } else { "High priority" }, Do::High(!high), Mark::None),
        (some(&|r| r.is(Status::Queued) || r.is(Status::Paused)), "Download next", Do::Next, Mark::None),
        (torrent && all_done && whole, if shares { "Stop sharing" } else { "Share with others" }, Do::Share(!shares), Mark::None),
        (torrent && whole, "Never stop sharing", Do::KeepSharing(!all_t(&forever)), if all_t(&forever) { Mark::Tick } else { Mark::None }),
        (torrent && !all_done, "Download in order", Do::InOrder(!all_t(&|t| t.j.sequential)), if all_t(&|t| t.j.sequential) { Mark::Tick } else { Mark::None }),
        (torrent && (some(&|r| r.is(Status::Active)) || shares), "Look for more peers", Do::Announce, Mark::None),
        (torrent && whole, "Add trackers…", Do::Track, Mark::None),
        (torrent && whole && all_t(&|t| t.j.known), "Check the files", Do::Recheck, Mark::None),
        (torrent && whole, "Move to…", Do::Move, Mark::None),
        (torrent && whole && one && all_t(&|t| t.j.placed), "Rename…", Do::Rename, Mark::None),
        (one && !torrent && !all_done && !rows[0].is(Status::Checking), "Change link…", Do::Relink, Mark::None),
        (!all_done && every(&|r| r.caught), super::dpicker::IN_FIREFOX, Do::Firefox, Mark::None),
        (every(&|r| r.side == Side::Files && r.is(Status::Failed) && r.done > 0), "Start over", Do::Restart, Mark::None),
        (links, if one { "Copy link" } else { "Copy links" }, Do::CopyLink, Mark::None),
        (!links, if one { "Copy name" } else { "Copy names" }, Do::CopyName, Mark::None),
        (all_done && kept.is_some(), "Keep on the list", Do::Keep(kept != Some(true)), if kept == Some(true) { Mark::Tick } else { Mark::None }),
        (true, if all_done { "Take off the list" } else { "Remove" }, Do::Remove, Mark::Key("Del")),
        (all_done && some(&|r| !r.gone), crate::sys::TO_TRASH, Do::Trash, Mark::None),
    ].into_iter().filter(|x| x.0).map(|x| (x.1, x.2, x.3)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_does_what_fits() {
        use Status::*;
        let of = |paused, side, all: &[Status]| {
            let c: Vec<Card> = all.iter().map(|s| Card { side, status: Some(*s), ..Default::default() }).collect();
            Turn::of(paused, &c.iter().collect::<Vec<_>>())
        };
        for (paused, side, all, to) in [
            (false, Side::Files, &[Active][..], Some(Turn::Pause)),
            (false, Side::Files, &[Queued], Some(Turn::Now)),
            (true, Side::Files, &[Queued], Some(Turn::Start)),
            (false, Side::Files, &[Paused], Some(Turn::Start)),
            (false, Side::Files, &[Failed], Some(Turn::Again)),
            (false, Side::Files, &[Done], None),
            // Putting a file together can't be paused, checking a torrent can.
            (false, Side::Videos, &[Checking], None),
            (false, Side::Torrents, &[Checking], Some(Turn::Pause)),
            // Folders.
            (false, Side::Mega, &[Done, Queued, Active, Failed], Some(Turn::Pause)),
            (false, Side::Mega, &[Done, Failed], Some(Turn::Again)),
            (false, Side::Files, &[Checking, Queued], Some(Turn::Now)),
            (false, Side::Mega, &[Paused, Failed], Some(Turn::Start)),
        ] {
            assert_eq!(of(paused, side, all), to, "{paused} {side:?} {all:?}");
        }
    }

    #[test]
    fn the_speed_stays_between_two_files() {
        let card = |status, speed| Card { side: Side::Mega, status: Some(status), speed, ..Default::default() };
        let all = |rows| Cards { side: Side::Mega, rows, speed: 900.0, average: 800.0, history: vec![], paused: false, up: 0.0 };
        let of = |c: &Cards| c.speed_of(&c.rows.iter().collect::<Vec<_>>());
        // One is done, and the next has only just begun.
        let c = all(vec![card(Status::Done, 0.0), card(Status::Active, 0.0), card(Status::Queued, 0.0)]);
        assert_eq!((of(&c), c.speed_of(&[&c.rows[0]])), (900.0, 0.0));
        let c = all(vec![card(Status::Active, 1.0), card(Status::Active, 2.0)]);
        assert_eq!((of(&c), c.speed_of(&[&c.rows[0]])), (900.0, 300.0));
        assert_eq!(of(&all(vec![card(Status::Done, 0.0)])), 0.0);
    }
}
