//! Playing a file while it's still downloading. The player gets it from a
//! small server on this computer, which waits for the parts that aren't there
//! yet and has those fetched first, wherever the player jumps to.

use super::meta::wants;
use super::{Dict, Mode, Torrents};
use crate::engine::spawn;
use crate::sys::FileExt;
use crate::engine::store::Status;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(not(windows))]
use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// How far ahead of the player everything is urgent. What's after that comes in
/// order.
const AHEAD: u64 = 2 << 20;

#[derive(Default)]
pub struct Server {
    port: Mutex<Option<u16>>,
    /// What a secret in the address stands for: a torrent and one of its files.
    open: Mutex<HashMap<String, (u64, usize)>>,
}

const KINDS: [(&str, &str); 18] = [
    ("mkv", "video/x-matroska"), ("mp4", "video/mp4"), ("m4v", "video/mp4"), ("webm", "video/webm"), ("avi", "video/x-msvideo"), ("mov", "video/quicktime"), ("wmv", "video/x-ms-wmv"), ("mpg", "video/mpeg"), ("mpeg", "video/mpeg"),
    ("ts", "video/mp2t"), ("m2ts", "video/mp2t"), ("flv", "video/x-flv"), ("ogv", "video/ogg"),
    ("mp3", "audio/mpeg"), ("flac", "audio/flac"), ("m4a", "audio/mp4"), ("ogg", "audio/ogg"), ("opus", "audio/ogg"),
];

/// What kind of film or music it is, if any.
pub fn kind(name: &str) -> Option<&'static str> {
    let e = name.rsplit_once('.')?.1.to_lowercase();
    KINDS.iter().find(|k| k.0 == e).map(|k| k.1)
}

#[cfg(not(windows))]
fn find_entry(id: &str) -> Option<String> {
    let home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into());
    std::iter::once(home).chain(dirs.split(':').map(PathBuf::from)).find_map(|d| std::fs::read_to_string(d.join("applications").join(id)).ok())
}

/// The command of a program's menu entry, with a link in its place.
#[cfg(not(windows))]
fn command(entry: &str, link: &str) -> Option<Vec<String>> {
    let exec = entry.lines().skip_while(|l| l.trim() != "[Desktop Entry]").find_map(|l| l.strip_prefix("Exec="))?;
    let (mut out, mut word, mut quoted, mut any) = (vec![], String::new(), false, false);
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        match c {
            '"' => (quoted, any) = (!quoted, true),
            '\\' if quoted => word.extend(it.next()),
            c if c.is_whitespace() && !quoted => {
                if any || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        out.push(word);
    }
    let mut put = false;
    let mut cmd: Vec<String> = out.into_iter().filter_map(|w| match w.as_str() {
        "%u" | "%U" | "%f" | "%F" => {
            put = true;
            Some(link.to_string())
        }
        w if w.len() == 2 && w.starts_with('%') => None,
        w => Some(w.replace("%%", "%")),
    }).collect();
    if !put {
        cmd.push(link.into());
    }
    Some(cmd).filter(|c| c.len() > 1)
}

/// Opens a link with the program that's set for this kind of file.
#[cfg(not(windows))]
fn launch(link: &str, kind: &str) -> Result<(), String> {
    let id = Command::new("xdg-mime").args(["query", "default", kind]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let own = (!id.is_empty()).then(|| find_entry(&id)).flatten().and_then(|e| command(&e, link));
    let rest = ["mpv", "vlc", "celluloid", "haruna"].map(|p| vec![p.to_string(), link.to_string()]);
    for c in own.into_iter().chain(rest) {
        let run = Command::new(&c[0]).args(&c[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = run {
            spawn("player", move || _ = child.wait());
            return Ok(());
        }
    }
    Err("There's no program for playing this. mpv or VLC would do".into())
}

/// The same on Windows, which goes by a file's ending.
#[cfg(windows)]
fn launch(link: &str, _: &str) -> Result<(), String> {
    if crate::sys::play(link, link.rsplit('.').next().unwrap_or("mp4")) { Ok(()) } else { Err("There's no program for playing this. VLC would do".into()) }
}

impl Torrents {
    /// The file of a torrent that's most likely meant to be played.
    pub fn film(&self, id: u64) -> Option<usize> {
        let (j, i) = self.contents(id)?;
        i.files.iter().enumerate().filter(|(n, f)| wants(&j.prio, *n) && kind(&f.path).is_some()).max_by_key(|(_, f)| f.size).map(|f| f.0)
    }

    /// Plays a file as soon as its beginning is there. `None` for the largest.
    pub fn play(self: &Arc<Self>, id: u64, file: Option<usize>) -> Result<(), String> {
        let file = file.or_else(|| self.film(id)).ok_or("There's nothing to play in this torrent")?;
        let link = self.link(id, file)?;
        let (_, info) = self.contents(id).ok_or("It isn't on the list any more")?;
        let k = kind(&info.files[file].path).unwrap_or("video/mp4");
        let me = self.clone();
        spawn("play", move || {
            // The beginning, and the end, where some films keep their index.
            let f = &info.files[file];
            let piece = info.piece.max(1);
            let span = |a: u64, b: u64| (f.first + a.min(f.size.saturating_sub(1))) / piece..=(f.first + b.min(f.size).saturating_sub(1)) / piece;
            let need: Vec<u64> = span(0, 5 << 20).chain(span(f.size.saturating_sub(1 << 20), f.size)).collect();
            let t = Instant::now();
            loop {
                let have = need.iter().filter(|p| me.have(id, **p)).count();
                let wanted = {
                    let mut g = me.lock();
                    let Some(s) = g.jobs.iter_mut().find(|s| s.j.id == id) else { return };
                    let on = s.playing.is_some_and(|p| p.0 == file) && !matches!(s.j.status.0, Status::Paused | Status::Failed);
                    s.playing = s.playing.filter(|_| on).map(|p| (p.0, (have < need.len()).then_some((have * 100 / need.len()) as u32)));
                    on
                };
                if !wanted || me.stop.load(Ordering::Relaxed) || t.elapsed() > Duration::from_secs(3600) {
                    return;
                }
                if have == need.len() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            if let Err(e) = launch(&link, k) {
                me.eng.notify(e);
            }
        });
        Ok(())
    }

    /// Where a player can get a file from. Its download starts if it hasn't.
    pub fn link(self: &Arc<Self>, id: u64, file: usize) -> Result<String, String> {
        let (j, info) = self.contents(id).ok_or("What's in this torrent isn't known yet")?;
        let f = info.files.get(file).ok_or("There's no such file")?;
        if !wants(&j.prio, file) {
            let all: String = (0..info.files.len()).map(|i| if i == file { '4' } else { (b'0' + super::prio_of(&j.prio, i)) as char }).collect();
            self.choose(id, &all);
        }
        self.with(&[id], |s, ses| {
            if s.j.status.0 != Status::Done {
                s.playing = Some((file, Some(0)));
                if matches!(s.j.status.0, Status::Paused | Status::Failed | Status::Queued) {
                    // It doesn't have to wait for its turn.
                    (s.j.status.0, s.j.error, s.after, s.fed) = (Status::Active, None, None, Instant::now());
                }
                if let (Mode::Run, Some(x)) = (&s.mode, ses) {
                    let _ = x.ask("play", Dict::default().with("id", id).with("file", file));
                }
            } else {
                s.playing = Some((file, None));
            }
        });
        let port = self.serve().map_err(|e| format!("Can't play it: {e}"))?;
        let key: String = (0..24).map(|_| fastrand::alphanumeric()).collect();
        self.server.open.lock().unwrap().insert(key.clone(), (id, file));
        let name: String = f.path.rsplit('/').next().unwrap_or("film").chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).collect();
        Ok(format!("http://127.0.0.1:{port}/{key}/{name}"))
    }

    fn serve(self: &Arc<Self>) -> io::Result<u16> {
        let mut port = self.server.port.lock().unwrap();
        if let Some(p) = *port {
            return Ok(p);
        }
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        let p = l.local_addr()?.port();
        *port = Some(p);
        let weak: Weak<Torrents> = Arc::downgrade(self);
        spawn("stream", move || {
            for s in l.incoming().flatten() {
                let Some(me) = weak.upgrade() else { break };
                spawn("stream", move || _ = me.answer(s));
            }
        });
        Ok(p)
    }

    fn have(&self, id: u64, piece: u64) -> bool {
        let (ses, ready) = {
            let g = self.lock();
            let Some(s) = g.jobs.iter().find(|s| s.j.id == id) else { return false };
            if s.j.status.0 == Status::Done {
                return true;
            }
            (g.session.clone(), s.mode == Mode::Run && s.checking.is_none())
        };
        ready && ses.and_then(|s| s.ask("have", Dict::default().with("id", id).with("piece", piece)).ok()).is_some_and(|d| d.on("have"))
    }

    fn answer(&self, mut s: TcpStream) -> io::Result<()> {
        s.set_read_timeout(Some(Duration::from_secs(20)))?;
        let mut head = vec![];
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16 * 1024 || s.read(&mut b)? == 0 {
                return Ok(());
            }
            head.push(b[0]);
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let mut first = text.lines().next().unwrap_or("").split(' ');
        let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
        let found = path.split('/').nth(1).and_then(|k| self.server.open.lock().unwrap().get(k).copied());
        let Some((id, file)) = found.filter(|_| matches!(method, "GET" | "HEAD")) else {
            return s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        let Some((j, info)) = self.contents(id) else { return Ok(()) };
        let f = &info.files[file];
        let range = text.lines().find_map(|l| l.split_once(':').filter(|h| h.0.eq_ignore_ascii_case("range")).and_then(|h| h.1.trim().strip_prefix("bytes=").map(String::from)));
        let (from, to) = match range.as_deref().and_then(|r| r.split_once('-')) {
            Some(("", n)) => (f.size.saturating_sub(n.parse().unwrap_or(0)), f.size),
            Some((a, b)) => (a.parse().unwrap_or(0), b.parse::<u64>().map_or(f.size, |b| (b + 1).min(f.size))),
            None => (0, f.size),
        };
        if from >= to {
            return s.write_all(format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", f.size).as_bytes());
        }
        let status = if range.is_some() { format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{}", to - 1, f.size) } else { "200 OK".into() };
        write!(s, "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", kind(&f.path).unwrap_or("application/octet-stream"), to - from)?;
        if method == "HEAD" {
            return Ok(());
        }
        let path = j.dest.join(info.path(file, &j.names));
        let (mut at, mut open, piece) = (from, None, info.piece.max(1));
        let mut buf = vec![0u8; 256 * 1024];
        let last = (f.first + f.size.max(1) - 1) / piece;
        while at < to {
            let n = (f.first + at) / piece;
            self.wait_for(id, n, (AHEAD / piece).max(2).min(last + 1 - n), last, &s)?;
            let end = ((n + 1) * piece - f.first).min(to);
            let file = match &open {
                Some(f) => f,
                None => open.insert(std::fs::File::open(&path)?),
            };
            while at < end {
                let want = ((end - at) as usize).min(buf.len());
                let got = file.read_at(&mut buf[..want], at)?;
                if got == 0 {
                    return Ok(());
                }
                s.write_all(&buf[..got])?;
                at += got as u64;
            }
        }
        Ok(())
    }

    /// Returns once a piece is there, or with an error if nobody waits for it
    /// any more.
    fn wait_for(&self, id: u64, piece: u64, ahead: u64, last: u64, s: &TcpStream) -> io::Result<()> {
        let mut asked = None::<Instant>;
        while !self.have(id, piece) {
            if self.stop.load(Ordering::Relaxed) || !self.lock().jobs.iter().any(|s| s.j.id == id) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if asked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                let ses = self.lock().session.clone();
                // One that's only just starting isn't known there yet.
                if ses.is_some_and(|x| x.ask("need", Dict::default().with("id", id).with("from", piece).with("n", ahead).with("last", last)).is_ok()) {
                    asked = Some(Instant::now());
                }
            }
            s.set_read_timeout(Some(Duration::from_millis(60)))?;
            if matches!(s.peek(&mut [0u8; 1]), Ok(0)) {
                // The player jumped somewhere else, so this can wait. Whoever
                // else is reading asks again soon.
                let ses = self.lock().session.clone();
                if let Some(x) = ses {
                    let _ = x.ask("need", Dict::default().with("id", id).with("clear", true));
                }
                return Err(io::ErrorKind::BrokenPipe.into());
            }
        }
        Ok(())
    }
}

/// Opens a finished file or folder with whatever is set for it.
pub use crate::sys::open;

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn menu_entries_become_commands() {
        let c = |e: &str| command(&format!("[Desktop Entry]\nName=x\nExec={e}\n"), "http://x");
        assert_eq!(c("mpv --player-operation-mode=pseudo-gui -- %U").unwrap(), ["mpv", "--player-operation-mode=pseudo-gui", "--", "http://x"]);
        assert_eq!(c("\"/opt/my player/vlc\" --started-from-file %U %i").unwrap(), ["/opt/my player/vlc", "--started-from-file", "http://x"]);
        assert_eq!(c("haruna").unwrap(), ["haruna", "http://x"]);
        assert_eq!(command("Name=x", "http://x"), None);
        assert_eq!((kind("a.MKV"), kind("a.txt")), (Some("video/x-matroska"), None));
    }
}
