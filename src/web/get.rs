//! Fetching one file: over several connections where the server allows it, or
//! else from its start, past whatever is there already.

use super::http::{self, Address, Session};
use super::{drive, Trouble};
use crate::engine::blocks::{Blocks, BLOCK, WORTH};
use crate::engine::limiter::Limiter;
use crate::net::{NetError, Patience};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// More connections than one per this much bring nothing.
const EACH: u64 = 1 << 20;
/// How much is compared at each spot.
const PIECE: usize = WORTH as usize;

/// What a link leads to, as its server describes it.
#[derive(Clone)]
pub struct Source {
    pub at: Address,
    pub name: String,
    pub size: Option<u64>,
    /// Where it begins, and how much there is around it, if it's only a piece
    /// of what's at the link.
    pub from: u64,
    pub whole: Option<u64>,
    /// Any part of it can be asked for.
    pub ranges: bool,
    /// Changes whenever the file does.
    pub mark: Option<String>,
    /// `md5:…` or `sha256:…` in hex.
    pub sum: Option<String>,
    /// A web page, not a file.
    pub page: bool,
    /// It's HTML, but meant as a file.
    pub html: bool,
    pub session: Arc<Session>,
}

impl Source {
    /// Asks for a part of it.
    pub fn ask(&self, conn: &mut Option<crate::net::Conn>, from: u64, to: u64, p: Patience) -> Result<crate::net::Head, NetError> {
        self.session.part(conn, &self.at, self.from + from, self.from + to, p)
    }
}

/// Finds out what's at a link.
pub fn resolve(s: &Arc<Session>, link: &str, p: Patience) -> Result<Source, Trouble> {
    let at = drive::place(link);
    let (target, early) = match &at {
        Some(drive::Place::Folder(..)) => return Err(Trouble::Final("That's a folder, not a file".into())),
        Some(at) => drive::source(s, at, p)?,
        None => (link.to_string(), None),
    };
    let mut r = match early {
        Some(r) => r,
        None => s.open(&target, Some((0, 0)), p)?,
    };
    // Some stumble over the question for a part, and an empty file has none.
    if matches!(r.head.status, 400 | 405 | 416 | 500 | 501) {
        r = s.open(&target, None, p)?;
    }
    let h = &r.head;
    let refused = |code: u16| Trouble::Final(format!("The site doesn't hand this out (error {code})"));
    match h.status {
        200 | 206 => {}
        401 | 407 => return Err(Trouble::Login),
        403 => return Err(Trouble::Refused),
        404 | 410 => return Err(Trouble::Stale("There's nothing at this link any more".into())),
        408 | 429 | 500..=599 => return Err(busy(h)),
        s => return Err(refused(s)),
    }
    let part = http::content_range(h).filter(|r| h.status == 206 && r.0 == 0);
    let kind = h.get("content-type").unwrap_or("").to_ascii_lowercase();
    let kept = h.get("content-disposition").is_some_and(|d| d.trim_start().to_ascii_lowercase().starts_with("attachment") || http::disposition(d).is_some());
    let page = ["text/html", "application/xhtml", "mpegurl", "dash+xml"].iter().any(|k| kind.contains(k));
    if at.is_some() && !kept && kind.contains("text/html") {
        return Err(instead());
    }
    let ready = part.is_some() && r.conn.read_all(h, 64, p).is_ok();
    let src = Source {
        html: kind.contains("text/html"),
        name: http::name(h, link, &r.at),
        size: match part {
            Some((_, _, all)) => all,
            None if h.status == 206 => None,
            None => h.length,
        },
        from: 0,
        whole: None,
        ranges: part.is_some_and(|p| p.2.is_some()),
        mark: h.get("etag").filter(|e| !e.starts_with("W/")).or(h.get("last-modified")).map(String::from),
        sum: r.sum.clone().or_else(|| sum(|k| h.get(k), h.status == 206)),
        page: page && !kept && at.is_none(),
        at: r.at,
        session: s.clone(),
    };
    if ready {
        http::keep(r.conn);
    }
    Ok(src)
}

/// Sites answer with a page for people when something is wrong. What it is
/// comes out when the link is looked at again.
fn instead() -> Trouble {
    Trouble::Passing("The site sent a web page instead of the file".into(), None)
}

/// The same, with what the page says if that's known.
fn why(at: &Address, conn: &mut crate::net::Conn, h: &crate::net::Head, p: Patience) -> Trouble {
    let google = [".google.com", ".googleusercontent.com"].iter().any(|g| at.url.host.ends_with(g));
    conn.read_all(h, 1 << 20, p).ok().filter(|_| google).and_then(|b| drive::quota(&String::from_utf8_lossy(&b))).unwrap_or_else(instead)
}

fn busy(h: &crate::net::Head) -> Trouble {
    Trouble::Passing(if h.status == 429 { "The site asks to slow down".into() } else { format!("The site has trouble of its own (error {})", h.status) }, http::retry_after(h))
}

/// A checksum of the whole file, if the server gives one that can be trusted.
fn sum<'a>(get: impl Fn(&str) -> Option<&'a str>, part: bool) -> Option<String> {
    use base64::Engine;
    let hex = |kind: &str, len: usize, v: &str| {
        let b = base64::engine::general_purpose::STANDARD.decode(v.trim().trim_matches(':')).ok().filter(|b| b.len() == len)?;
        Some(format!("{kind}:{}", b.iter().map(|b| format!("{b:02x}")).collect::<String>()))
    };
    let of = |field: &str, name: &str, kind: &str, len: usize| {
        get(field)?.split(',').find_map(|p| p.trim().split_once('=').filter(|(k, _)| k.eq_ignore_ascii_case(name)).and_then(|(_, v)| hex(kind, len, v)))
    };
    if get("x-goog-stored-content-encoding").is_some_and(|e| e != "identity") || get("content-encoding").is_some_and(|e| e != "identity") {
        return None;
    }
    None.or_else(|| of("repr-digest", "sha-256", "sha256", 32))
        .or_else(|| of("digest", "sha-256", "sha256", 32))
        .or_else(|| of("x-goog-hash", "md5", "md5", 16))
        .or_else(|| get("x-ms-blob-content-md5").and_then(|v| hex("md5", 16, v)))
        // On a part, this one is only about that part.
        .or_else(|| get("content-md5").filter(|_| !part).and_then(|v| hex("md5", 16, v)))
}

/// Whether a file has this checksum; `None` if it was cancelled.
pub fn matches(f: &File, sum: &str, cancel: &AtomicBool) -> io::Result<Option<bool>> {
    use sha2::Digest;
    let (kind, want) = sum.split_once(':').unwrap_or(("", ""));
    let (mut md5, mut sha) = (md5::Md5::new(), sha2::Sha256::new());
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = f.read_at(&mut buf, at)?;
        if n == 0 {
            break;
        }
        if kind == "md5" { md5.update(&buf[..n]) } else { sha.update(&buf[..n]) }
        at += n as u64;
    }
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok(Some(want == if kind == "md5" { hex(&md5.finalize()) } else { hex(&sha.finalize()) }))
}

/// What's there of a file.
pub struct Part {
    pub file: File,
    /// 0 while it isn't known.
    pub size: u64,
    pub blocks: Mutex<Blocks>,
    /// Without a size: how many blocks are there from the start on.
    pub first: AtomicU64,
    /// How much has come of the next block, when it's fetched from the start.
    pub came: AtomicU64,
    /// Something came since progress was last saved.
    pub dirty: AtomicBool,
}

impl Part {
    fn has(&self, block: u64) -> bool {
        if self.size == 0 { block < self.first.load(Ordering::Relaxed) } else { self.blocks.lock().unwrap().has(block as usize) }
    }

    fn mark(&self, block: u64) {
        if self.size == 0 {
            self.first.fetch_max(block + 1, Ordering::Relaxed);
        } else {
            self.blocks.lock().unwrap().finish(0, block as usize, Instant::now());
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn done(&self) -> u64 {
        if self.size == 0 { self.first.load(Ordering::Relaxed) * BLOCK } else { self.blocks.lock().unwrap().done_bytes(self.size) }
    }

    /// How much is left when it breaks off now: with the beginnings of blocks,
    /// where it can be gone on with.
    pub fn kept(&self) -> u64 {
        if self.size == 0 { self.done() } else { self.blocks.lock().unwrap().shown_bytes(self.size) }
    }

    /// Everything that has come, for showing it.
    pub fn shown(&self) -> u64 {
        let n = self.kept() + self.came.load(Ordering::Relaxed);
        if self.size == 0 { n } else { n.min(self.size) }
    }

    fn complete(&self) -> bool {
        self.size > 0 && self.blocks.lock().unwrap().complete()
    }

    /// Blocks that are there, a few from all over.
    fn some(&self) -> Vec<u64> {
        let all: Vec<u64> = if self.size == 0 {
            (0..self.first.load(Ordering::Relaxed)).collect()
        } else {
            let b = self.blocks.lock().unwrap();
            (0..b.len()).filter(|i| b.has(*i) || b.begun(*i) >= PIECE as u64).map(|i| i as u64).collect()
        };
        let mut some: Vec<u64> = match all.len() {
            0 => vec![],
            n => (0..6).map(|i| all[(n - 1) * i / 5]).collect(),
        };
        some.dedup();
        some
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Same {
    Yes,
    No,
    /// Nothing there to compare, or nothing that tells.
    Unclear,
}

/// Whether a link gives the file that a part is of.
pub fn compare(part: &Part, src: &Source, p: Patience) -> Result<Same, Trouble> {
    if part.size > 0 && src.size.is_some_and(|s| s != part.size) {
        return Ok(Same::No);
    }
    let mut told = false;
    let mut conn = None;
    let spots = part.some();
    // Without ranges only the start can be had without fetching it all.
    let spots = if src.ranges { &spots[..] } else { &spots[..spots.len().min(1)] };
    for b in spots {
        let from = b * BLOCK;
        if !src.ranges && from > 0 {
            break;
        }
        let len = if part.size > 0 { PIECE.min((part.size - from) as usize) } else { PIECE };
        let (mut mine, mut theirs) = (vec![0; len], vec![0; len]);
        part.file.read_exact_at(&mut mine, from).map_err(|e| Trouble::Final(format!("Can't read the unfinished file: {e}")))?;
        let head = if src.ranges {
            let h = src.ask(&mut conn, from, from + len as u64 - 1, p).map_err(http::unreachable)?;
            if h.status != 206 {
                return Ok(Same::Unclear);
            }
            h
        } else {
            let r = src.session.open(&src.at.text(), None, p)?;
            conn = Some(r.conn);
            r.head
        };
        let mut n = 0;
        while n < len {
            match conn.as_mut().expect("open").read_on(&head, &mut theirs[n..], p).map_err(http::unreachable)? {
                0 => return Ok(Same::No),
                k => n += k,
            }
        }
        if mine != theirs {
            return Ok(Same::No);
        }
        // Rows of the same byte look alike in any file.
        told |= mine.iter().any(|x| *x != mine[0]);
    }
    Ok(if told { Same::Yes } else { Same::Unclear })
}

/// Back to nothing in the end, however that comes about.
struct Reset<'a>(&'a AtomicU64);

impl Drop for Reset<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// One go at a file.
pub struct Go<'a> {
    pub part: &'a Part,
    pub src: &'a Source,
    pub conns: usize,
    pub limiter: &'a Limiter,
    /// Set from outside to end it.
    pub cancel: &'a AtomicBool,
    pub received: &'a AtomicU64,
    /// While what's there is fetched again to get past it: how far, in percent.
    pub again: &'a AtomicU32,
    /// Called now and then, to save how far it is.
    pub save: &'a (dyn Fn() + Sync),
}

/// The server answers a question for a part with the whole file.
const WHOLE: &str = "whole";

impl Go<'_> {
    pub fn run(&self) -> Result<(), Trouble> {
        if self.part.complete() {
            return Ok(());
        }
        if self.src.ranges && self.part.size > 0 {
            match self.watched(|stop| self.side_by_side(stop)) {
                Err(Trouble::Final(w)) if w == WHOLE && self.src.whole.is_some() => return Err(Trouble::Final("The site only hands out the whole ZIP now".into())),
                Err(Trouble::Final(w)) if w == WHOLE => {}
                end => return end,
            }
        }
        self.watched(|stop| self.from_the_start(stop))
    }

    /// Ends `f` early when the internet goes away: waiting for an answer until
    /// it's clear that none comes takes much longer.
    fn watched(&self, f: impl FnOnce(&AtomicBool) -> Result<(), Trouble>) -> Result<(), Trouble> {
        let (stop, over, gone) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                let (mut last, mut since) = (0, Instant::now());
                while !over.load(Ordering::Relaxed) {
                    let now = self.received.load(Ordering::Relaxed);
                    if now != last {
                        (last, since) = (now, Instant::now());
                    }
                    if since.elapsed() > Duration::from_secs(6) && !crate::net::online() {
                        gone.store(true, Ordering::Relaxed);
                    }
                    if self.cancel.load(Ordering::Relaxed) || gone.load(Ordering::Relaxed) {
                        stop.store(true, Ordering::Relaxed);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
            });
            let r = f(&stop);
            over.store(true, Ordering::Relaxed);
            r
        });
        match r {
            Err(Trouble::Cancelled) if gone.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) => Err(Trouble::Passing(crate::net::offline().into(), None)),
            r => r,
        }
    }

    fn side_by_side(&self, halt: &AtomicBool) -> Result<(), Trouble> {
        let left = self.part.size - self.part.done();
        let most = ((left / EACH) as usize + 1).min(self.conns.max(1));
        // Lowered when the server doesn't take that many.
        let (room, busy) = (AtomicUsize::new(most), AtomicUsize::new(0));
        let (stop, works) = (AtomicBool::new(false), AtomicBool::new(false));
        let last: Mutex<Option<Trouble>> = Mutex::new(None);
        std::thread::scope(|s| {
            let (mut saved, mut grown) = (Instant::now(), Instant::now());
            let end = loop {
                if halt.load(Ordering::Relaxed) {
                    break Err(Trouble::Cancelled);
                }
                if self.part.complete() {
                    break Ok(());
                }
                let n = busy.load(Ordering::Relaxed);
                if let Some(t) = last.lock().unwrap().take_if(|t| n == 0 || matches!(t, Trouble::Final(_) | Trouble::Changed(_))) {
                    break Err(t);
                }
                // The first one shows whether it works at all.
                let room_now = if self.limiter.snail() { 1 } else { room.load(Ordering::Relaxed) };
                if n < room_now && (n == 0 || works.load(Ordering::Relaxed)) && self.part.blocks.lock().unwrap().has_work(Instant::now()) {
                    busy.fetch_add(1, Ordering::Relaxed);
                    let (room, busy, stop, works, last) = (&room, &busy, &stop, &works, &last);
                    s.spawn(move || {
                        let end = self.worker(stop, works, busy);
                        let others = busy.load(Ordering::Relaxed) - 1;
                        if let Err(t) = end {
                            if others > 0 && matches!(t, Trouble::Passing(..)) {
                                room.store(others, Ordering::Relaxed);
                            } else {
                                *last.lock().unwrap() = Some(t);
                            }
                        }
                        busy.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                // It may only have been a bad moment.
                if grown.elapsed() > Duration::from_secs(20) {
                    room.store(most.min(room.load(Ordering::Relaxed) + 1), Ordering::Relaxed);
                    grown = Instant::now();
                }
                if saved.elapsed() > Duration::from_secs(3) {
                    (self.save)();
                    saved = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(40));
            };
            stop.store(true, Ordering::Relaxed);
            end
        })
    }

    fn worker(&self, stop: &AtomicBool, works: &AtomicBool, busy: &AtomicUsize) -> Result<(), Trouble> {
        let (mut conn, mut stride, mut fails) = (None, 8, 0);
        while !stop.load(Ordering::Relaxed) {
            let Some(c) = self.part.blocks.lock().unwrap().claim(stride, Instant::now()) else {
                conn.into_iter().for_each(http::keep);
                return Ok(());
            };
            let (began, mut got) = (Instant::now(), 0);
            let end = self.fetch(&c, &mut conn, stop, works, busy, &mut got);
            self.part.blocks.lock().unwrap().release(c.id);
            if got > 0 {
                fails = 0;
                stride = ((got as f64 / began.elapsed().as_secs_f64().max(0.05) * 20.0 / BLOCK as f64) as usize).clamp(1, 64);
            }
            match end {
                Ok(()) => {}
                Err(Trouble::Cancelled) => return Ok(()),
                Err(t @ Trouble::Passing(_, None)) if fails < 3 => {
                    conn = None;
                    fails += 1;
                    let until = Instant::now() + Duration::from_millis(250 << fails);
                    while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    if fails == 3 {
                        return Err(t);
                    }
                }
                Err(t) => return Err(t),
            }
        }
        Ok(())
    }

    fn fetch(&self, c: &crate::engine::blocks::Claim, conn: &mut Option<crate::net::Conn>, stop: &AtomicBool, works: &AtomicBool, others: &AtomicUsize, got: &mut u64) -> Result<(), Trouble> {
        let p = Patience { cancel: stop, connect: Duration::from_secs(10), stall: Duration::from_secs(25) };
        let size = self.part.size;
        // What the server calls its size.
        let all = self.src.whole.unwrap_or(size);
        let (from, to) = (c.start as u64 * BLOCK + c.had, (c.end as u64 * BLOCK).min(size));
        let head = self.src.ask(conn, from, to - 1, p).map_err(|e| { *conn = None; http::unreachable(e) })?;
        let end = (|| {
            if self.is_page(&head) {
                return Err(why(&self.src.at, conn.as_mut().expect("open"), &head, p));
            }
            match head.status {
                206 => match http::content_range(&head) {
                    Some((a, _, n)) if a == self.src.from + from && n.is_none_or(|n| n == all) => {}
                    Some((_, _, Some(n))) if n != all => return Err(changed(n, all)),
                    _ => return Err(Trouble::Final(WHOLE.into())),
                },
                200 => return Err(Trouble::Final(WHOLE.into())),
                416 => return Err(changed(0, size)),
                // A new one may do; asking for it is the next attempt's.
                429 | 500..=599 => return Err(busy(&head)),
                s => return Err(Trouble::Passing(format!("The site refused the download (error {s})"), Some(Duration::from_secs(1)))),
            }
            works.store(true, Ordering::Relaxed);
            let conn = conn.as_mut().expect("open");
            let mut buf = vec![0u8; BLOCK as usize];
            for b in c.start..c.end {
                let pos = b as u64 * BLOCK;
                let n = BLOCK.min(size - pos) as usize;
                let had = if b == c.start { c.had as usize } else { 0 };
                let mut at = had;
                let came = (|| { while at < n {
                    let k = conn.read_on(&head, &mut buf[at..n.min(at + self.limiter.step())], p).map_err(http::unreachable)?;
                    if k == 0 {
                        return Err(http::unreachable(NetError::Failed("cut short".into())));
                    }
                    at += k;
                    *got += k as u64;
                    self.part.blocks.lock().unwrap().came(c.id, at as u64);
                    self.count(k, conn, stop)?;
                    // One is enough to crawl, and more would starve.
                    if self.limiter.snail() && others.load(Ordering::Relaxed) > 1 {
                        return Err(Trouble::Cancelled);
                    }
                }
                Ok(()) })();
                // What there is when this breaks off counts as well.
                if at > had {
                    self.part.file.write_all_at(&buf[had..at], pos + had as u64).map_err(disk)?;
                    self.part.dirty.store(true, Ordering::Relaxed);
                }
                if at < n {
                    self.part.blocks.lock().unwrap().keep(c.id, at as u64);
                    return came.map(|_| true);
                }
                let on = self.part.blocks.lock().unwrap().finish(c.id, b, Instant::now());
                came?;
                if !on {
                    // Another connection took the rest, and this answer is moot.
                    return if b + 1 < c.end { Ok(false) } else { Ok(true) };
                }
            }
            Ok(true)
        })();
        if !matches!(end, Ok(true)) {
            *conn = None;
        }
        end.map(|_| ())
    }

    fn is_page(&self, h: &crate::net::Head) -> bool {
        !self.src.html && h.status == 200 && h.get("content-type").is_some_and(|t| t.to_ascii_lowercase().starts_with("text/html"))
    }

    fn count(&self, n: usize, conn: &mut crate::net::Conn, stop: &AtomicBool) -> Result<(), Trouble> {
        self.received.fetch_add(n as u64, Ordering::Relaxed);
        if !conn.backlog() {
            self.limiter.pay(n, stop);
        }
        if stop.load(Ordering::Relaxed) { Err(Trouble::Cancelled) } else { Ok(()) }
    }

    /// For servers that only send a file from its start. What's there already
    /// is compared on the way, and kept should this break off.
    fn from_the_start(&self, stop: &AtomicBool) -> Result<(), Trouble> {
        let p = Patience { cancel: stop, connect: Duration::from_secs(12), stall: Duration::from_secs(45) };
        let mut r = self.src.session.open(&self.src.at.text(), None, p)?;
        match r.head.status {
            _ if self.is_page(&r.head) => return Err(why(&r.at, &mut r.conn, &r.head, p)),
            200 => {}
            408 | 429 | 500..=599 => return Err(busy(&r.head)),
            s => return Err(Trouble::Passing(format!("The site refused the download (error {s})"), Some(Duration::from_secs(1)))),
        }
        let size = self.part.size;
        if let Some(n) = r.head.length.filter(|n| size > 0 && *n != size) {
            return Err(changed(n, size));
        }
        let had = self.part.done();
        let _tidy = Reset(&self.part.came);
        let (mut buf, mut old) = (vec![0u8; BLOCK as usize], vec![0u8; BLOCK as usize]);
        let (mut block, mut passed, mut saved) = (0u64, 0u64, Instant::now());
        let end = loop {
            let mut n = 0;
            let mut over = false;
            while n < buf.len() {
                let end = buf.len().min(n + self.limiter.step());
                match r.conn.read_on(&r.head, &mut buf[n..end], p) {
                    Ok(0) => {
                        over = true;
                        break;
                    }
                    Ok(k) => {
                        n += k;
                        self.part.came.store(if self.part.has(block) { 0 } else { n as u64 }, Ordering::Relaxed);
                        self.count(k, &mut r.conn, stop)?;
                    }
                    Err(e) => return Err(http::unreachable(e)),
                }
            }
            let pos = block * BLOCK;
            // Whole, or the last one.
            let full = n == buf.len() || over && (size == 0 || pos + n as u64 == size);
            if n > 0 && full {
                let known = self.part.has(block) && self.part.file.read_exact_at(&mut old[..n], pos).is_ok();
                if known {
                    if old[..n] != buf[..n] {
                        if size > 0 || block == 0 {
                            return Err(Trouble::Changed("The file at this link is a different one now".into()));
                        }
                        self.part.file.write_all_at(&buf[..n], pos).map_err(disk)?;
                    }
                    passed += n as u64;
                    self.again.store(((passed * 100 / had.max(1)) as u32).clamp(1, 99), Ordering::Relaxed);
                } else {
                    self.part.file.write_all_at(&buf[..n], pos).map_err(disk)?;
                    if n == buf.len() || size > 0 {
                        self.part.mark(block);
                    }
                }
                self.part.came.store(0, Ordering::Relaxed);
                if passed >= had {
                    self.again.store(0, Ordering::Relaxed);
                }
            }
            if self.part.complete() {
                break Ok(());
            }
            if over {
                let all = pos + n as u64;
                if size > 0 || r.head.length.is_some_and(|l| l != all) {
                    break Err(Trouble::Passing("The site stopped before the end".into(), None));
                }
                // As large as it turned out to be, without leftovers.
                self.part.file.set_len(all).map_err(disk)?;
                break Ok(());
            }
            block += 1;
            if saved.elapsed() > Duration::from_secs(3) {
                (self.save)();
                saved = Instant::now();
            }
        };
        self.again.store(0, Ordering::Relaxed);
        end
    }
}

fn changed(now: u64, before: u64) -> Trouble {
    Trouble::Changed(match now {
        0 => "The file at this link is a different one now".into(),
        n => format!("The file at this link is a different one now: {} instead of {}", crate::fmt::size(n), crate::fmt::size(before)),
    })
}

fn disk(e: io::Error) -> Trouble {
    Trouble::Final(crate::engine::disk_error(&e, std::path::Path::new("its folder")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_checksums() {
        let get = |f: &'static [(&'static str, &'static str)]| move |k: &str| f.iter().find(|x| x.0 == k).map(|x| x.1);
        assert_eq!(sum(get(&[("x-goog-hash", "crc32c=n03x6A==,md5=XUFAKrxLKna5cZ2REBfFkg==")]), true).as_deref(), Some("md5:5d41402abc4b2a76b9719d911017c592"));
        assert_eq!(sum(get(&[("content-md5", "XUFAKrxLKna5cZ2REBfFkg==")]), true), None, "that's only the part's");
        assert_eq!(sum(get(&[("content-md5", "XUFAKrxLKna5cZ2REBfFkg==")]), false).as_deref(), Some("md5:5d41402abc4b2a76b9719d911017c592"));
        assert_eq!(sum(get(&[("repr-digest", "sha-256=:LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=:")]), true).as_deref(), Some("sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"));
        assert_eq!(sum(get(&[("x-goog-hash", "md5=short")]), true), None);
        let f = std::env::temp_dir().join(format!("demuse-sum-{}", std::process::id()));
        std::fs::write(&f, "hello").unwrap();
        let (file, no) = (File::open(&f).unwrap(), AtomicBool::new(false));
        assert_eq!(matches(&file, "md5:5d41402abc4b2a76b9719d911017c592", &no).unwrap(), Some(true));
        assert_eq!(matches(&file, "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824", &no).unwrap(), Some(true));
        assert_eq!(matches(&file, "md5:00", &no).unwrap(), Some(false));
        std::fs::remove_file(f).unwrap();
    }
}
