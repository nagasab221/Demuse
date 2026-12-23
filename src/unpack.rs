//! Extracting archives. An archive is only deleted once everything in it is
//! safely on the disk, and nothing that's there already is written over.

use crate::sys::{self, program, settle};
use crate::engine::store::{Status, Store};
use crate::pace::Pace;
use crate::engine::{disk_error, free_space, spawn, Engine, Stage};
use crate::torrent::{meta, Torrents};
use crate::web::Files;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// What unfinished work is called; hidden, and gone afterwards.
const TEMP: &str = ".demuse-extract-";
const NOTE: &str = "extracting.json";

// ── Archives and their parts ─────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// x.rar, then x.r00, x.r01 and so on.
    Rar,
    /// x.part1.rar, x.part2.rar
    RarPart,
    /// x.zip, maybe with x.z01 and so on.
    Zip,
    Seven,
    /// x.7z.001, x.7z.002
    Split,
    /// Including compressed ones.
    Tar,
}

const TARS: [&str; 9] = [".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tar.zst", ".tzst"];

/// What a file name says: the name without its endings, the kind, and which
/// part it is.
fn parse(name: &str) -> Option<(&str, Kind, u32)> {
    let low = name.to_ascii_lowercase();
    let cut = |n: usize| Some(&name[..name.len() - n]).filter(|s| !s.is_empty());
    if let Some(t) = TARS.iter().find(|t| low.ends_with(**t)) {
        return Some((cut(t.len())?, Kind::Tar, 0));
    }
    let (base, end) = low.rsplit_once('.')?;
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    match end {
        "7z" => Some((cut(3)?, Kind::Seven, 0)),
        "zip" => Some((cut(4)?, Kind::Zip, 0)),
        "rar" => match base.rsplit_once(".part").filter(|(s, n)| !s.is_empty() && !n.is_empty() && n.len() < 6 && digits(n.as_bytes())) {
            Some((_, n)) => Some((cut(4 + 5 + n.len())?, Kind::RarPart, n.parse().ok()?)),
            None => Some((cut(4)?, Kind::Rar, 0)),
        },
        e if e.len() == 3 && digits(e.as_bytes()) => {
            let inner = [".7z", ".zip", ".rar", ".tar", ".tar.gz", ".tar.xz"].iter().find(|i| base.ends_with(**i))?;
            Some((cut(4 + inner.len())?, Kind::Split, e.parse().ok()?))
        }
        e if e.len() == 3 && digits(&e.as_bytes()[1..]) => match e.as_bytes()[0] {
            b'z' => Some((cut(4)?, Kind::Zip, e[1..].parse().ok()?)),
            c @ b'r'..=b'y' => Some((cut(4)?, Kind::Rar, (c - b'r') as u32 * 100 + e[1..].parse::<u32>().ok()? + 1)),
            _ => None,
        },
        _ => None,
    }
}

/// Whether that's an archive, or a part of one, by its name or path.
pub fn is_archive(name: &str) -> bool {
    parse(name.rsplit(if cfg!(windows) { &['/', '\\'][..] } else { &['/'][..] }).next().unwrap_or(name)).is_some()
}

/// Whether two names are parts of one archive.
pub fn together(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a.1 == b.1 && a.0.eq_ignore_ascii_case(b.0))
}

/// An archive with all the files it's made of.
#[derive(Clone, PartialEq, Debug)]
pub struct Archive {
    pub first: PathBuf,
    pub all: Vec<PathBuf>,
    name: String,
    kind: Kind,
}

/// The archive that a file belongs to, as far as it's on the disk.
pub fn find(path: &Path) -> Result<Archive, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, kind, _) = parse(&name).ok_or("That isn't an archive")?;
    let dir = path.parent().unwrap_or(Path::new("/"));
    let mut parts: Vec<(u32, PathBuf)> = fs::read_dir(dir).map_err(|e| disk_error(&e, dir))?.flatten().filter(|f| f.file_type().is_ok_and(|t| t.is_file())).filter_map(|f| {
        let n = f.file_name().to_string_lossy().into_owned();
        // Two archives may differ in how they're compressed alone.
        let same = if matches!(kind, Kind::Tar | Kind::Seven) { n == name } else { together(&n, &name) };
        same.then(|| parse(&n).map(|p| (p.2, f.path()))).flatten()
    }).collect();
    parts.sort();
    let start = matches!(kind, Kind::RarPart | Kind::Split) as u32;
    if parts.is_empty() {
        return Err("The archive has gone".into());
    }
    if let Some(n) = (start..).zip(&parts).find(|(n, p)| p.0 != *n).map(|(n, _)| n) {
        return Err(if n == 0 { "The archive's main file is missing".into() } else { format!("Part {n} of this archive is missing") });
    }
    Ok(Archive { first: parts[0].1.clone(), all: parts.into_iter().map(|p| p.1).collect(), name: stem.trim().trim_end_matches('.').into(), kind })
}

// ── The work ─────────────────────────────────────────────────────────────────

#[derive(Clone, PartialEq, Debug)]
pub enum Trouble {
    /// It's encrypted, and there's no password or a wrong one.
    Password,
    Cancelled,
    Failed(String),
}

/// What has to stay free on the disk besides what's extracted.
pub const SPARE: u64 = 3 << 30;

/// How far extracting is, in bytes. The size is 0 until it's known.
pub struct Meter {
    pub done: AtomicU64,
    pub size: AtomicU64,
    /// Where each file ends among all bytes, in the order they come out; empty
    /// if the archive doesn't tell beforehand.
    pub ends: Mutex<Vec<u64>>,
    /// Files that came out, as far as only the program tells.
    pub told: AtomicU64,
    /// See [`SPARE`].
    pub spare: u64,
}

impl Default for Meter {
    fn default() -> Meter {
        Meter { done: AtomicU64::new(0), size: AtomicU64::new(0), ends: Mutex::default(), told: AtomicU64::new(0), spare: SPARE }
    }
}

impl Meter {
    /// Counts what came out, but never backwards or past the end.
    fn reach(&self, n: u64) {
        self.done.fetch_max(n.min(self.size.load(Ordering::Relaxed)), Ordering::Relaxed);
    }
}

impl Meter {
    /// Files that are out, and how many there are; 0 if that isn't known.
    pub fn files(&self) -> (u64, u64) {
        let e = self.ends.lock().unwrap_or_else(|p| p.into_inner());
        if e.is_empty() {
            return (self.told.load(Ordering::Relaxed), 0);
        }
        let done = self.done.load(Ordering::Relaxed);
        (e.partition_point(|x| *x <= done) as u64, e.len() as u64)
    }
}

#[derive(PartialEq, Debug)]
pub struct Done {
    pub folder: PathBuf,
    /// It worked, but not without a complaint; the archive is still there.
    pub warning: Option<String>,
}

const NEEDS_7ZIP: &str = if cfg!(windows) { "This needs 7-Zip, which should have come with Demuse. Installing Demuse again brings it back" } else { "This needs the program 7-Zip (package 7zip)" };

struct Listing {
    size: u64,
    files: usize,
    ends: Vec<u64>,
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// What a program's complaints come down to.
fn complaint(out: &str) -> String {
    let known = [
        ("No space left", "the disk is full"),
        ("Missing volume", "a part of it is missing"),
        ("Unexpected end", "its end is missing"),
        ("CRC Failed", "it's damaged"),
        ("Data Error", "it's damaged"),
        ("Headers Error", "it's damaged"),
        ("Unsupported Method", "it's packed in a way that 7-Zip doesn't know"),
        ("annot open the file as", "it's damaged, or isn't really an archive"),
        ("data after the end", "there's more after its end"),
        ("Dangerous link", "it has links that lead out of its folder"),
    ];
    if let Some((_, s)) = known.iter().find(|k| out.contains(k.0)) {
        return s.to_string();
    }
    out.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it's damaged").chars().take(140).collect()
}

fn locked(out: &str) -> bool {
    ["Wrong password", "encrypted archive", "Enter password", "password is incorrect", "Incorrect password"].iter().any(|s| out.contains(s))
}

fn list(seven: &Path, a: &Archive, password: &str) -> Result<Listing, Trouble> {
    let o = sys::quiet(&mut Command::new(seven)).args(["l", "-slt", "-ba", &format!("-p{password}"), "--"]).arg(&a.first).stdin(Stdio::null()).output().map_err(|e| Trouble::Failed(format!("7-Zip doesn't start: {e}")))?;
    let (out, err) = (text(&o.stdout), text(&o.stderr));
    if o.status.code() != Some(0) && (locked(&out) || locked(&err)) {
        return Err(Trouble::Password);
    }
    if o.status.code().is_none_or(|c| c > 1) {
        return Err(Trouble::Failed(format!("Can't be extracted: {}", complaint(&err))));
    }
    let (mut l, mut size, mut secret) = (Listing { size: 0, files: 0, ends: vec![] }, 0, false);
    for line in out.lines() {
        match line.split_once(" = ").or(line.split_once(" =")) {
            Some(("Size", n)) => size = n.trim().parse().unwrap_or(0),
            Some(("Attributes", at)) if at.starts_with('D') => size = u64::MAX,
            Some(("Folder", "+")) => size = u64::MAX,
            Some(("Encrypted", e)) => {
                secret |= e == "+";
                if size != u64::MAX {
                    l.files += 1;
                    l.size += size;
                    l.ends.push(l.size);
                }
            }
            _ => {}
        }
    }
    if secret && password.is_empty() { Err(Trouble::Password) } else { Ok(l) }
}

/// Runs a program to its end, unless it's to stop. What's fed to it counts as
/// progress, or else what it writes. It's also stopped when less than `least`
/// is free where it works: other downloads need space too, and not every
/// archive tells how large it gets.
fn run(c: Command, feed: Option<fs::File>, meter: &Meter, cancel: &AtomicBool, at: (&Path, u64)) -> Result<(i32, String), Trouble> {
    run_after(None, c, feed, meter, cancel, at)
}

/// The same, with another program in front that turns what's fed into
/// something the main one can read.
fn run_after(front: Option<Command>, mut c: Command, feed: Option<fs::File>, meter: &Meter, cancel: &AtomicBool, (work, least): (&Path, u64)) -> Result<(i32, String), Trouble> {
    c.stdin(if feed.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let missing = |e: std::io::Error| Trouble::Failed(format!("The program for extracting doesn't start: {e}"));
    let mut front = match front {
        Some(mut f) => {
            let mut p = sys::spawn(f.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())).map_err(missing)?;
            c.stdin(Stdio::from(p.stdout.take().expect("piped")));
            Some(p)
        }
        None => None,
    };
    let mut child = sys::spawn(&mut c).map_err(missing)?;
    // Holds on to its end of the front one's output otherwise.
    drop(c);
    let (mut out, err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let (stop, fed) = (AtomicBool::new(false), feed.is_some());
    std::thread::scope(|s| {
        let said = s.spawn(move || {
            let (mut said, mut line, mut err) = (vec![], vec![], std::io::BufReader::new(err));
            while err.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                // "x name" is a file that came out, with ": " and what's wrong
                // with it, if anything is.
                let file = fed && line.starts_with(b"x ");
                if file && !line.trim_ascii_end().ends_with(b"/") {
                    meter.told.fetch_add(1, Ordering::Relaxed);
                }
                if said.len() < 64 * 1024 && (!file || line.windows(2).any(|w| w == b": ")) {
                    said.extend_from_slice(&line);
                }
                line.clear();
            }
            text(&said)
        });
        s.spawn(|| {
            // " 34% 12 - name", each over the last one.
            let (mut b, mut n) = ([0u8; 4096], None::<u32>);
            while let Ok(got) = out.read(&mut b) {
                if got == 0 {
                    break;
                }
                for c in &b[..got] {
                    match c {
                        b'0'..=b'9' => n = Some((n.unwrap_or(0) * 10 + (c - b'0') as u32).min(1000)),
                        b'%' => if let Some(p) = n.take().filter(|p| *p <= 100 && !fed) { meter.reach(meter.size.load(Ordering::Relaxed) / 100 * p as u64) },
                        _ => n = None,
                    }
                }
            }
        });
        let entrance = match &mut front { Some(f) => f.stdin.take(), None => child.stdin.take() };
        if let (Some(mut f), Some(mut to)) = (feed, entrance) {
            let stop = &stop;
            s.spawn(move || {
                let (mut b, mut sent) = (vec![0u8; 256 * 1024], 0u64);
                while !stop.load(Ordering::Relaxed) {
                    let Ok(n) = f.read(&mut b) else { break };
                    if n == 0 || to.write_all(&b[..n]).is_err() {
                        break;
                    }
                    sent += n as u64;
                    meter.reach(sent);
                }
            });
        }
        let end = loop {
            if cancel.load(Ordering::Relaxed) {
                child.end();
                let _ = child.wait();
                stop.store(true, Ordering::Relaxed);
                break Err(Trouble::Cancelled);
            }
            if let Some(free) = free_space(work).filter(|f| *f < least) {
                child.end();
                let _ = child.wait();
                stop.store(true, Ordering::Relaxed);
                break Err(Trouble::Failed(format!("Stopped extracting, as only {} is left on the disk. The archive was kept.", crate::fmt::size(free))));
            }
            match child.try_wait() {
                Ok(Some(st)) => {
                    // What the front one found wrong is wrong with all of it.
                    let first = front.as_mut().map_or(0, |f| f.wait().ok().and_then(|s| s.code()).unwrap_or(-1));
                    break Ok(if first != 0 { -1 } else { st.code().unwrap_or(-1) });
                }
                Ok(None) => {
                    if let Some(n) = child.written().filter(|_| !fed) {
                        meter.reach(n);
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => break Err(Trouble::Failed(e.to_string())),
            }
        };
        stop.store(true, Ordering::Relaxed);
        let said = said.join().unwrap_or_default();
        end.map(|c| (c, said))
    })
}

/// What's in a folder.
#[derive(Default, PartialEq, Clone, Copy)]
struct Got {
    files: usize,
    bytes: u64,
    links: usize,
}

/// Counts files, and makes sure that every folder can be moved and removed.
fn tame(dir: &Path) -> std::io::Result<Got> {
    let mut n = Got::default();
    for f in fs::read_dir(dir)?.flatten() {
        if f.file_type()?.is_dir() {
            sys::unlock(&f.path())?;
            let i = tame(&f.path())?;
            n = Got { files: n.files + i.files, bytes: n.bytes + i.bytes, links: n.links + i.links };
        } else {
            n.files += 1;
            n.bytes += f.metadata()?.len();
            n.links += f.file_type()?.is_symlink() as usize;
        }
    }
    Ok(n)
}

/// Compares what's in a gzip file with its checksum, which tar doesn't do:
/// it would call a damaged one fine.
fn gzip_sound(p: &Path, seven: Option<&PathBuf>, meter: &Meter, cancel: &AtomicBool, work: &Path) -> Result<bool, Trouble> {
    // gzip's 2 is a mere warning, such as about zeros after the end; 7-Zip's isn't.
    let (p7, fine) = match (program(&["gzip"]), seven) {
        (Some(g), _) => ((g, "-t"), 2),
        (_, Some(s)) => ((s.clone(), "t"), 0),
        _ => return Err(Trouble::Failed("This needs the program gzip".into())),
    };
    let mut c = Command::new(p7.0);
    c.arg(p7.1).arg("--").arg(p);
    let code = run(c, None, meter, cancel, (work, 0))?.0;
    Ok(code == 0 || code == fine)
}

/// Extracts an archive into a new folder next to it, and then deletes it.
/// That's the one way to do it, asked for or not: with enough space, and only
/// after everything came out and is safely on the disk.
/// `temp` hears of the folder it works in.
pub fn unpack(a: &Archive, password: &str, meter: &Meter, cancel: &AtomicBool, temp: &dyn Fn(&Path)) -> Result<Done, Trouble> {
    let dir = a.first.parent().unwrap_or(Path::new("/"));
    let fail = |e: std::io::Error| Trouble::Failed(disk_error(&e, dir));
    let seven = program(&["7z", "7zz", "7za"]);
    let mut files = 1;
    let mut exact = false;
    let mut size: u64 = a.all.iter().filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum();
    if let Some(s) = seven.as_ref().filter(|_| a.kind != Kind::Tar) {
        let l = list(s, a, password)?;
        (files, size, exact) = (l.files, l.size, true);
        *meter.ends.lock().unwrap_or_else(|p| p.into_inner()) = l.ends;
        if files == 0 {
            return Err(Trouble::Failed("There's nothing in this archive".into()));
        }
    }
    if let Some(free) = free_space(dir).filter(|f| *f < size.saturating_add(meter.spare)) {
        let s = crate::fmt::size;
        return Err(Trouble::Failed(format!("Not enough space to extract: needs {} and {} to spare, {} free", s(size), s(meter.spare), s(free))));
    }
    // One of unknown size may take what there is, except for the spare part.
    let least = if exact { meter.spare / 3 } else { meter.spare };
    meter.done.store(0, Ordering::Relaxed);
    meter.told.store(0, Ordering::Relaxed);
    meter.size.store(size, Ordering::Relaxed);
    let work = dir.join(format!("{TEMP}{:08x}", fastrand::u32(..)));
    temp(&work);
    fs::create_dir(&work).map_err(fail)?;
    let r = fill(a, seven, password, meter, cancel, (&work, least), (files, if exact { size } else { 0 })).and_then(|(w, got)| Ok((put(a, &work).map_err(fail)?, w, got)));
    let _ = fs::remove_dir_all(&work);
    let (folder, mut warning, got) = r?;
    // The archive goes only if all of it is where it's supposed to be.
    if warning.is_none() && !(tame(&folder).is_ok_and(|g| g == got) && settle(&folder).is_ok()) {
        warning = Some("Extracted, but the archive was kept, as the files couldn't be checked".into());
    }
    if warning.is_none() {
        for f in &a.all {
            if let Err(e) = fs::remove_file(f) {
                warning = Some(format!("Extracted, but the archive couldn't be deleted: {e}"));
            }
        }
    }
    Ok(Done { folder, warning })
}

/// Has a program extract into `room`; returns what it warned about, and what
/// came out.
#[allow(clippy::too_many_arguments)]
fn fill(a: &Archive, seven: Option<PathBuf>, password: &str, meter: &Meter, cancel: &AtomicBool, room: (&Path, u64), (files, bytes): (usize, u64)) -> Result<(Option<String>, Got), Trouble> {
    let work = room.0;
    let last = a.first.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    // Whether its checksum has been looked at along the way.
    let mut sound = false;
    let (code, said) = match (a.kind, seven.clone()) {
        (Kind::Tar, _) => {
            let p = program(&["bsdtar", "tar"]).ok_or(Trouble::Failed("This needs the program bsdtar".into()))?;
            // Windows' tar is bsdtar, but not every version of it knows every
            // way of compressing.
            let packed = match last.as_str() { "gz" | "tgz" => "gzip", "xz" | "txz" => "xz", "bz2" | "tbz2" => "bzip2", "zst" | "tzst" => "zstd", _ => "" };
            let front = seven.filter(|_| cfg!(windows) && !packed.is_empty()).map(|s| {
                let mut f = Command::new(s);
                f.args(["x", "-si", "-so", &format!("-t{packed}")]);
                f
            });
            sound = front.is_some();
            let mut c = Command::new(&p);
            if p.ends_with("tar") {
                // The common one has to be told how it's compressed.
                c.args(match last.as_str() { "gz" | "tgz" => vec!["-z"], "xz" | "txz" => vec!["-J"], "bz2" | "tbz2" => vec!["-j"], "zst" | "tzst" => vec!["--zstd"], _ => vec![] });
            }
            c.args([if p.ends_with("bsdtar") || cfg!(windows) { "-xv" } else { "-x" }, "--no-same-owner", "-f", "-"]).current_dir(work);
            run_after(front, c, Some(fs::File::open(&a.first).map_err(|e| Trouble::Failed(disk_error(&e, work)))?), meter, cancel, room)?
        }
        (_, Some(p)) => {
            let mut c = Command::new(p);
            let mut o = std::ffi::OsString::from("-o");
            o.push(work);
            c.args(["x", "-y", "-aou", "-bsp1", "-bso0"]).arg(o).arg(format!("-p{password}")).arg("--").arg(&a.first);
            run(c, None, meter, cancel, room)?
        }
        (Kind::Rar | Kind::RarPart, None) => {
            let p = program(&["unrar"]).ok_or(Trouble::Failed(NEEDS_7ZIP.into()))?;
            let mut c = Command::new(p);
            c.args(["x", "-y", "-or", "-idcdn"]).arg(if password.is_empty() { "-p-".to_string() } else { format!("-p{password}") }).arg("--").arg(&a.first).arg(work.join(""));
            run(c, None, meter, cancel, room)?
        }
        (Kind::Zip, None) if a.all.len() == 1 && password.is_empty() => {
            let p = program(&["bsdtar"]).ok_or(Trouble::Failed(NEEDS_7ZIP.into()))?;
            let mut c = Command::new(p);
            c.args(["-x", "--no-same-owner", "-f"]).arg(&a.first).current_dir(work);
            run(c, None, meter, cancel, room)?
        }
        _ => return Err(Trouble::Failed(NEEDS_7ZIP.into())),
    };
    if code != 0 && locked(&said) {
        return Err(Trouble::Password);
    }
    if code != 0 && (code != 1 || a.kind == Kind::Tar) {
        let why = complaint(&said);
        return Err(Trouble::Failed(format!("Couldn't be extracted, so the archive was kept: {why}")));
    }
    if a.kind == Kind::Tar && matches!(last.as_str(), "gz" | "tgz") && !sound && !gzip_sound(&a.first, program(&["7z", "7zz", "7za"]).as_ref(), meter, cancel, work)? {
        return Err(Trouble::Failed("Couldn't be extracted, so the archive was kept: it's damaged".into()));
    }
    meter.reach(u64::MAX);
    let bad = |e: std::io::Error| Trouble::Failed(disk_error(&e, work));
    let got = tame(work).map_err(bad)?;
    if got.files < files {
        return Err(Trouble::Failed(format!("Only {} of {files} files came out of the archive, so it was kept", got.files)));
    }
    // Links count differently from what they lead to.
    if got.bytes < bytes && got.links == 0 {
        return Err(Trouble::Failed(format!("Only {} of {} came out of the archive, so it was kept", crate::fmt::size(got.bytes), crate::fmt::size(bytes))));
    }
    settle(work).map_err(bad)?;
    Ok(((code == 1).then(|| format!("Extracted, but the archive was kept, as something was odd about it: {}", complaint(&said))), got))
}

/// Gives what came out its place: a folder of its own, or the one that
/// everything was in anyway.
fn put(a: &Archive, work: &Path) -> std::io::Result<PathBuf> {
    let all: Vec<_> = fs::read_dir(work)?.flatten().collect();
    let dir = work.parent().expect("inside a folder");
    let (from, name) = match &all[..] {
        [one] if one.file_type()?.is_dir() => (one.path(), one.file_name().to_string_lossy().into_owned()),
        _ => (work.to_path_buf(), a.name.clone()),
    };
    let to = std::iter::once(name.clone()).chain((2..).map(|n| format!("{name} ({n})"))).map(|n| dir.join(n)).find(|p| fs::symlink_metadata(p).is_err()).expect("some number is free");
    sys::rename(&from, &to)?;
    Ok(to)
}

// ── For all lists ────────────────────────────────────────────────────────────

/// Which list something is on.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum List {
    Files,
    Mega,
    Torrents,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub size: u64,
    /// Bytes per second.
    pub speed: f64,
    /// Which of how many archives it is.
    pub at: (usize, usize),
    /// Files that are out, and how many there are; 0 if that isn't known.
    pub files: (u64, u64),
    /// Seconds to go, once that can be told.
    pub left: Option<u64>,
    /// The disk hasn't taken anything for a while.
    pub still: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Waiting,
    Running(Progress),
    Password(bool),
    Failed(String),
}

struct Task {
    at: (List, u64),
    state: State,
    password: String,
    cancel: Arc<AtomicBool>,
}

pub struct Unpacker {
    tasks: Mutex<Vec<Task>>,
    /// Passwords that worked; the next archive often has the same.
    known: Mutex<Vec<String>>,
    eng: Arc<Engine>,
    files: Arc<Files>,
    torrents: Arc<Torrents>,
    store: Store,
    /// See [`SPARE`].
    spare: u64,
    stop: AtomicBool,
}

/// Something finished, or not, that could be an archive.
struct Item {
    at: (List, u64),
    path: PathBuf,
    done: bool,
    gone: bool,
}

impl Unpacker {
    pub fn start(store: Store, eng: Arc<Engine>, files: Arc<Files>, torrents: Arc<Torrents>) -> Arc<Unpacker> {
        Self::start_with(store, eng, files, torrents, SPARE)
    }

    /// The same with another idea of what has to stay free.
    pub fn start_with(store: Store, eng: Arc<Engine>, files: Arc<Files>, torrents: Arc<Torrents>, spare: u64) -> Arc<Unpacker> {
        // Begun when Demuse was stopped the hard way.
        if let Some(d) = store.load::<PathBuf>(NOTE).filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(TEMP))) {
            let _ = tame(&d);
            let _ = fs::remove_dir_all(d);
        }
        let _ = fs::remove_file(store.dir.join(NOTE));
        let me = Arc::new(Unpacker { tasks: Mutex::default(), known: Mutex::default(), eng, files, torrents, store, spare, stop: AtomicBool::new(false) });
        let u = me.clone();
        spawn("unpacker", move || u.manage());
        let u = me.clone();
        spawn("extracting", move || while !u.stop.load(Ordering::Relaxed) {
            if !u.next() {
                std::thread::sleep(Duration::from_millis(150));
            }
        });
        me
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Task>> {
        self.tasks.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Extracts something that has finished.
    pub fn add(&self, list: List, id: u64, password: Option<&str>) {
        let mut t = self.lock();
        let at = (list, id);
        if t.iter().any(|t| t.at == at && matches!(t.state, State::Waiting | State::Running(_))) {
            return;
        }
        t.retain(|t| t.at != at);
        t.push(Task { at, state: State::Waiting, password: password.unwrap_or("").into(), cancel: Arc::default() });
    }

    /// Stops extracting; the archive stays as it was.
    pub fn cancel(&self, list: List, id: u64) {
        self.lock().retain(|t| {
            t.cancel.store(t.at == (list, id) || t.cancel.load(Ordering::Relaxed), Ordering::Relaxed);
            t.at != (list, id) || matches!(t.state, State::Running(_))
        });
    }

    pub fn view(&self) -> HashMap<(List, u64), State> {
        self.lock().iter().map(|t| (t.at, t.state.clone())).collect()
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.lock().iter().for_each(|t| t.cancel.store(true, Ordering::Relaxed));
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(3) && self.lock().iter().any(|t| matches!(t.state, State::Running(_))) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn items(&self) -> Vec<Item> {
        let mut all: Vec<Item> = self.files.view().rows.into_iter().map(|r| Item {
            at: (List::Files, r.j.id), path: r.j.target.clone().unwrap_or_else(|| r.j.dest.join(&r.j.name)), done: r.j.status == Status::Done, gone: r.j.extracted,
        }).collect();
        all.extend(self.eng.view().rows.into_iter().map(|r| Item { at: (List::Mega, r.id), path: r.target, done: r.status == Status::Done, gone: r.extracted }));
        all.extend(self.torrents.view().rows.into_iter().map(|r| Item { at: (List::Torrents, r.j.id), path: PathBuf::new(), done: r.j.status.0 == Status::Done && !r.j.sharing, gone: r.j.extracted.is_some() }));
        all
    }

    /// Notices what has finished, for extracting it without being asked.
    fn manage(&self) {
        let mut seen: Option<HashSet<(List, u64)>> = None;
        while !self.stop.load(Ordering::Relaxed) {
            let items = self.items();
            let done: HashSet<_> = items.iter().filter(|i| i.done).map(|i| i.at).collect();
            if let (Some(seen), true) = (&seen, self.eng.with_settings(|s| s.extract)) {
                for i in items.iter().filter(|i| i.done && !i.gone && !seen.contains(&i.at)) {
                    if i.at.0 == List::Torrents {
                        if self.torrents.packed(i.at.1, true).is_some() {
                            self.add(i.at.0, i.at.1, None);
                        }
                    } else if is_archive(&name(&i.path)) && !self.waits(&items, i) {
                        self.add(i.at.0, i.at.1, None);
                    }
                }
            }
            seen = Some(done);
            {
                let mut t = self.lock();
                t.retain(|t| matches!(t.state, State::Running(_)) || items.iter().any(|i| i.at == t.at));
                self.eng.set_outside(3, t.iter().enumerate().map(|(n, t)| (n as u64, if matches!(t.state, State::Waiting | State::Running(_)) { Stage::Coming } else { Stage::Ended })).collect());
            }
            for _ in 0..5 {
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Whether other parts of the same archive are still to come.
    fn waits(&self, all: &[Item], i: &Item) -> bool {
        all.iter().any(|o| !o.done && o.at.0 == i.at.0 && o.at != i.at && o.path.parent() == i.path.parent() && together(&name(&o.path), &name(&i.path)))
    }

    /// Does the next task; false if there's none.
    fn next(&self) -> bool {
        let (at, password, cancel) = {
            let mut t = self.lock();
            let Some(t) = t.iter_mut().find(|t| t.state == State::Waiting) else { return false };
            t.state = State::Running(Progress::default());
            (t.at, t.password.clone(), t.cancel.clone())
        };
        let end = self.work(at, &password, &cancel);
        let mut t = self.lock();
        match end {
            Ok(()) | Err(Trouble::Cancelled) => t.retain(|t| t.at != at),
            Err(e) => if let Some(t) = t.iter_mut().find(|t| t.at == at) {
                t.state = if let Trouble::Failed(s) = e { State::Failed(s) } else { State::Password(!password.is_empty()) };
            },
        }
        true
    }

    fn work(&self, at: (List, u64), password: &str, cancel: &AtomicBool) -> Result<(), Trouble> {
        let gone = || Trouble::Failed("The file has gone".into());
        let archives = if at.0 == List::Torrents {
            // Nobody can be given what's about to be deleted.
            self.torrents.share(&[at.1], false);
            let t = std::time::Instant::now();
            while self.torrents.view().rows.iter().any(|r| r.j.id == at.1 && r.running) && t.elapsed() < Duration::from_secs(12) {
                std::thread::sleep(Duration::from_millis(50));
            }
            self.torrents.packed(at.1, false).ok_or_else(gone)?
        } else {
            let items = self.items();
            let i = items.iter().find(|i| i.at == at).filter(|i| i.done && !i.gone).ok_or_else(gone)?;
            if self.waits(&items, i) {
                return Err(Trouble::Failed("Other parts of this archive are still downloading".into()));
            }
            vec![i.path.clone()]
        };
        let (n, mut last, mut warning) = (archives.len(), None, None);
        for (k, path) in archives.iter().enumerate() {
            let a = find(path).map_err(Trouble::Failed)?;
            let own = Meter { spare: self.spare, ..Default::default() };
            let mut tries = vec![password.to_string()];
            if password.is_empty() {
                tries.extend(self.known.lock().unwrap().iter().rev().cloned());
            }
            let over = AtomicBool::new(false);
            let end = std::thread::scope(|s| {
                s.spawn(|| {
                    let (mut pace, mut before, mut t) = (Pace::default(), (0, 0), std::time::Instant::now());
                    while !over.load(Ordering::Relaxed) {
                        let (done, size) = (own.done.load(Ordering::Relaxed), own.size.load(Ordering::Relaxed));
                        let secs = t.elapsed().as_secs_f64();
                        let files = own.files();
                        if done < before.0 || size == 0 {
                            // Not begun yet, or once more with another password.
                            (pace, before, t) = (Pace::default(), (done, files.0), std::time::Instant::now());
                        } else if secs > 0.5 {
                            pace.add(done - before.0, files.0.saturating_sub(before.1), secs, (size - done.min(size), files.1.saturating_sub(files.0)));
                            (before, t) = ((done, files.0), std::time::Instant::now());
                        }
                        if let Some(t) = self.lock().iter_mut().find(|t| t.at == at) {
                            t.state = State::Running(Progress { done, size, speed: pace.speed(), at: (k + 1, n), files, left: pace.left().map(|s| s.round() as u64), still: pace.still() });
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
                let mut end = Err(Trouble::Password);
                for p in &tries {
                    let note = |d: &Path| _ = self.store.write(NOTE, &serde_json::to_vec(d).unwrap_or_default());
                    end = unpack(&a, p, &own, cancel, &note);
                    if end != Err(Trouble::Password) {
                        if end.is_ok() && !p.is_empty() {
                            let mut k = self.known.lock().unwrap();
                            k.retain(|x| x != p);
                            k.push(p.clone());
                        }
                        break;
                    }
                }
                over.store(true, Ordering::Relaxed);
                end
            });
            let _ = fs::remove_file(self.store.dir.join(NOTE));
            let d = end?;
            warning = warning.or(d.warning);
            match at.0 {
                List::Files => self.files.extracted(&a.all, &d.folder, warning.clone()),
                List::Mega => self.eng.extracted(&a.all, &d.folder),
                List::Torrents => {}
            }
            last = Some(d.folder);
        }
        if let (List::Torrents, Some(f)) = (at.0, last) {
            // With several, the folder they're all in says more.
            let to = if n > 1 { self.torrents.target(at.1).unwrap_or(f) } else { f };
            self.torrents.extracted(at.1, &to, warning);
        }
        Ok(())
    }
}

fn name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

impl Torrents {
    /// The archives in a finished torrent, by their first parts. With `mainly`
    /// only if they're what it's about, and not a few of many files.
    pub fn packed(&self, id: u64, mainly: bool) -> Option<Vec<PathBuf>> {
        let (j, i) = self.contents(id)?;
        if j.extracted.is_some() || j.status.0 != Status::Done {
            return None;
        }
        let mut first: Vec<(PathBuf, u32)> = vec![];
        let mut bytes = 0;
        for (n, f) in i.files.iter().enumerate().filter(|(n, f)| !f.pad && meta::wants(&j.prio, *n)) {
            let path = j.dest.join(i.path(n, &j.names));
            let base = name(&path);
            let Some((_, kind, part)) = parse(&base) else { continue };
            bytes += f.size;
            let alike = |o: &PathBuf| o.parent() == path.parent() && if matches!(kind, Kind::Tar | Kind::Seven) { false } else { together(&name(o), &base) };
            match first.iter_mut().find(|o| alike(&o.0)) {
                Some(o) if part < o.1 => *o = (path, part),
                Some(_) => {}
                None => first.push((path, part)),
            }
        }
        let main = first.len() <= 4 && bytes * 10 >= i.wanted(&j.prio) * 6;
        (!first.is_empty() && (main || !mainly)).then(|| first.into_iter().map(|f| f.0).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_archives_and_their_parts() {
        assert_eq!(parse("a.b.rar"), Some(("a.b", Kind::Rar, 0)));
        assert_eq!(parse("Show.r01"), Some(("Show", Kind::Rar, 2)));
        assert_eq!(parse("Game.Part02.RAR"), Some(("Game", Kind::RarPart, 2)));
        assert_eq!(parse("x.7z.003"), Some(("x", Kind::Split, 3)));
        assert_eq!(parse("src-1.2.tar.gz"), Some(("src-1.2", Kind::Tar, 0)));
        assert_eq!(parse("a.z01"), Some(("a", Kind::Zip, 1)));
        for n in ["a.txt", "a.jar", "b.docx", "movie.001", ".zip", "x.gz", "a.mp4", "a.s", "日.本", "a.é12", "a.é1", "é"] {
            assert_eq!(parse(n), None, "{n}");
        }
        assert!(together("a.rar", "A.r00") && !together("a.part1.rar", "a.rar") && !together("a.zip", "a.rar") && together("b.part1.rar", "b.part2.rar"));
    }

    #[test]
    fn says_what_went_wrong() {
        assert_eq!(complaint("\nERROR: x.7z.001\nx.7z\nOpen ERROR: Cannot open the file as [7z] archive\n\n\nERRORS:\nUnexpected end of archive\n"), "its end is missing");
        assert_eq!(complaint("\n something new \n\n"), "something new");
    }
}
