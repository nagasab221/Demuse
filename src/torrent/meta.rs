//! What's in a torrent, and where its files go. Nothing that's already there
//! is ever written over.

use super::native::{plain, Dict};
use crate::engine::numbered;
use crate::engine::store::safe_name;
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Debug, Default)]
pub struct File {
    /// With the torrent's folder, if it has one.
    pub path: String,
    pub size: u64,
    /// Where it begins in the whole.
    pub first: u64,
    /// Only fills a gap between files.
    pub pad: bool,
}

/// What a torrent file says, or as much as a magnet link does.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Info {
    pub v1: String,
    pub v2: String,
    pub name: String,
    pub magnet: String,
    pub trackers: Vec<String>,
    pub comment: String,
    pub private: bool,
    /// All files are in a folder of the torrent's.
    pub folder: bool,
    pub files: Vec<File>,
    pub piece: u64,
    pub pieces: u64,
}

impl Info {
    fn of(d: &Dict) -> Info {
        Info {
            v1: d.text("v1"),
            v2: d.text("v2"),
            name: d.text("name"),
            magnet: d.text("magnet"),
            trackers: texts(d, "trackers"),
            comment: d.text("comment"),
            private: d.on("private"),
            folder: d.on("folder"),
            files: d.dicts("files").map(|f| File { path: f.text("path"), size: f.many("size"), first: f.many("first"), pad: f.on("pad") }).collect(),
            piece: d.many("piece"),
            pieces: d.many("pieces"),
        }
    }

    pub fn read(torrent: &[u8]) -> Result<Info, String> {
        let i = plain("read", Dict::default().with("torrent", torrent.to_vec())).map(|d| Info::of(&d)).map_err(|_| "This isn't a torrent file, or it's damaged".to_string())?;
        if i.files.is_empty() { Err("There are no files in this torrent".into()) } else { Ok(i) }
    }

    pub fn magnet(link: &str) -> Result<Info, String> {
        let i = plain("magnet", Dict::default().with("link", link)).map(|d| Info::of(&d)).map_err(|_| "This magnet link is incomplete".to_string())?;
        Ok(i)
    }

    /// Whether it's the same torrent, however it was found.
    pub fn same(&self, v1: &str, v2: &str) -> bool {
        !v1.is_empty() && v1 == self.v1 || !v2.is_empty() && v2 == self.v2
    }

    pub fn total(&self) -> u64 {
        self.files.iter().filter(|f| !f.pad).map(|f| f.size).sum()
    }

    /// The bytes that are wanted with these priorities; all without any.
    pub fn wanted(&self, prio: &str) -> u64 {
        self.files.iter().enumerate().filter(|(i, f)| !f.pad && wants(prio, *i)).map(|(_, f)| f.size).sum()
    }

    /// Where a file is, below the folder it's saved to.
    pub fn path(&self, i: usize, names: &[(usize, String)]) -> String {
        names.iter().find(|n| n.0 == i).map_or_else(|| self.files[i].path.clone(), |n| n.1.clone())
    }

    /// The folder all its files are in, or its only file.
    pub fn root(&self, names: &[(usize, String)]) -> String {
        let i = self.files.iter().position(|f| !f.pad).unwrap_or(0);
        self.path(i, names).split('/').next().unwrap_or("").to_string()
    }
}

pub fn texts(d: &Dict, k: &str) -> Vec<String> {
    d.list(k).iter().filter_map(|v| if let super::native::Value::Bytes(b) = v { Some(String::from_utf8_lossy(b).into_owned()) } else { None }).collect()
}

/// Priorities are one digit for each file: 0 leaves it out, 1 is low, 4 is
/// normal and 7 high. Without any, everything is normal.
pub fn prio_of(prio: &str, i: usize) -> u8 {
    prio.as_bytes().get(i).map_or(4, |c| c - b'0')
}

pub fn wants(prio: &str, i: usize) -> bool {
    prio_of(prio, i) > 0
}

/// What's in the way of a torrent's files.
#[derive(PartialEq, Debug)]
pub enum There {
    Nothing,
    /// Files that could be its own, so they have to be checked.
    Maybe(Vec<usize>),
    /// Files that certainly aren't.
    Others,
}

/// Names that every drive can take, unless the file is there under its own.
pub fn safe_names(info: &Info, dest: &Path) -> Vec<(usize, String)> {
    info.files.iter().enumerate().filter(|(_, f)| !f.pad).filter_map(|(i, f)| {
        let safe = f.path.split('/').map(safe_name).collect::<Vec<_>>().join("/");
        (safe != f.path && !dest.join(&f.path).exists()).then_some((i, safe))
    }).collect()
}

pub fn there(info: &Info, names: &[(usize, String)], prio: &str, dest: &Path) -> There {
    let mut found = vec![];
    for (i, f) in info.files.iter().enumerate().filter(|(i, f)| !f.pad && wants(prio, *i)) {
        match std::fs::symlink_metadata(dest.join(info.path(i, names))) {
            // Too long, or not even a file.
            Ok(m) if !m.is_file() || m.len() > f.size => return There::Others,
            Ok(m) if m.len() > 0 => found.push(i),
            _ => {}
        }
    }
    if found.is_empty() { There::Nothing } else { There::Maybe(found) }
}

/// Other names for everything, so that nothing is in the way.
pub fn beside(info: &Info, names: &[(usize, String)], dest: &Path, taken: impl Fn(&str) -> bool) -> Vec<(usize, String)> {
    let root = info.root(names);
    let new = (2..).map(|n| if info.folder { format!("{root} ({n})") } else { numbered(&root, n) }).find(|r| !dest.join(r).exists() && !taken(r)).expect("some number is free");
    (0..info.files.len()).filter(|i| !info.files[*i].pad).map(|i| {
        let p = info.path(i, names);
        (i, match p.split_once('/') { Some((_, rest)) => format!("{new}/{rest}"), None => new.clone() })
    }).collect()
}

/// After a check: which of the files that were there aren't this torrent's.
/// `None` means none are its own.
pub fn strangers(info: &Info, names: &[(usize, String)], dest: &Path, found: &[usize], got: &[u64]) -> Option<Vec<usize>> {
    if found.iter().all(|i| got.get(*i).copied().unwrap_or(0) == 0) {
        // Space that was only set aside has nothing to lose.
        return if found.iter().all(|i| hollow(&dest.join(info.path(*i, names)))) { Some(vec![]) } else { None };
    }
    let whole = |i: usize| {
        let f = &info.files[i];
        let p = info.piece.max(1);
        f.first.div_ceil(p) * p + p <= f.first + f.size
    };
    Some(found.iter().copied().filter(|i| {
        let path = dest.join(info.path(*i, names));
        let long = std::fs::metadata(&path).map_or(0, |m| m.len());
        // A small one without a piece of its own can only be told by its size.
        got.get(*i).copied().unwrap_or(0) == 0 && !hollow(&path) && (whole(*i) || long != info.files[*i].size)
    }).collect())
}

/// Whether a file has a size but nothing in it yet.
fn hollow(p: &Path) -> bool {
    use std::io::Read;
    let Ok(m) = std::fs::metadata(p) else { return true };
    if crate::sys::unwritten(p) {
        return true;
    }
    // Written out as zeros by a program that reserves space. A look at its
    // beginning, middle and end does.
    let Ok(f) = std::fs::File::open(p) else { return false };
    let mut buf = [0u8; 65536];
    [0, m.len() / 2, m.len().saturating_sub(65536)].iter().all(|at| {
        use crate::sys::FileExt;
        f.read_at(&mut buf, *at).is_ok_and(|n| buf[..n].iter().all(|b| *b == 0))
    }) && m.len() > 1 << 20 && {
        let mut f = std::io::BufReader::with_capacity(1 << 20, &f);
        let mut b = vec![0u8; 1 << 20];
        loop {
            match f.read(&mut b) {
                Ok(0) => break true,
                Ok(n) if b[..n].iter().all(|x| *x == 0) => {}
                _ => break false,
            }
        }
    }
}

/// A name for a single file next to one that's in the way.
pub fn aside(path: &str, dest: &Path) -> String {
    let (dir, name) = path.rsplit_once('/').map_or((String::new(), path), |(d, n)| (format!("{d}/"), n));
    (2..).map(|n| format!("{dir}{}", numbered(name, n))).find(|p| !dest.join(p).exists()).expect("some number is free")
}

/// Every file with where it is on the disk.
pub fn places(info: &Info, names: &[(usize, String)], prio: &str, dest: &Path) -> Vec<PathBuf> {
    (0..info.files.len()).filter(|i| !info.files[*i].pad && wants(prio, *i)).map(|i| info.path(i, names)).filter(|p| !p.split('/').any(|c| c == "..")).map(|p| dest.join(p)).collect()
}

/// Moves files from one folder to another, keeping the folders they're in.
/// `tick` hears how many bytes were copied, and says whether to go on.
pub fn relocate(all: &[(PathBuf, PathBuf)], tick: &mut dyn FnMut(u64) -> bool) -> std::io::Result<()> {
    use std::io::{Read, Write};
    for (from, to) in all.iter().filter(|(f, _)| f.exists()) {
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d)?;
        }
        if to.exists() {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "There's a file with that name already"));
        }
        if crate::sys::rename(from.as_ref(), to.as_ref()).is_ok() {
            continue;
        }
        // Another drive: a whole copy first, then the old one goes.
        let part = to.with_file_name(format!("{}.moving", to.file_name().unwrap_or_default().to_string_lossy()));
        let mut copy = || -> std::io::Result<()> {
            let (mut a, mut b) = (std::fs::File::open(from)?, std::fs::File::create(&part)?);
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = a.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                b.write_all(&buf[..n])?;
                if !tick(n as u64) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
            }
            b.sync_all()?;
            crate::sys::rename(part.as_ref(), to.as_ref())
        };
        if let Err(e) = copy() {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        std::fs::remove_file(from)?;
    }
    Ok(())
}

/// Removes the folders these files were in, as far as they're empty now.
pub fn sweep(files: &[PathBuf], dest: &Path) {
    let mut dirs: Vec<&Path> = files.iter().flat_map(|f| f.ancestors().skip(1).take_while(|d| *d != dest && d.starts_with(dest))).collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    dirs.iter().for_each(|d| _ = std::fs::remove_dir(d));
}

/// Trackers open to every torrent. A torrent without any of its own is found
/// far sooner through them. Chosen by what they answered on 2026-12-23
/// and by how long they've been around.
pub const PUBLIC: [&str; 10] = [
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://explodie.org:6969/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.qu.ax:6969/announce",
    "udp://tracker-udp.gbitt.info:80/announce",
    "udp://open.tracker.cl:1337/announce",
    "udp://tracker.dler.org:6969/announce",
];

/// What every torrent that isn't private asks, besides its own.
pub fn for_all(s: &crate::engine::store::Settings) -> Vec<String> {
    let mut all = trackers(&s.torrent_trackers);
    if s.torrent_public {
        all.extend(PUBLIC.iter().map(|t| t.to_string()).filter(|t| !trackers(&s.torrent_trackers).contains(t)));
    }
    all
}

/// Links to trackers out of any text.
pub fn trackers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for w in text.split(|c: char| c.is_whitespace() || c == ',') {
        let ok = ["http://", "https://", "udp://", "ws://", "wss://"].iter().any(|s| w.starts_with(s) && w.len() > s.len() + 3);
        if ok && !out.iter().any(|o| o == w) {
            out.push(w.into());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        let f = |path: &str, size, first| File { path: path.into(), size, first, pad: false };
        Info { folder: true, piece: 100, files: vec![f("T/a.bin", 1000, 0), f("T/sub/b?.bin", 30, 1000), f("T/c.bin", 500, 1030)], ..Default::default() }
    }

    #[test]
    fn public_trackers_unless_turned_off() {
        let mut s = crate::engine::store::Settings { torrent_trackers: format!("udp://mine.example:1/announce {}", PUBLIC[0]), ..Default::default() };
        let all = for_all(&s);
        assert!(all.len() == PUBLIC.len() + 1 && all[0] == "udp://mine.example:1/announce");
        assert_eq!(trackers(&PUBLIC.join(" ")), PUBLIC);
        s.torrent_public = false;
        assert_eq!(for_all(&s).len(), 2);
    }

    #[test]
    fn nothing_that_is_there_gets_in_danger() {
        let dir = std::env::temp_dir().join(format!("demuse-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("T/sub")).unwrap();
        let i = info();
        let names = safe_names(&i, &dir);
        assert_eq!(names, [(1, "T/sub/b_.bin".to_string())]);
        assert_eq!(there(&i, &names, "", &dir), There::Nothing);
        std::fs::write(dir.join("T/a.bin"), vec![1; 1000]).unwrap();
        std::fs::write(dir.join("T/sub/b_.bin"), vec![1; 30]).unwrap();
        assert_eq!(there(&i, &names, "", &dir), There::Maybe(vec![0, 1]));
        assert_eq!(there(&i, &names, "044", &dir), There::Maybe(vec![1]), "what's left out doesn't matter");
        // None of it is this torrent's.
        assert_eq!(strangers(&i, &names, &dir, &[0, 1], &[0, 0, 0]), None);
        // The first is; the second is too small to tell, but has the right size.
        assert_eq!(strangers(&i, &names, &dir, &[0, 1], &[900, 0, 0]), Some(vec![]));
        std::fs::write(dir.join("T/sub/b_.bin"), "note").unwrap();
        assert_eq!(strangers(&i, &names, &dir, &[0, 1], &[900, 0, 0]), Some(vec![1]));
        assert_eq!(aside("T/sub/b_.bin", &dir), "T/sub/b_ (2).bin");
        std::fs::write(dir.join("T/c.bin"), vec![1; 501]).unwrap();
        assert_eq!(there(&i, &names, "", &dir), There::Others);
        std::fs::create_dir_all(dir.join("T (2)")).unwrap();
        let other = beside(&i, &names, &dir, |r| r == "T (3)");
        assert_eq!(other[1], (1, "T (4)/sub/b_.bin".to_string()));
        assert_eq!(i.root(&other), "T (4)");
        // Moving takes the files along, and only their folders go.
        std::fs::write(dir.join("T/mine.txt"), "x").unwrap();
        let all: Vec<_> = places(&i, &names, "440", &dir).into_iter().map(|p| (p.clone(), dir.join("new").join(p.strip_prefix(&dir).unwrap()))).collect();
        relocate(&all, &mut |_| true).unwrap();
        sweep(&all.iter().map(|a| a.0.clone()).collect::<Vec<_>>(), &dir);
        assert!(dir.join("new/T/sub/b_.bin").exists() && dir.join("T/mine.txt").exists() && !dir.join("T/sub").exists());
        assert!(relocate(&[(dir.join("T/mine.txt"), dir.join("new/T/a.bin"))], &mut |_| true).is_err() && dir.join("T/mine.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_trackers_out_of_text() {
        assert_eq!(trackers("udp://a.b:1/announce\n\nhttps://c.d/announce, nonsense udp://a.b:1/announce ftp://x.y"), ["udp://a.b:1/announce", "https://c.d/announce"]);
    }
}
