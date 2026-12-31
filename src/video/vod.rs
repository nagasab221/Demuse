//! Recordings of live streams (Twitch, Kick), made fit for editing.
//!
//! As they come, their clock starts at about a minute, the time when a
//! streamer was cut off is a hole in both picture and sound, and Kick puts an
//! advert in front that's built differently from the rest. Players cope, but
//! editors lay the sound end to end, so everything after a hole is out of
//! sync. Here the holes are taken out of both at once, what's missing from
//! only the sound becomes silence, and the clock starts at zero. Where only
//! the picture is missing, as Kick has it seconds after many a start, the
//! sound goes too: editors lay the pictures end to end as well. The picture
//! is copied as it is.

use super::ytdlp::{self, Tools};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Times are in the clock of MPEG streams.
const SEC: i64 = 90_000;
/// Shorter holes stay: the last picture is held, and the sound is silent.
const HOLE: i64 = SEC / 2;
/// Where the picture starts in what ffmpeg is given, so that sound which
/// starts a little earlier fits before it.
const BASE: i64 = 10 * SEC;
/// An opening that's built differently is an advert if it's no longer.
const ADVERT: i64 = 20 * SEC;
/// What's left over of a stream that was just ending or starting.
const SCRAP: i64 = 2 * SEC;
/// Until the picture runs steadily, a recording hasn't really begun. Only
/// this long, though.
const OPENING: i64 = 5 * SEC;
/// What counts as a hole there. One picture that's late isn't.
const GLITCH: i64 = SEC / 10;

type Span = (i64, i64);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Ts,
    Mp4,
}

/// A stretch of the file with one clock.
#[derive(Default, Debug)]
struct Section {
    from: u64,
    to: u64,
    /// How the streams are laid out in the file.
    layout: Vec<u32>,
    /// What a decoder has to know. Only equals fit into one file.
    config: Vec<u8>,
    hevc: bool,
    /// When there's picture and sound.
    v: Vec<Span>,
    a: Vec<Span>,
    /// Holes: how much goes, for everything after a time.
    cuts: Vec<(i64, i64)>,
    /// Sound that goes, as it has no picture: from when to when it starts.
    mute: Vec<Span>,
    /// Pictures that don't need others, by their time.
    keys: Vec<i64>,
    /// Pictures before this time go.
    skip: Option<i64>,
    /// How long a picture is shown, if that's always the same.
    step: Option<i64>,
    add: i64,
}

/// Holes found in a section.
#[derive(Default, Debug, PartialEq)]
struct Holes {
    /// How long each pause was.
    pauses: Vec<i64>,
    /// How much sound without picture there was.
    blank: i64,
}

impl Section {
    /// A time in this section on the clock of the new file.
    fn at(&self, t: i64) -> i64 {
        t + self.add - self.cuts.iter().take_while(|c| c.0 <= t).map(|c| c.1).sum::<i64>()
    }

    fn first(&self) -> Option<i64> {
        self.v.first().or(self.a.first()).map(|s| s.0)
    }

    /// Whether a picture or a piece of sound that starts then stays.
    fn keeps(&self, picture: bool, t: i64) -> bool {
        if picture { self.skip.is_none_or(|s| t >= s) } else { !self.mute.iter().any(|m| m.0 <= t && t < m.1) }
    }

    /// Leaves out the sound between two times. A piece can be a fifth of a
    /// second, so it goes with where most of it is; ffmpeg evens out the rest.
    fn silence(&mut self, from: i64, to: i64) {
        let mut inside = self.a.iter().filter(|a| (from..to).contains(&((a.0 + a.1) / 2))).map(|a| a.0);
        if let Some(first) = inside.next() {
            let last = inside.next_back().unwrap_or(first);
            self.mute.push((first, last + 1));
        }
    }

    /// Where the picture stops, and where it goes on, if that's more than
    /// `least` later.
    fn blanks(&self, least: i64) -> Vec<Span> {
        let mut end = None::<i64>;
        let mut out = vec![];
        for s in &self.v {
            out.extend(end.filter(|e| s.0 - e > least).map(|e| (e, s.0)));
            end = Some(end.map_or(s.1, |e| e.max(s.1)));
        }
        out
    }

    /// Whether there's sound for most of a time.
    fn heard(&self, (from, to): Span) -> bool {
        self.a.iter().map(|a| (a.1.min(to) - a.0.max(from)).max(0)).sum::<i64>() > (to - from) / 2
    }

    /// Whether so little sound may go for the sake of the picture. If there's
    /// hardly any picture, the sound is what the recording is about.
    fn little(&self, n: i64) -> bool {
        let ends = |v: &[Span]| v.first().map(|f| (f.0, v.iter().map(|s| s.1).max().unwrap_or(f.1)));
        n <= ends(&self.v).map_or(0, |(from, to)| (to - from) / 5)
    }

    /// Finds the holes in the sorted lists, and what has to go because of
    /// them. With `picture`, sound without one goes. With `opening`, this is
    /// what the new file starts with.
    fn mend(&mut self, picture: bool, opening: bool) -> Holes {
        self.v.sort_unstable();
        self.a.sort_unstable();
        if !picture || self.v.is_empty() {
            return Holes { pauses: self.shared(), blank: 0 };
        }
        let mut found = Holes::default();
        if opening {
            let first = self.v[0].0;
            let steady = self.blanks(GLITCH).into_iter().filter(|b| b.1 - first <= OPENING && self.heard(*b)).map(|b| b.1).rfind(|t| self.keys.contains(t));
            if let Some(t) = steady {
                self.skip = Some(t);
                self.v.retain(|x| x.0 >= t);
                self.silence(i64::MIN, t);
                self.a = self.a.iter().copied().filter(|x| self.keeps(false, x.0)).collect();
                found.blank += t - first;
            }
        }
        let blanks = self.blanks(HOLE);
        let silly: i64 = blanks.iter().filter(|b| self.heard(**b)).map(|b| b.1 - b.0).sum();
        if !self.little(silly) {
            found.pauses = self.shared();
            return found;
        }
        for b in blanks {
            let n = b.1 - b.0;
            if self.heard(b) { found.blank += n } else { found.pauses.push(n) }
            self.cuts.push((b.0 + n / 2, n));
            self.silence(b.0, b.1);
        }
        found
    }

    /// Takes out only the holes that picture and sound share. Returns their
    /// lengths.
    fn shared(&mut self) -> Vec<i64> {
        let (mut i, mut k) = (0, 0);
        let (mut end, mut shown) = (None::<i64>, None::<i64>);
        let mut holes = vec![];
        loop {
            let picture = match (self.v.get(i), self.a.get(k)) {
                (Some(v), Some(a)) => v.0 <= a.0,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                _ => break,
            };
            let s = if picture { self.v[i] } else { self.a[k] };
            if let Some(e) = end.filter(|e| s.0 - e > HOLE) {
                // To the frame, if picture and sound stop and go on together.
                let exact = shown.zip(self.v.get(i)).map(|(e, v)| v.0 - e).filter(|n| (n - (s.0 - e)).abs() < SEC / 8);
                let n = exact.unwrap_or(s.0 - e);
                self.cuts.push((e + (s.0 - e) / 2, n));
                holes.push(n);
            }
            end = Some(end.map_or(s.1, |e| e.max(s.1)));
            if picture {
                shown = Some(shown.map_or(s.1, |e| e.max(s.1)));
                i += 1;
            } else {
                k += 1;
            }
        }
        holes
    }
}

/// What will be one file.
#[derive(Debug)]
struct Part {
    sections: Vec<Section>,
    /// How long it will be.
    length: i64,
    /// How long a picture is shown, if that's always the same.
    step: Option<i64>,
}

/// What's in a recording, and what has to be done about it.
#[derive(Debug)]
pub struct Plan {
    kind: Kind,
    parts: Vec<Part>,
    /// Seconds of advert left out of the start.
    pub advert: f64,
    /// Seconds of each pause taken out.
    pub pauses: Vec<f64>,
    /// Seconds taken out where there was sound, but no picture.
    pub blank: f64,
}

impl Plan {
    /// Seconds in the new files, and before what was missing was taken out.
    pub fn length(&self) -> (f64, f64) {
        let n = self.parts.iter().map(|p| p.length).sum::<i64>() as f64 / SEC as f64;
        (n, n + self.advert + self.blank + self.pauses.iter().sum::<f64>())
    }

    /// What was done, for the user.
    pub fn note(&self, picture: bool) -> String {
        let mut s: Vec<String> = picture.then(|| "Sound and picture in sync".into()).into_iter().collect();
        if self.advert > 0.0 {
            s.push(format!("{:.0} s advert left out", self.advert));
        }
        let long = self.pauses.iter().sum::<f64>();
        match self.pauses.len() {
            0 => {}
            1 => s.push(format!("a pause of {} cut", length(long))),
            n => s.push(format!("{n} pauses cut, {} in all", length(long))),
        }
        if self.blank > 0.0 {
            s.push(format!("{} without picture cut", length(self.blank)));
        }
        if self.parts.len() > 1 {
            s.push(format!("{} files, as the stream's format changed", self.parts.len()));
        }
        s.join(" · ")
    }
}

fn length(secs: f64) -> String {
    if secs < 90.0 { format!("{} s", secs.round().max(1.0)) } else { crate::fmt::time(secs as u64) }
}

/// Why it didn't work.
#[derive(Debug)]
pub enum Hitch {
    Cancelled,
    /// ffmpeg isn't there.
    Missing,
    Disk(io::Error),
    /// It isn't what Twitch and Kick usually send.
    Odd(String),
}

impl From<io::Error> for Hitch {
    fn from(e: io::Error) -> Self {
        Hitch::Disk(e)
    }
}

fn odd<T>(why: &str) -> Result<T, Hitch> {
    Err(Hitch::Odd(why.into()))
}

/// Reads the whole recording and works out what to do. `tell` is given how
/// far it is, from 0 to 1. Without `picture`, only the sound is wanted.
pub fn plan(file: &Path, picture: bool, cancel: &AtomicBool, tell: &dyn Fn(f64)) -> Result<Plan, Hitch> {
    let mut f = File::open(file)?;
    let size = f.metadata()?.len();
    let mut head = [0; 189];
    let n = f.read(&mut head)?;
    f.rewind()?;
    let (kind, sections) = if n > 188 && head[0] == 0x47 && head[188] == 0x47 {
        (Kind::Ts, ts::read(f, size, cancel, tell)?)
    } else if &head[4..8] == b"ftyp" {
        (Kind::Mp4, mp4::read(f, size, cancel, tell)?)
    } else {
        return odd("an unknown kind of file");
    };
    // In MP4, one piece of sound may be there for a hole and what's around it,
    // so it can't go alone.
    let (parts, advert, holes) = arrange(sections, picture && kind == Kind::Ts);
    if parts.is_empty() {
        return odd("no picture or sound in it");
    }
    let secs = |n: i64| n as f64 / SEC as f64;
    Ok(Plan { kind, parts, advert: secs(advert), pauses: holes.pauses.into_iter().map(secs).collect(), blank: secs(holes.blank) })
}

/// Puts the sections after one another, without the holes. With `picture`,
/// those in the picture alone count too.
fn arrange(sections: Vec<Section>, picture: bool) -> (Vec<Part>, i64, Holes) {
    let mut parts: Vec<(Part, Holes)> = vec![];
    // Where the picture, and everything, ends so far.
    let (mut shown, mut end) = (BASE, BASE);
    for mut s in sections {
        let same = parts.last().and_then(|p| p.0.sections.last()).is_some_and(|l| l.config == s.config && l.hevc == s.hevc && l.v.is_empty() == s.v.is_empty());
        let mut holes = s.mend(picture, !same);
        let Some(first) = s.first() else { continue };
        if !same {
            (shown, end) = (BASE, BASE);
            parts.push((Part { sections: vec![], length: 0, step: s.step }, Holes::default()));
        }
        let (p, all) = parts.last_mut().expect("there is one");
        let mut early = first - s.a.first().map_or(first, |a| a.0.min(first));
        if picture && !s.v.is_empty() {
            // Sound that goes on after the last picture, or is there before
            // the first one, would keep the pictures apart.
            if let Some(l) = p.sections.last_mut().filter(|l| end - shown > HOLE && l.little(end - shown)) {
                let stop = l.v.iter().map(|x| x.1).max().unwrap_or(0);
                l.silence(stop, i64::MAX);
                holes.blank += end - shown;
                end = shown;
            }
            if same && early > HOLE && s.little(early) {
                s.silence(i64::MIN, first);
                holes.blank += early;
                early = 0;
            }
        }
        s.add = if !same || (end - shown + early).abs() < SEC / 8 { shown } else { end + early } - first;
        // In order of time, the last one may not be the one that ends last.
        let last = |v: &[Span]| v.iter().rev().take(200).map(|x| x.1).max();
        shown = last(&s.v).or(last(&s.a)).map_or(shown, |t| s.at(t));
        end = shown.max(last(&s.a).map_or(shown, |t| s.at(t)));
        p.length = shown - BASE;
        p.step = p.step.filter(|n| Some(*n) == s.step);
        p.sections.push(s);
        all.pauses.extend(holes.pauses);
        all.blank += holes.blank;
    }
    let mut advert = 0;
    if parts.len() > 1 && parts[0].0.length <= ADVERT && parts[0].0.sections[0].layout != parts[1].0.sections[0].layout {
        advert = parts.remove(0).0.length;
    }
    if parts.iter().any(|p| p.0.length >= SCRAP) {
        parts.retain(|p| p.0.length >= SCRAP);
    }
    let mut holes = Holes::default();
    let parts = parts.into_iter().map(|(p, h)| {
        holes.pauses.extend(h.pauses);
        holes.blank += h.blank;
        p
    }).collect();
    (parts, advert, holes)
}

/// What the new files are to be.
pub struct Make<'a> {
    /// `None` for picture and sound, or else the ending of a sound file.
    pub sound: Option<&'a str>,
    pub title: &'a str,
    pub by: &'a str,
    pub url: &'a str,
}

/// How far the new files are from what they should be, in seconds: next to
/// nothing.
#[derive(Clone, Copy, Default, Debug)]
pub struct Off {
    /// By how much sound or picture miss their length.
    pub length: f64,
    /// How much shorter the pictures are, laid end to end as in an editor.
    pub lack: f64,
}

/// Writes the new files into `dir`. Returns them, and how far off they are.
pub fn make(t: &Tools, file: &Path, plan: &Plan, m: &Make, dir: &Path, cancel: &AtomicBool, tell: &dyn Fn(f64)) -> Result<(Vec<PathBuf>, Off), Hitch> {
    let (mut files, mut off) = (vec![], Off::default());
    let all: u64 = plan.parts.iter().flat_map(|p| &p.sections).map(|s| s.to - s.from).sum::<u64>().max(1);
    let mut before = 0;
    for (n, part) in plan.parts.iter().enumerate() {
        let out = dir.join(format!("synced-{}.{}", n + 1, m.sound.unwrap_or("mp4")));
        let mut c = command(t, plan.kind, part, m, &out);
        c.stdin(Stdio::piped());
        let mut child = ytdlp::start(&mut c).map_err(|_| Hitch::Missing)?;
        let mut err = child.stderr.take().expect("piped");
        let err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        });
        let fed = {
            let mut w = BufWriter::with_capacity(1 << 20, child.stdin.take().expect("piped"));
            let mut done = |b: u64| tell((before + b) as f64 / all as f64);
            let r = match plan.kind {
                Kind::Ts => ts::write(File::open(file)?, part, &mut w, cancel, &mut done),
                Kind::Mp4 => mp4::write(File::open(file)?, part, &mut w, cancel, &mut done),
            };
            r.and_then(|_| w.flush().map_err(Hitch::Disk))
        };
        let status = ytdlp::wait(&mut child, cancel, None);
        let err = err.join().unwrap_or_default();
        if cancel.load(Ordering::Relaxed) {
            return Err(Hitch::Cancelled);
        }
        if !matches!(status, Ok(Some(s)) if s.success()) {
            if err.contains("No space left") {
                return Err(Hitch::Disk(io::ErrorKind::StorageFull.into()));
            }
            return odd(err.lines().last().unwrap_or("ffmpeg stopped without saying why"));
        }
        // ffmpeg may stop reading early without that being a failure.
        match fed {
            Err(Hitch::Disk(e)) if e.kind() == io::ErrorKind::BrokenPipe => {}
            r => r?,
        }
        let o = differ(t, &out, part, m.sound.is_some(), cancel);
        off = Off { length: off.length.max(o.length), lack: off.lack.max(o.lack) };
        before += part.sections.iter().map(|s| s.to - s.from).sum::<u64>();
        files.push(out);
    }
    Ok((files, off))
}

fn command(t: &Tools, kind: Kind, part: &Part, m: &Make, out: &Path) -> Command {
    let has = |f: fn(&Section) -> bool| part.sections.iter().any(f);
    let mut c = Command::new(&t.ffmpeg);
    let secs = BASE / SEC;
    c.args(["-hide_banner", "-nostats", "-v", "error", "-y", "-copyts", "-probesize", "30M", "-analyzeduration", "20M"]);
    c.args(["-f", if kind == Kind::Ts { "mpegts" } else { "mp4" }, "-i", "pipe:0", "-map_metadata", "-1"]);
    if has(|s| !s.v.is_empty()) && m.sound.is_none() {
        c.args(["-map", "0:v:0", "-c:v", "copy", "-video_track_timescale", "90000"]);
        if has(|s| s.hevc) {
            c.args(["-tag:v", "hvc1"]);
        }
    }
    if has(|s| !s.a.is_empty()) {
        // Fills what's missing with silence, and nudges nothing else.
        c.args(["-map", "0:a:0", "-af", &format!("aresample=48000:async=1:min_hard_comp=0.02:first_pts={}", secs * 48_000)]);
        match m.sound {
            Some("mp3") => c.args(["-c:a", "libmp3lame", "-q:a", "0"]),
            Some("opus") => c.args(["-c:a", "libopus", "-b:a", "192k"]),
            Some("flac") => c.args(["-c:a", "flac"]),
            _ => c.args(["-c:a", "aac", "-b:a", "256k"]),
        };
    }
    for (k, v) in [("title", m.title), ("artist", m.by), ("comment", m.url)] {
        if !v.is_empty() {
            c.args(["-metadata", &format!("{k}={v}")]);
        }
    }
    c.args(["-output_ts_offset", &format!("-{secs}"), "-max_muxing_queue_size", "4096"]).arg(out);
    c
}

/// How far picture and sound are from what `part` says.
fn differ(t: &Tools, file: &Path, part: &Part, only_sound: bool, cancel: &AtomicBool) -> Off {
    let length = part.length as f64 / SEC as f64;
    let mut c = Command::new(&t.ffprobe);
    c.args(["-v", "error", "-show_entries", "stream=codec_type,sample_rate,nb_frames,duration", "-of", "json"]).arg(file);
    let Some(text) = ytdlp::ask(&mut c, cancel) else { return Off::default() };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let of = |kind: &str| v["streams"].as_array().into_iter().flatten().find(|s| s["codec_type"] == kind);
    let num = |s: &serde_json::Value, k: &str| s[k].as_str().and_then(|n| n.parse::<f64>().ok());
    let sound = of("audio").and_then(|a| match num(a, "nb_frames") {
        Some(n) => Some(n * 1024.0 / num(a, "sample_rate")?),
        None => num(a, "duration"),
    });
    let picture = of("video").and_then(|v| num(v, "duration")).filter(|_| !only_sound);
    // The length alone doesn't tell: a picture that's held counts in full.
    let laid = of("video").and_then(|v| num(v, "nb_frames")).zip(part.step).map(|(n, step)| n * step as f64 / SEC as f64);
    let lack = picture.zip(laid).map_or(0.0, |(p, l)| (p - l).max(0.0));
    Off { length: [sound, picture].into_iter().flatten().map(|n| (n - length).abs()).fold(0.0, f64::max), lack }
}

/// MPEG transport streams, as Kick and Twitch mostly send them.
mod ts {
    use super::*;

    const LEN: usize = 188;
    const ALL: i64 = 1 << 33;
    type Packet = [u8; LEN];
    const PMT: u16 = 4096;
    const PICTURE: u16 = 256;
    const SOUND: u16 = 257;

    struct Packets {
        r: BufReader<File>,
        pos: u64,
    }

    impl Packets {
        fn new(f: File, from: u64) -> io::Result<Packets> {
            let mut r = BufReader::with_capacity(1 << 21, f);
            r.seek(SeekFrom::Start(from))?;
            Ok(Packets { r, pos: from })
        }

        /// The next packet and where it is. Skips anything damaged.
        fn next(&mut self) -> io::Result<Option<(u64, Packet)>> {
            let mut p = [0; LEN];
            let mut have = 0;
            loop {
                match self.r.read_exact(&mut p[have..]) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                    Err(e) => return Err(e),
                }
                self.pos += (LEN - have) as u64;
                if p[0] == 0x47 {
                    return Ok(Some((self.pos - LEN as u64, p)));
                }
                let skip = p.iter().position(|b| *b == 0x47).unwrap_or(LEN);
                p.copy_within(skip.., 0);
                have = LEN - skip;
            }
        }
    }

    fn pid(p: &Packet) -> u16 {
        (p[1] as u16 & 31) << 8 | p[2] as u16
    }

    fn starts(p: &Packet) -> bool {
        p[1] & 0x40 != 0
    }

    fn payload(p: &Packet) -> &[u8] {
        let from = match p[3] >> 4 & 3 {
            1 => 4,
            3 => 5 + p[4] as usize,
            _ => LEN,
        };
        p.get(from..).unwrap_or(&[])
    }

    /// The streams a program has: picture and sound, as (pid, type).
    #[derive(Clone, Copy, PartialEq, Default, Debug)]
    struct Program {
        v: Option<(u16, u8)>,
        a: Option<(u16, u8)>,
    }

    impl Program {
        fn key(&self) -> Vec<u32> {
            [self.v, self.a].iter().map(|s| s.map_or(0, |s| (s.0 as u32) << 8 | s.1 as u32)).collect()
        }
    }

    /// The table in a packet, after its pointer.
    fn table(p: &Packet) -> &[u8] {
        let b = payload(p);
        b.first().and_then(|n| b.get(1 + *n as usize..)).unwrap_or(&[])
    }

    fn first_program(b: &[u8]) -> Option<u16> {
        let n = (*b.get(1)? as usize & 15) << 8 | *b.get(2)? as usize;
        b.get(8..(3 + n).checked_sub(4)?)?.chunks_exact(4).find(|e| e[..2] != [0, 0]).map(|e| (e[2] as u16 & 31) << 8 | e[3] as u16)
    }

    fn program(b: &[u8]) -> Option<Program> {
        let n = (*b.get(1)? as usize & 15) << 8 | *b.get(2)? as usize;
        let end = (3 + n).checked_sub(4)?;
        let mut i = 12 + ((*b.get(10)? as usize & 15) << 8 | *b.get(11)? as usize);
        let mut out = Program::default();
        while i + 5 <= end {
            let e = b.get(i..i + 5)?;
            let id = (e[1] as u16 & 31) << 8 | e[2] as u16;
            match e[0] {
                0x1b | 0x24 => out.v = out.v.or(Some((id, e[0]))),
                0x03 | 0x04 | 0x0f | 0x11 | 0x81 => out.a = out.a.or(Some((id, e[0]))),
                _ => {}
            }
            i += 5 + ((e[3] as usize & 15) << 8 | e[4] as usize);
        }
        (out != Program::default()).then_some(out)
    }

    /// Where a frame's times are in its first packet: PTS and DTS, and where
    /// its data starts.
    struct Times {
        /// Marked as having no time. Where Twitch muted something, it cuts
        /// some frames in two, and the second half is like that.
        rest: bool,
        pts: Option<usize>,
        dts: Option<usize>,
        data: usize,
    }

    fn times(p: &Packet) -> Option<Times> {
        let b = payload(p);
        let from = LEN - b.len();
        if b.len() < 9 || b[..3] != [0, 0, 1] {
            return None;
        }
        let fits = |at: usize| (at + 5 <= LEN).then_some(at);
        let pts = if b[7] & 0x80 != 0 { fits(from + 9) } else { None };
        let dts = if b[7] & 0xC0 == 0xC0 { fits(from + 14) } else { None };
        let rest = pts.is_some_and(|at| get(p, at) == ALL - 1);
        let pts = pts.filter(|_| !rest);
        Some(Times { rest, pts, dts, data: (from + 9 + b[8] as usize).min(LEN) })
    }

    fn get(p: &Packet, at: usize) -> i64 {
        let b = |i: usize| p[at + i] as i64;
        (b(0) >> 1 & 7) << 30 | b(1) << 22 | (b(2) >> 1) << 15 | b(3) << 7 | b(4) >> 1
    }

    fn put(p: &mut Packet, at: usize, t: i64) {
        let t = t.rem_euclid(ALL);
        p[at] = p[at] & 0xF1 | ((t >> 30 & 7) << 1) as u8;
        p[at + 1] = (t >> 22) as u8;
        p[at + 2] = ((t >> 15 & 127) << 1) as u8 | 1;
        p[at + 3] = (t >> 7) as u8;
        p[at + 4] = ((t & 127) << 1) as u8 | 1;
    }

    /// A time near `last`; the clock starts over every 26 hours.
    fn near(raw: i64, last: Option<i64>) -> i64 {
        let Some(l) = last else { return raw };
        let d = (raw - l).rem_euclid(ALL);
        l + if d > ALL / 2 { d - ALL } else { d }
    }

    /// The units in a piece of video: type, and the unit itself. The last one
    /// may be cut off, so it's marked.
    fn units(b: &[u8], hevc: bool) -> Vec<(u8, &[u8], bool)> {
        let at: Vec<usize> = (0..b.len().saturating_sub(3)).filter(|i| b[*i..*i + 3] == [0, 0, 1]).map(|i| i + 3).collect();
        at.iter().enumerate().map(|(n, s)| {
            let end = at.get(n + 1).map_or(b.len(), |e| e - 3);
            (if hevc { b[*s] >> 1 & 63 } else { b[*s] & 31 }, &b[*s..end], n + 1 < at.len())
        }).collect()
    }

    /// What a decoder is told at the start of each piece.
    fn config(head: &[u8], hevc: bool) -> Option<Vec<u8>> {
        let wanted = |t: u8| if hevc { (32..35).contains(&t) } else { matches!(t, 7 | 8) };
        let all = units(head, hevc);
        // Without one that isn't here completely, there's nothing to compare.
        if all.iter().any(|u| wanted(u.0) && !u.2) {
            return None;
        }
        let c: Vec<u8> = all.iter().filter(|u| wanted(u.0)).flat_map(|u| {
            let end = u.1.iter().rposition(|b| *b != 0).map_or(0, |n| n + 1);
            u.1[..end].iter().copied()
        }).collect();
        (!c.is_empty()).then_some(c)
    }

    /// How long the AAC frames in a piece of sound last.
    fn lasts(b: &[u8]) -> i64 {
        const RATES: [i64; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];
        let (mut i, mut t) = (0, 0);
        while let Some(h) = b.get(i..i + 6).filter(|h| h[0] == 0xFF && h[1] & 0xF6 == 0xF0) {
            let Some(rate) = RATES.get((h[2] >> 2 & 15) as usize) else { break };
            t += 1024 * SEC / rate;
            i += ((h[3] as usize & 3) << 11 | (h[4] as usize) << 3 | h[5] as usize >> 5).max(7);
        }
        t
    }

    #[derive(Default)]
    struct Reading {
        done: Vec<Section>,
        now: Section,
        /// The current piece of sound.
        heard: Vec<u8>,
        /// The last table of contents: a new section can only start at one.
        mark: (u64, usize, usize),
        last: Option<i64>,
        last_v: Option<i64>,
        last_a: Option<i64>,
    }

    impl Reading {
        /// Notes how long the last piece of sound was.
        fn measure(&mut self) {
            let n = lasts(&std::mem::take(&mut self.heard));
            if let Some(a) = self.now.a.last_mut().filter(|a| a.1 == a.0) {
                a.1 += n;
            }
        }

        /// Starts a new section at the last mark.
        fn split(&mut self) {
            let (at, v, a) = self.mark;
            let old = &mut self.now;
            if at <= old.from {
                return;
            }
            let mut new = Section { from: at, layout: old.layout.clone(), config: old.config.clone(), hevc: old.hevc, v: old.v.split_off(v.min(old.v.len())), a: old.a.split_off(a.min(old.a.len())), ..Default::default() };
            new.keys = old.keys.iter().copied().filter(|k| new.v.iter().any(|v| v.0 == *k)).collect();
            old.to = at;
            self.done.push(std::mem::replace(&mut self.now, new));
            (self.last_v, self.last_a, self.mark) = (None, None, (at, 0, 0));
        }
    }

    pub fn read(f: File, size: u64, cancel: &AtomicBool, tell: &dyn Fn(f64)) -> Result<Vec<Section>, Hitch> {
        let mut r = Reading::default();
        let mut packets = Packets::new(f, 0)?;
        let (mut table_at, mut now) = (None, Program::default());
        // The start of the current picture, where the decoder's part is.
        let (mut head, mut open) = (Vec::with_capacity(1024), false);
        let mut n = 0u64;
        while let Some((pos, p)) = packets.next()? {
            n += 1;
            if n % 40_000 == 0 {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Hitch::Cancelled);
                }
                tell(pos as f64 / size as f64);
            }
            let id = pid(&p);
            if id == 0 && starts(&p) {
                r.measure();
                r.mark = (pos, r.now.v.len(), r.now.a.len());
                table_at = first_program(table(&p)).or(table_at);
                continue;
            }
            if Some(id) == table_at && starts(&p) {
                if let Some(new) = program(table(&p)).filter(|n| *n != now) {
                    r.split();
                    (now, open) = (new, false);
                    (r.now.layout, r.now.hevc) = (new.key(), new.v.is_some_and(|v| v.1 == 0x24));
                    r.now.config.clear();
                }
                continue;
            }
            let picture = now.v.is_some_and(|v| v.0 == id);
            if !picture && now.a.is_none_or(|a| a.0 != id) {
                continue;
            }
            let t = if starts(&p) { times(&p) } else { None };
            if !picture {
                if starts(&p) {
                    r.measure();
                }
                r.heard.extend_from_slice(t.as_ref().map_or(payload(&p), |t| &p[t.data..]));
            }
            if let Some(at) = t.as_ref().and_then(|t| t.pts) {
                let pts = near(get(&p, at), r.last);
                let order = t.as_ref().and_then(|t| t.dts).map_or(pts, |d| near(get(&p, d), r.last));
                let before = if picture { r.last_v } else { r.last_a };
                if before.is_some_and(|b| order < b - SEC) {
                    r.split();
                }
                r.last = Some(pts);
                if picture { r.last_v = Some(order) } else { r.last_a = Some(order) }
                if picture { r.now.v.push((pts, pts)) } else { r.now.a.push((pts, pts)) }
                if picture && p[3] & 0x20 != 0 && p[4] > 0 && p[5] & 0x40 != 0 {
                    r.now.keys.push(pts);
                }
            }
            if !picture {
                continue;
            }
            if starts(&p) && t.as_ref().is_none_or(|t| !t.rest) {
                head.clear();
                open = true;
            }
            if open {
                head.extend_from_slice(t.map_or(payload(&p), |t| &p[t.data..]));
                if head.len() >= 900 {
                    open = false;
                    if let Some(c) = config(&head, r.now.hevc).filter(|c| *c != r.now.config) {
                        if !r.now.config.is_empty() {
                            r.split();
                        }
                        r.now.config = c;
                    }
                }
            }
        }
        r.measure();
        r.now.to = packets.pos;
        r.done.push(r.now);
        // Pictures only say when they start; how long they last follows from
        // the distance between them.
        for s in &mut r.done {
            for list in [&mut s.v, &mut s.a] {
                list.sort_unstable();
                let mut gaps: Vec<i64> = list.windows(2).map(|w| w[1].0 - w[0].0).filter(|d| *d > 0).collect();
                let mid = gaps.len() / 2;
                let step = if gaps.is_empty() { SEC / 30 } else { *gaps.select_nth_unstable(mid).1 };
                list.iter_mut().filter(|x| x.1 == x.0).for_each(|x| x.1 += step);
            }
            // Times are rounded, some to a thousandth of a second.
            let gaps: Vec<i64> = s.v.windows(2).map(|w| w[1].0 - w[0].0).filter(|d| *d < GLITCH).collect();
            let long = gaps.iter().sum::<i64>() / gaps.len().max(1) as i64;
            let even = gaps.iter().filter(|d| (**d - long).abs() <= SEC / 500).count();
            s.step = (even > 0 && even >= gaps.len() / 20 * 19).then(|| s.v[0].1 - s.v[0].0);
        }
        Ok(r.done)
    }

    /// Writes a part as one stream with one clock.
    pub fn write(f: File, part: &Part, w: &mut dyn Write, cancel: &AtomicBool, done: &mut dyn FnMut(u64)) -> Result<(), Hitch> {
        let mut count = [0u8; 2];
        let mut f = Some(f);
        let mut before = 0;
        let kinds = part.sections.iter().map(|s| (s.layout[0] as u8, s.layout[1] as u8)).fold((0, 0), |x, y| (x.0.max(y.0), x.1.max(y.1)));
        contents(w, kinds)?;
        for s in &part.sections {
            let file = match f.take() {
                Some(f) => f,
                None => return odd("lost the file"),
            };
            let mut packets = Packets::new(file, s.from)?;
            let (v, a) = ((s.layout[0] >> 8) as u16, (s.layout[1] >> 8) as u16);
            let mut frame: Vec<Packet> = vec![];
            let (mut hearing, mut n) = (false, 0u64);
            let mut last = s.first();
            while let Some((pos, mut p)) = packets.next()?.filter(|p| p.0 < s.to) {
                n += 1;
                if n % 20_000 == 0 {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(Hitch::Cancelled);
                    }
                    done(before + pos - s.from);
                }
                let id = pid(&p);
                let picture = id == v && v != 0;
                if !picture && (id != a || a == 0) {
                    continue;
                }
                let mut first = starts(&p);
                if first {
                    if let Some(t) = times(&p) {
                        if t.rest {
                            first = false;
                            join(&mut p, t.data);
                        }
                        // Both by the same rule: a frame's DTS may lie before
                        // a hole's end.
                        if let Some(at) = t.pts {
                            let pts = near(get(&p, at), last);
                            last = Some(pts);
                            if !s.keeps(picture, pts) {
                                // And all that belongs to it.
                                if picture {
                                    flush(w, &mut frame, s.hevc, &mut count[0])?;
                                } else {
                                    hearing = false;
                                }
                                continue;
                            }
                            let by = s.at(pts) - pts;
                            put(&mut p, at, pts + by);
                            if let Some(at) = t.dts {
                                let dts = near(get(&p, at), last);
                                put(&mut p, at, dts + by);
                            }
                        }
                    }
                }
                // Clocks of its own that no longer fit.
                if p[3] & 0x20 != 0 && p[4] > 0 {
                    p[5] &= 0x40;
                }
                if picture {
                    if first {
                        flush(w, &mut frame, s.hevc, &mut count[0])?;
                    }
                    if first {
                        // Its length may not count what was cut off.
                        let at = LEN - payload(&p).len();
                        if at + 6 <= LEN {
                            p[at + 4..at + 6].fill(0);
                        }
                    }
                    if first || !frame.is_empty() {
                        frame.push(p);
                    }
                } else {
                    hearing |= first;
                    if hearing {
                        send(w, &mut p, SOUND, &mut count[1])?;
                    }
                }
            }
            flush(w, &mut frame, s.hevc, &mut count[0])?;
            before += s.to - s.from;
            f = Some(packets.r.into_inner());
        }
        Ok(())
    }

    /// Makes the start of a frame's second half part of the first one: what
    /// comes before the data at `from` becomes filling.
    fn join(p: &mut Packet, from: usize) {
        p[1] &= !0x40;
        p[3] |= 0x20;
        p[4] = (from - 5) as u8;
        p[5] = 0;
        p[6..from].fill(0xFF);
    }

    fn send(w: &mut dyn Write, p: &mut Packet, id: u16, count: &mut u8) -> io::Result<()> {
        p[1] = p[1] & 0xE0 | (id >> 8) as u8;
        p[2] = id as u8;
        p[3] = p[3] & 0xF0 | *count & 15;
        *count = count.wrapping_add(1);
        w.write_all(p)
    }

    /// Passes a picture on, unless there's none in it.
    fn flush(w: &mut dyn Write, frame: &mut Vec<Packet>, hevc: bool, count: &mut u8) -> io::Result<()> {
        let empty = !frame.is_empty() && frame.len() <= 2 && {
            let data: Vec<u8> = frame.iter().enumerate().flat_map(|(i, p)| match times(p).filter(|_| i == 0) {
                Some(t) => p[t.data..].to_vec(),
                None => payload(p).to_vec(),
            }).collect();
            !units(&data, hevc).iter().any(|u| if hevc { u.0 < 32 } else { (1..=5).contains(&u.0) })
        };
        for p in frame.iter_mut().filter(|_| !empty) {
            send(w, p, PICTURE, count)?;
        }
        frame.clear();
        Ok(())
    }

    /// The tables that say what's in a stream.
    fn contents(w: &mut dyn Write, kinds: (u8, u8)) -> io::Result<()> {
        let mut streams = vec![];
        for (kind, id) in [(kinds.0, PICTURE), (kinds.1, SOUND)] {
            if kind != 0 {
                streams.extend([kind, 0xE0 | (id >> 8) as u8, id as u8, 0xF0, 0]);
            }
        }
        let lead = if kinds.0 != 0 { PICTURE } else { SOUND };
        let mut pmt = vec![0xE0 | (lead >> 8) as u8, lead as u8, 0xF0, 0];
        pmt.extend(streams);
        for (id, kind, body) in [(0u16, 0u8, vec![0, 1, 0xE0 | (PMT >> 8) as u8, PMT as u8]), (PMT, 2, pmt)] {
            let n = body.len() + 9;
            let mut t = vec![kind, 0xB0 | (n >> 8) as u8, n as u8, 0, 1, 0xC1, 0, 0];
            t.extend(body);
            t.extend(crc(&t).to_be_bytes());
            let mut p = [0xFF; LEN];
            p[..5].copy_from_slice(&[0x47, 0x40 | (id >> 8) as u8, id as u8, 0x10, 0]);
            p[5..5 + t.len()].copy_from_slice(&t);
            w.write_all(&p)?;
        }
        Ok(())
    }

    fn crc(b: &[u8]) -> u32 {
        b.iter().fold(!0u32, |c, b| (0..8).fold(c ^ (*b as u32) << 24, |c, _| if c >> 31 == 1 { c << 1 ^ 0x04C1_1DB7 } else { c << 1 }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn times_survive() {
            let mut p = [0; LEN];
            p[9] = 0x21;
            for t in [0, 1, 90_000, (1 << 32) + 12345, ALL - 1] {
                put(&mut p, 9, t);
                assert_eq!((get(&p, 9), p[9] & 0xF1, p[11] & 1, p[13] & 1), (t, 0x21, 1, 1));
            }
            assert_eq!(near(5, Some(ALL - 5)), ALL + 5, "the clock started over");
            assert_eq!(near(ALL - 5, Some(ALL + 5)), ALL - 5);
            assert_eq!(crc(b"123456789"), 0x0376_E6E7);
        }
    }
}

/// MP4 in pieces, as Twitch sends some channels.
mod mp4 {
    use super::*;

    /// A box: its type, where its contents are, and its end.
    type Atom = ([u8; 4], usize, usize);

    fn n32(b: &[u8], at: usize) -> Option<u64> {
        Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as u64)
    }

    fn n64(b: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
    }

    fn atoms(b: &[u8], from: usize, to: usize) -> Vec<Atom> {
        let (mut out, mut i) = (vec![], from);
        while i + 8 <= to {
            let n = n32(b, i).unwrap_or(0) as usize;
            let end = if n == 0 { to } else { i + n };
            if end < i + 8 || end > to {
                break;
            }
            out.push((b[i + 4..i + 8].try_into().expect("four"), i + 8, end));
            i = end;
        }
        out
    }

    fn find(b: &[u8], from: Atom, path: &[&[u8; 4]]) -> Option<Atom> {
        path.iter().try_fold(from, |a, name| atoms(b, a.1, a.2).into_iter().find(|x| x.0 == **name))
    }

    #[derive(Clone, Copy, Debug)]
    struct Track {
        id: u32,
        picture: bool,
        scale: i64,
        /// How long a frame lasts unless it says otherwise.
        step: u64,
    }

    struct Movie {
        tracks: Vec<Track>,
        config: Vec<u8>,
        hevc: bool,
    }

    fn movie(b: &[u8]) -> Option<Movie> {
        let all: Atom = (*b"moov", 8, b.len());
        let mut m = Movie { tracks: vec![], config: vec![], hevc: false };
        for t in atoms(b, all.1, all.2).into_iter().filter(|a| a.0 == *b"trak") {
            let head = find(b, t, &[b"tkhd"])?;
            let id = n32(b, head.1 + if b[head.1] == 1 { 20 } else { 12 })? as u32;
            let time = find(b, t, &[b"mdia", b"mdhd"])?;
            let scale = n32(b, time.1 + if b[time.1] == 1 { 20 } else { 12 })? as i64;
            let kind = find(b, t, &[b"mdia", b"hdlr"])?;
            let picture = match b.get(kind.1 + 8..kind.1 + 12)? {
                b"vide" => true,
                b"soun" => false,
                _ => continue,
            };
            let about = find(b, t, &[b"mdia", b"minf", b"stbl", b"stsd"])?;
            let about = &b[about.1..about.2];
            m.hevc |= picture && matches!(about.get(12..16), Some(b"hvc1" | b"hev1"));
            m.config.extend_from_slice(about);
            m.tracks.push(Track { id, picture, scale: scale.max(1), step: 0 });
        }
        for x in find(b, all, &[b"mvex"]).map(|m| atoms(b, m.1, m.2)).into_iter().flatten().filter(|a| a.0 == *b"trex") {
            let (id, step) = (n32(b, x.1 + 4)? as u32, n32(b, x.1 + 12)?);
            m.tracks.iter_mut().filter(|t| t.id == id).for_each(|t| t.step = step);
        }
        (!m.tracks.is_empty()).then_some(m)
    }

    /// The tracks in one piece: which, where their time is written, and when
    /// they begin and end on the track's own clock.
    fn pieces(b: &[u8], tracks: &[Track]) -> Option<Vec<(Track, Atom, i64, i64)>> {
        let mut out = vec![];
        for t in atoms(b, 8, b.len()).into_iter().filter(|a| a.0 == *b"traf") {
            let head = find(b, t, &[b"tfhd"])?;
            let flags = n32(b, head.1)?;
            let id = n32(b, head.1 + 4)? as u32;
            // Places counted from the start of the file wouldn't hold.
            if flags & 1 != 0 {
                return None;
            }
            let Some(track) = tracks.iter().find(|t| t.id == id).copied() else { continue };
            let step = if flags & 8 != 0 { n32(b, head.1 + 8 + if flags & 2 != 0 { 4 } else { 0 })? } else { track.step };
            let time = find(b, t, &[b"tfdt"])?;
            let at = if b[time.1] == 1 { n64(b, time.1 + 4)? } else { n32(b, time.1 + 4)? } as i64;
            let (mut lasts, mut shift) = (0, None);
            for r in atoms(b, t.1, t.2).into_iter().filter(|a| a.0 == *b"trun") {
                let f = n32(b, r.1)?;
                let count = n32(b, r.1 + 4)? as usize;
                let mut i = r.1 + 8 + 4 * ((f & 1) + (f >> 2 & 1)) as usize;
                let has = |bit: u64| if f & bit != 0 { 4usize } else { 0 };
                let each = has(0x100) + has(0x200) + has(0x400) + has(0x800);
                for _ in 0..count {
                    lasts += if f & 0x100 != 0 { n32(b, i)? } else { step } as i64;
                    if shift.is_none() {
                        shift = Some(if f & 0x800 != 0 { n32(b, i + each - 4)? as u32 as i32 as i64 } else { 0 });
                    }
                    i += each;
                }
            }
            let from = at + shift.unwrap_or(0);
            out.push((track, time, from, from + lasts));
        }
        Some(out)
    }

    /// Calls `f` with every box: its type, where it is, its size, and its
    /// contents if `f` may need them.
    fn walk(file: File, from: u64, to: u64, mut f: impl FnMut([u8; 4], u64, u64, Option<&mut Vec<u8>>, &mut BufReader<File>) -> Result<(), Hitch>) -> Result<File, Hitch> {
        let mut r = BufReader::with_capacity(1 << 20, file);
        r.seek(SeekFrom::Start(from))?;
        let mut pos = from;
        while pos + 8 <= to {
            let mut h = [0; 8];
            r.read_exact(&mut h)?;
            let kind: [u8; 4] = h[4..].try_into().expect("four");
            let mut n = u32::from_be_bytes(h[..4].try_into().expect("four")) as u64;
            if n == 1 {
                let mut big = [0; 8];
                r.read_exact(&mut big)?;
                n = u64::from_be_bytes(big);
                r.seek_relative(-8)?;
            } else if n == 0 {
                n = to - pos;
            }
            if n < 8 || pos + n > to {
                break; // cut off
            }
            if matches!(&kind, b"ftyp" | b"moov" | b"moof") {
                if n > 64 << 20 {
                    return odd("a damaged file");
                }
                let mut b = vec![0; n as usize];
                b[..8].copy_from_slice(&h);
                r.read_exact(&mut b[8..])?;
                f(kind, pos, n, Some(&mut b), &mut r)?;
            } else {
                r.seek_relative(-8)?;
                f(kind, pos, n, None, &mut r)?;
            }
            pos += n;
            let now = r.stream_position()?;
            r.seek_relative(pos as i64 - now as i64)?;
        }
        Ok(r.into_inner())
    }

    pub fn read(file: File, size: u64, cancel: &AtomicBool, tell: &dyn Fn(f64)) -> Result<Vec<Section>, Hitch> {
        let mut out: Vec<Section> = vec![];
        let mut tracks = vec![];
        let mut last = [None::<i64>; 2];
        let mut start = 0;
        walk(file, 0, size, |kind, pos, _, body, _| {
            if cancel.load(Ordering::Relaxed) {
                return Err(Hitch::Cancelled);
            }
            match (&kind, body) {
                (b"ftyp", _) => start = pos,
                (b"moov", Some(b)) => {
                    let Some(m) = movie(b) else { return odd("a file without pictures or sound") };
                    if let Some(s) = out.last_mut() {
                        s.to = start.max(s.from);
                    }
                    let layout = m.tracks.iter().flat_map(|t| [t.id, t.scale as u32, t.picture as u32]).collect();
                    out.push(Section { from: start, to: size, layout, config: m.config, hevc: m.hevc, ..Default::default() });
                    (tracks, last) = (m.tracks, [None; 2]);
                }
                (b"moof", Some(b)) => {
                    tell(pos as f64 / size as f64);
                    let Some(all) = pieces(b, &tracks) else { return odd("an unusual kind of MP4") };
                    let all: Vec<_> = all.into_iter().map(|(t, _, x, y)| (t.picture, x * SEC / t.scale, y * SEC / t.scale)).collect();
                    if all.iter().any(|(p, x, _)| last[*p as usize].is_some_and(|l| *x < l - SEC)) {
                        let s = out.last_mut().expect("pieces come after a start");
                        s.to = pos;
                        let next = Section { from: pos, to: size, layout: s.layout.clone(), config: s.config.clone(), hevc: s.hevc, ..Default::default() };
                        out.push(next);
                        last = [None; 2];
                    }
                    let Some(s) = out.last_mut() else { return odd("a file without a start") };
                    for (p, x, y) in all {
                        last[p as usize] = Some(x);
                        if p { s.v.push((x, y)) } else { s.a.push((x, y)) }
                    }
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(out)
    }

    pub fn write(file: File, part: &Part, w: &mut dyn Write, cancel: &AtomicBool, done: &mut dyn FnMut(u64)) -> Result<(), Hitch> {
        let mut file = Some(file);
        let mut before = 0;
        let mut tracks: Vec<Track> = vec![];
        for s in &part.sections {
            let Some(mut f) = file.take() else { return odd("lost the file") };
            if tracks.is_empty() {
                // A section that starts at a jump has its beginning elsewhere.
                f = walk(f, 0, s.to, |kind, _, _, body, _| {
                    if let (b"moov", Some(b)) = (&kind, body) {
                        if let Some(m) = movie(b).filter(|m| m.config == s.config) {
                            if tracks.is_empty() {
                                w.write_all(b"\0\0\0\x18ftypiso5\0\0\x02\0iso5mp41")?;
                                w.write_all(b)?;
                            }
                            tracks = m.tracks;
                        }
                    }
                    Ok(())
                })?;
            }
            let from = s.from;
            file = Some(walk(f, s.from, s.to, |kind, pos, n, body, r| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Hitch::Cancelled);
                }
                match (&kind, body) {
                    (b"moof", Some(b)) => {
                        let Some(all) = pieces(b, &tracks) else { return odd("an unusual kind of MP4") };
                        for (t, time, start, _) in all {
                            let x = start * SEC / t.scale;
                            let by = (s.at(x) - x) * t.scale / SEC;
                            let at = time.1 + 4;
                            if b[time.1] == 1 {
                                let v = n64(b, at).unwrap_or(0) as i64 + by;
                                b[at..at + 8].copy_from_slice(&(v.max(0) as u64).to_be_bytes());
                            } else {
                                let v = n32(b, at).unwrap_or(0) as i64 + by;
                                let Ok(v) = u32::try_from(v.max(0)) else { return odd("a recording too long for its kind") };
                                b[at..at + 4].copy_from_slice(&v.to_be_bytes());
                            }
                        }
                        w.write_all(b)?;
                        done(before + pos - from);
                    }
                    (b"mdat", _) => _ = io::copy(&mut r.take(n), w)?,
                    _ => {}
                }
                Ok(())
            })?);
            before += s.to - s.from;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(layout: u32, config: u8, from: i64, frames: &[std::ops::Range<i64>]) -> Section {
        // 50 pictures a second, and sound that starts a little later.
        let at = |n: i64| from + n * SEC / 50;
        let v: Vec<Span> = frames.iter().cloned().flatten().map(|n| (at(n), at(n + 1))).collect();
        let a = v.iter().map(|s| (s.0 + 900, s.1 + 900)).collect();
        Section { layout: vec![layout], config: vec![config], v, a, ..Default::default() }
    }

    #[test]
    fn takes_out_pauses_and_adverts() {
        // An advert, 10 s with a hole of 8 s, and then a clock that starts over.
        let s = vec![section(1, 1, 0, &[0..350]), section(2, 2, 62 * SEC, &[0..500, 900..1000]), section(2, 2, 0, &[0..100])];
        let (parts, advert, holes) = arrange(s, true);
        assert_eq!((parts.len(), advert, holes), (1, 7 * SEC, Holes { pauses: vec![8 * SEC], blank: 0 }));
        let p = &parts[0];
        assert_eq!(p.length, 14 * SEC);
        assert_eq!(p.sections[0].at(62 * SEC), BASE);
        // Every picture follows the last one, without a jump.
        let all: Vec<i64> = p.sections.iter().flat_map(|s| s.v.iter().map(|x| s.at(x.0))).collect();
        assert!(all.windows(2).all(|w| w[1] - w[0] == SEC / 50));
        let sound: Vec<i64> = p.sections.iter().flat_map(|s| s.a.iter().map(|x| s.at(x.0))).collect();
        assert!(all.iter().zip(&sound).all(|(v, a)| a - v == 900));
    }

    #[test]
    fn keeps_what_only_one_of_them_lacks() {
        let mut s = section(1, 1, 0, &[0..1000]);
        s.a.drain(200..700);
        let (parts, _, holes) = arrange(vec![s], true);
        assert!(holes == Holes::default() && parts[0].length == 20 * SEC);
        // Half of it has no picture: the sound is worth more than that.
        let mut s = section(1, 1, 0, &[0..1000]);
        s.v.drain(200..700);
        let (parts, _, holes) = arrange(vec![s], true);
        assert!(holes == Holes::default() && parts[0].length == 20 * SEC);
        // And if only the sound is wanted, all of it stays.
        let mut s = section(1, 1, 0, &[0..1000]);
        s.v.drain(200..300);
        assert_eq!(arrange(vec![s], false).2, Holes::default());
    }

    /// Whether every picture that's kept follows the last one, and the sound
    /// that's kept is as far from them as it was.
    fn seamless(p: &Part) {
        let kept = |picture: bool| -> Vec<i64> {
            p.sections.iter().flat_map(|s| if picture { &s.v } else { &s.a }.iter().filter(move |x| s.keeps(picture, x.0)).map(|x| s.at(x.0))).collect()
        };
        let (v, a) = (kept(true), kept(false));
        assert_eq!((v[0], v.len() as i64 * SEC / 50), (BASE, p.length));
        assert!(v.windows(2).all(|w| w[1] - w[0] == SEC / 50));
        assert!(a.windows(2).all(|w| w[1] > w[0]) && a.iter().all(|a| (a - 900 - BASE) % (SEC / 50) == 0));
        assert!(v.len().abs_diff(a.len()) < 5, "{} {}", v.len(), a.len());
    }

    #[test]
    fn sound_without_a_picture_goes_too() {
        // 2 s in the middle.
        let mut s = section(1, 1, 0, &[0..1000]);
        s.v.drain(500..600);
        let (parts, _, holes) = arrange(vec![s], true);
        assert_eq!(holes, Holes { pauses: vec![], blank: 2 * SEC });
        assert_eq!(parts[0].length, 18 * SEC);
        seamless(&parts[0]);
        // After the last picture and before the next first one, each 1 s.
        let (mut s, mut t) = (section(1, 1, 0, &[0..550]), section(1, 1, 0, &[0..550]));
        s.v.truncate(500);
        t.v.drain(..50);
        let (parts, _, holes) = arrange(vec![s, t], true);
        assert_eq!((parts.len(), holes), (1, Holes { pauses: vec![], blank: 2 * SEC }));
        assert_eq!(parts[0].length, 20 * SEC);
        seamless(&parts[0]);
    }

    #[test]
    fn begins_when_the_picture_does() {
        // As Kick sends it: one picture, and the next one 2 s later.
        let kick = || {
            let mut s = section(1, 1, 62 * SEC, &[0..1000]);
            s.v.drain(1..100);
            s
        };
        let mut s = kick();
        s.keys = vec![62 * SEC, 64 * SEC, 66 * SEC];
        let (parts, _, holes) = arrange(vec![s], true);
        assert_eq!(holes, Holes { pauses: vec![], blank: 2 * SEC });
        assert_eq!((parts[0].length, parts[0].sections[0].at(64 * SEC)), (18 * SEC, BASE));
        seamless(&parts[0]);
        // Without a picture to start at, the first one stays.
        let (parts, _, _) = arrange(vec![kick()], true);
        assert_eq!(parts[0].length, 18 * SEC + SEC / 50);
        seamless(&parts[0]);
    }

    #[test]
    fn a_new_format_gets_a_new_file() {
        let s = vec![section(1, 1, 0, &[0..5000]), section(1, 2, 200 * SEC, &[0..5000])];
        let (parts, advert, _) = arrange(s, true);
        assert_eq!((parts.len(), advert), (2, 0));
        assert!(parts.iter().all(|p| p.length == 100 * SEC && p.sections[0].at(p.sections[0].v[0].0) == BASE));
    }

    /// For trying real ones: DEMUSE_VOD=file cargo test real_one -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_one() {
        for f in std::env::var("DEMUSE_VOD").unwrap().split(',').map(PathBuf::from) {
            let (no, t) = (AtomicBool::new(false), std::time::Instant::now());
            let p = plan(&f, true, &no, &|_| {}).unwrap();
            for s in p.parts.iter().flat_map(|p| &p.sections) {
                println!("{}..{} {:?} {} v {:?} a {:?} cuts {:?} mute {:?} skip {:?} step {:?}", s.from, s.to, s.layout, s.v.len(), s.v.first(), s.a.first(), s.cuts, s.mute, s.skip, s.step);
            }
            let dir = PathBuf::from(format!("{}.fixed", f.display()));
            std::fs::create_dir_all(&dir).unwrap();
            let r = make(&Tools::default(), &f, &p, &Make { sound: None, title: "A title", by: "", url: "" }, &dir, &no, &|_| {});
            println!("{} {:?} {} {r:?} in {:.1} s", f.display(), p.length(), p.note(true), t.elapsed().as_secs_f64());
        }
    }
}
