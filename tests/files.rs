//! Ordinary downloads against a local server with all the bad habits that real
//! ones have: links that expire, no way to resume, dropped connections, files
//! that change.

use demuse::engine::store::{Settings, Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::web::{Entry, Files, Found, Row, Trouble, View};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn data(n: usize, seed: u64) -> Vec<u8> {
    let mut r = fastrand::Rng::with_seed(seed);
    (0..n).map(|_| r.u8(..)).collect()
}

/// Files are at `/get/NAME?habit&habit=x`.
struct Server {
    at: String,
    files: Mutex<HashMap<String, Vec<u8>>>,
    /// Values of `key=` that no longer work.
    expired: Mutex<HashSet<String>>,
    served: AtomicU64,
    now: AtomicUsize,
    asked: AtomicUsize,
    most: AtomicUsize,
    /// The first byte of every request that got data.
    starts: Mutex<Vec<u64>>,
}

impl Server {
    fn start(files: &[(&str, Vec<u8>)]) -> Arc<Server> {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = Arc::new(Server {
            at: format!("http://{}", l.local_addr().unwrap()),
            files: Mutex::new(files.iter().map(|(n, d)| (n.to_string(), d.clone())).collect()),
            expired: Mutex::default(), served: 0.into(), now: 0.into(), asked: 0.into(), most: 0.into(), starts: Mutex::default(),
        });
        let me = s.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let me = me.clone();
                std::thread::spawn(move || me.serve(c));
            }
        });
        s
    }

    fn link(&self, rest: &str) -> String { format!("{}/get/{rest}", self.at) }

    fn serve(&self, s: TcpStream) -> Option<()> {
        let mut out = s.try_clone().ok()?;
        let mut r = BufReader::new(s);
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).ok()? == 0 { return None }
            let path = line.split(' ').nth(1)?.to_string();
            let mut h = HashMap::new();
            loop {
                let mut l = String::new();
                r.read_line(&mut l).ok()?;
                let Some((k, v)) = l.split_once(':') else { break };
                h.insert(k.to_lowercase(), v.trim().to_string());
            }
            let (path, query) = path.split_once('?').unwrap_or((&path, ""));
            let q: HashMap<&str, &str> = query.split('&').map(|p| p.split_once('=').unwrap_or((p, ""))).collect();
            let say = |out: &mut TcpStream, status: &str, more: &str, body: &str| write!(out, "HTTP/1.1 {status}\r\n{more}Content-Length: {}\r\n\r\n{body}", body.len()).ok();
            if q.get("key").is_some_and(|k| self.expired.lock().unwrap().contains(*k)) {
                say(&mut out, "403 Forbidden", "", "too late")?;
                continue;
            }
            if let Some(to) = path.strip_prefix("/go/") {
                say(&mut out, "302 Found", &format!("Set-Cookie: pass=ok; Path=/\r\nLocation: ../get/{to}?{query}\r\n"), "")?;
                continue;
            }
            if path == "/page" {
                say(&mut out, "200 OK", "Content-Type: text/html; charset=utf-8\r\n", "<html>a page")?;
                continue;
            }
            if q.contains_key("cookie") && !h.get("cookie").is_some_and(|c| c.contains("pass=ok")) || q.contains_key("auth") && h.get("authorization").map(String::as_str) != Some("Basic bWU6cHc=")
                || q.contains_key("fox") && (h.get("user-agent").map(String::as_str), h.get("referer").map(String::as_str)) != (Some("Fox"), Some("http://a.b/")) {
                say(&mut out, "401 Unauthorized", "", "")?;
                continue;
            }
            if q.contains_key("person") && h.get("user-agent").is_some_and(|a| a.starts_with("Mozilla/")) {
                say(&mut out, "403 Forbidden", "cf-mitigated: challenge\r\nContent-Type: text/html\r\n", "<html>Are you a person?")?;
                continue;
            }
            // Now and then there's a page about something else.
            if q.contains_key("moody") && self.asked.fetch_add(1, SeqCst) % 3 == 2 {
                say(&mut out, "200 OK", "Content-Type: text/html\r\n", "<html>Quota exceeded")?;
                continue;
            }
            let Some(f) = self.files.lock().unwrap().get(path.strip_prefix("/get/")?).cloned() else {
                say(&mut out, "404 Not Found", "", "")?;
                continue;
            };
            if let Some(m) = q.get("max").and_then(|m| m.parse::<usize>().ok()) {
                if self.now.load(SeqCst) >= m {
                    say(&mut out, "503 Service Unavailable", "", "")?;
                    continue;
                }
            }
            let range = h.get("range").filter(|_| !q.contains_key("noranges")).and_then(|v| { let (a, b) = v.strip_prefix("bytes=")?.split_once('-')?; Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)) });
            if range.is_some_and(|(a, _)| a >= f.len()) {
                say(&mut out, "416 Range Not Satisfiable", &format!("Content-Range: bytes */{}\r\n", f.len()), "")?;
                continue;
            }
            let (a, b) = range.map_or((0, f.len()), |(a, b)| (a, (b + 1).min(f.len())));
            let mut head = format!("ETag: \"{}-{}\"\r\n", f.len(), f.first().copied().unwrap_or(0));
            if let Some(n) = q.get("name") { head += &format!("Content-Disposition: attachment; filename=\"{n}\"\r\n") }
            match range {
                Some(_) => head += &format!("Content-Range: bytes {a}-{}/{}\r\nContent-Length: {}\r\n", b - 1, f.len(), b - a),
                None if q.contains_key("chunked") => head += "Transfer-Encoding: chunked\r\n",
                None if q.contains_key("untold") => head += "Connection: close\r\n",
                None => head += &format!("Content-Length: {}\r\n", f.len()),
            }
            write!(out, "HTTP/1.1 {}\r\n{head}\r\n", if range.is_some() { "206 Partial Content" } else { "200 OK" }).ok()?;
            let cut: usize = q.get("cut").and_then(|c| c.parse().ok()).unwrap_or(usize::MAX);
            let rate: f64 = q.get("rate").and_then(|c| c.parse().ok()).unwrap_or(0.0);
            let n = self.now.fetch_add(1, SeqCst) + 1;
            self.most.fetch_max(n, SeqCst);
            if b - a > 1 { self.starts.lock().unwrap().push(a as u64) }
            // Many servers hang up on those who take nothing for a while.
            let _ = out.set_write_timeout(q.get("hasty").map(|_| Duration::from_secs(8)));
            let sent = (|| {
                for (i, c) in f[a..b].chunks(16 * 1024).enumerate() {
                    if (i + 1) * 16 * 1024 > cut { return None }
                    if q.contains_key("chunked") && range.is_none() {
                        write!(out, "{:x}\r\n", c.len()).ok()?;
                        out.write_all(c).ok()?;
                        out.write_all(b"\r\n").ok()?;
                    } else {
                        out.write_all(c).ok()?;
                    }
                    self.served.fetch_add(c.len() as u64, SeqCst);
                    if rate > 0.0 { std::thread::sleep(Duration::from_secs_f64(c.len() as f64 / rate)) }
                    if q.get("key").is_some_and(|k| self.expired.lock().unwrap().contains(*k)) { return None }
                }
                Some(())
            })();
            self.now.fetch_sub(1, SeqCst);
            sent?;
            if range.is_none() && q.contains_key("chunked") { out.write_all(b"0\r\n\r\n").ok()? }
            if range.is_none() && q.contains_key("untold") { return None }
        }
    }
}

struct Bench { dir: PathBuf, eng: Arc<Engine>, files: Arc<Files> }

impl Bench {
    fn new(name: &str, tweak: impl FnOnce(&mut Settings)) -> Bench {
        let dir = std::env::temp_dir().join(format!("demuse-f-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Bench::open(dir, tweak)
    }
    fn open(dir: PathBuf, tweak: impl FnOnce(&mut Settings)) -> Bench {
        let eng = Engine::start_with(Store::open(dir.join("data")).unwrap(), Api::at("http://127.0.0.1:1"), vec![], tweak).unwrap();
        let files = Files::start_with(Store::open(dir.join("data/files")).unwrap(), eng.clone(), "/nowhere".into()).unwrap();
        Bench { dir, eng, files }
    }
    fn out(&self) -> PathBuf { self.dir.join("out") }
    fn again(self) -> Bench {
        self.files.shutdown();
        self.eng.shutdown();
        let dir = self.dir.clone();
        std::mem::forget(self);
        Bench::open(dir, |_| {})
    }
    fn look(&self, link: &str) -> Entry {
        match self.files.look(link, &AtomicBool::new(false)) {
            Ok(Found::File(e)) => e,
            Ok(_) => panic!("{link} isn't a file"),
            Err(t) => panic!("{link}: {t}"),
        }
    }
    fn add(&self, link: &str) -> u64 {
        assert_eq!(self.files.add(&[self.look(link)], &self.out(), None), 1);
        self.files.view().rows.last().unwrap().j.id
    }
    fn wait(&self, what: &str, mut ok: impl FnMut(&View) -> bool) -> View {
        let t = Instant::now();
        loop {
            let v = self.files.view();
            if ok(&v) { return v }
            assert!(t.elapsed() < Duration::from_secs(25), "no {what}: {:#?}", v.rows);
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    fn past(&self, id: u64, n: u64) { self.wait("progress", |v| row(v, id).j.done > n); }
    fn done(&self) -> View { self.wait("end", |v| v.rows.iter().all(|r| r.j.status == Status::Done)) }
    fn failed(&self, id: u64) -> Row { row(&self.wait("failure", |v| row(v, id).j.status == Status::Failed), id).clone() }
    fn read(&self, name: &str) -> Vec<u8> { std::fs::read(self.out().join(name)).unwrap() }
    fn left_over(&self) -> Vec<String> { std::fs::read_dir(self.out()).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).filter(|n| n.ends_with(".demuse")).collect() }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.files.shutdown();
        self.eng.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn row(v: &View, id: u64) -> &Row { v.rows.iter().find(|r| r.j.id == id).unwrap() }

#[test]
fn many_connections_and_many_files() {
    let (big, small) = (data(12_000_003, 1), data(1000, 2));
    let s = Server::start(&[("big.iso", big.clone()), ("small.txt", small.clone()), ("empty.log", vec![]), ("odd", data(300_000, 3))]);
    let b = Bench::new("many", |_| {});
    std::fs::create_dir_all(b.out()).unwrap();
    std::fs::write(b.out().join("small.txt"), "mine").unwrap();
    for l in ["big.iso?rate=4000000", "small.txt", "empty.log", "odd?name=../../My%20file;1.bin"] { b.add(&s.link(l)); }
    b.done();
    assert!(b.read("big.iso") == big && b.read("small (2).txt") == small && b.read("empty.log").is_empty() && b.read("My file;1.bin").len() == 300_000);
    assert_eq!(b.read("small.txt"), b"mine", "nothing is replaced");
    assert!(s.most.load(SeqCst) >= 5, "only {} connections", s.most.load(SeqCst));
    assert!(b.left_over().is_empty());
    assert!(s.served.load(SeqCst) < 12_301_003 * 11 / 10, "little was fetched twice");
}

#[test]
fn dropped_connections_dont_matter() {
    let f = data(9_000_000, 4);
    let s = Server::start(&[("a.zip", f.clone()), ("b.zip", f.clone()), ("c.zip", f[..3_000_000].to_vec())]);
    let b = Bench::new("drops", |_| {});
    b.add(&s.link("a.zip?cut=900000"));
    // Never more than two at once.
    b.add(&s.link("b.zip?max=2&rate=9000000"));
    b.add(&s.link("c.zip?moody"));
    b.done();
    assert!(b.read("c.zip") == f[..3_000_000] && b.read("a.zip") == f && b.read("b.zip") == f);
}

#[test]
fn an_expired_link_is_replaced_by_a_new_one() {
    let f = data(8_000_000, 5);
    let mut other = f.clone();
    other[..200].fill(9);
    let s = Server::start(&[("movie.mkv", f.clone()), ("x9f2", f.clone()), ("other.mkv", other), ("longer.mkv", data(8_000_001, 6))]);
    let b = Bench::new("expired", |_| {});
    let no = AtomicBool::new(false);
    let id = b.add(&s.link("movie.mkv?key=1&rate=700000"));
    b.past(id, 3_000_000);
    s.expired.lock().unwrap().insert("1".into());
    let r = b.failed(id);
    assert!(r.j.stale && r.j.error.as_ref().unwrap().contains("new one"), "{r:#?}");
    let had = r.j.done;
    // What was only on its way at that moment may be missing.
    assert!((2_900_000..8_000_000).contains(&had), "{had}");

    // Files that only look alike aren't taken for it.
    assert_eq!(b.files.kin(&b.look(&s.link("other.mkv")), &no), None);
    assert_eq!(b.files.kin(&b.look(&s.link("longer.mkv")), &no), None);
    assert!(b.files.relink(id, &s.link("other.mkv"), &no).unwrap_err().contains("different file"));
    assert!(b.files.relink(id, &s.link("longer.mkv"), &no).unwrap_err().contains("different file"));
    assert!(b.files.relink(id, &format!("{}/page", s.at), &no).unwrap_err().contains("web page"));
    assert!(b.files.relink(id, "nonsense", &no).is_err());

    // The same one is, whatever it's called and wherever it is.
    let e = b.look(&s.link("x9f2?key=2"));
    let k = b.files.kin(&e, &no).expect("it's the same file");
    assert_eq!((k.id, k.same, k.going, k.size), (id, false, false, 8_000_000));
    let before = s.served.load(SeqCst);
    b.files.adopt(id, &e);
    b.done();
    assert!(b.read("movie.mkv") == f, "under its first name");
    let more = s.served.load(SeqCst) - before;
    assert!(more < 8_000_000 - had + 600_000, "{more} fetched for the {} missing", 8_000_000 - had);
}

#[test]
fn changing_the_link_of_one_that_runs() {
    let f = data(6_000_000, 7);
    let s = Server::start(&[("a.bin", f.clone()), ("b.bin", f.clone())]);
    let b = Bench::new("swap", |_| {});
    let id = b.add(&s.link("a.bin?rate=300000"));
    b.past(id, 1_000_000);
    b.files.relink(id, &s.link("b.bin"), &AtomicBool::new(false)).unwrap();
    b.done();
    assert!(b.read("a.bin") == f);
}

#[test]
fn pausing_loses_nothing_of_a_slow_one() {
    let f = data(900_000, 21);
    let s = Server::start(&[("slow.bin", f.clone())]);
    let mut b = Bench::new("slow", |s| s.conns_per_download = 1);
    let id = b.add(&s.link("slow.bin?rate=150000"));
    // Well inside a block each time, and once with a restart.
    for (n, past) in [150_000, 400_000, 650_000].into_iter().enumerate() {
        b.past(id, past);
        b.files.pause(&[id]);
        std::thread::sleep(Duration::from_millis(400));
        assert!(row(&b.files.view(), id).j.done >= past, "it shows what it had");
        if n == 1 {
            b = b.again();
            assert!(row(&b.files.view(), id).j.done >= past, "after a restart as well");
        }
        b.files.resume(&[id]);
    }
    b.done();
    assert!(b.read("slow.bin") == f);
    let more = s.served.load(SeqCst);
    assert!(more < 1_100_000, "{more} fetched for 900,000");
}

#[test]
fn servers_that_cant_resume_still_do() {
    let f = data(5_000_000, 8);
    let s = Server::start(&[("a.bin", f.clone()), ("c.bin", f.clone()), ("d.bin", f.clone())]);
    let b = Bench::new("noresume", |_| {});
    let id = b.add(&s.link("a.bin?noranges&rate=2500000"));
    b.past(id, 2_000_000);
    b.files.pause(&[id]);
    let had = row(&b.files.view(), id).j.done;
    assert!(had > 1_700_000, "{had}");
    // Breaking off early in the second go loses nothing of the first.
    b.files.resume(&[id]);
    b.wait("the start again", |v| row(v, id).passing.is_some_and(|n| n > 10));
    b.files.pause(&[id]);
    // On a busy machine it may have come further than the first.
    let (first, had) = (had, row(&b.files.view(), id).j.done);
    assert!(had >= first, "{had} of {first}");
    // A link without that habit goes on from there at once.
    let e = b.look(&s.link("c.bin"));
    let k = b.files.kin(&e, &AtomicBool::new(false)).unwrap();
    let before = s.served.load(SeqCst);
    b.files.adopt(k.id, &e);
    b.done();
    assert!(b.read("a.bin") == f && s.served.load(SeqCst) - before < 5_000_000 - had + 600_000);
    // And from start to end with the habit, continued.
    let id = b.add(&s.link("d.bin?noranges&rate=4000000"));
    b.past(id, 1_500_000);
    b.files.pause(&[id]);
    b.files.resume(&[id]);
    b.done();
    assert!(b.read("d.bin") == f);
}

#[test]
fn sizes_nobody_tells() {
    let f = data(3_100_000, 9);
    let s = Server::start(&[("a.bin", f.clone()), ("b.bin", f.clone()), ("c.bin", f.clone())]);
    let b = Bench::new("untold", |_| {});
    let id = b.add(&s.link("a.bin?noranges&chunked&rate=2000000"));
    b.add(&s.link("b.bin?noranges&untold"));
    b.past(id, 1_000_000);
    b.files.pause(&[id]);
    b.files.resume(&[id]);
    // Cut short in the middle of a chunk is noticed.
    let c = b.add(&s.link("c.bin?noranges&chunked&cut=1000000&key=c"));
    b.wait("a second go", |v| row(v, c).again.is_some());
    b.files.relink(c, &s.link("c.bin"), &AtomicBool::new(false)).unwrap();
    b.done();
    for n in ["a.bin", "b.bin", "c.bin"] { assert!(b.read(n) == f, "{n}: {}", b.read(n).len()) }
}

#[test]
fn a_file_that_changed_isnt_mixed_with_the_old_one() {
    let (old, mut new) = (data(4_000_000, 10), data(4_000_000, 11));
    new[0] = old[0] ^ 1;
    let s = Server::start(&[("a.bin", old.clone()), ("b.bin", old.clone())]);
    let b = Bench::new("changed", |_| {});
    let ids = [b.add(&s.link("a.bin?rate=400000")), b.add(&s.link("b.bin?rate=800000&noranges"))];
    ids.iter().for_each(|i| b.past(*i, 700_000));
    b.files.pause(&ids);
    s.files.lock().unwrap().insert("a.bin".into(), new.clone());
    s.files.lock().unwrap().insert("b.bin".into(), new[..3_000_000].to_vec());
    b.wait("both ended", |_| s.now.load(SeqCst) == 0);
    b.files.resume(&ids);
    for i in ids { assert!(b.failed(i).j.error.unwrap().contains("different one"), "{i}"); }
    b.files.restart(&ids);
    b.done();
    assert!(b.read("a.bin") == new && b.read("b.bin") == new[..3_000_000]);
}

#[test]
fn everything_carries_on_after_a_restart() {
    let f = data(6_000_000, 12);
    let s = Server::start(&[("a.bin", f.clone())]);
    let b = Bench::new("restart", |_| {});
    let id = b.add(&s.link("a.bin?rate=600000"));
    b.past(id, 2_500_000);
    let b = b.again();
    let had = row(&b.files.view(), id).j.done;
    assert!(had > 2_000_000, "{had}");
    let before = s.served.load(SeqCst);
    b.done();
    assert!(b.read("a.bin") == f && s.served.load(SeqCst) - before < 6_000_000 - had + 600_000);
    // Taking one off the list deletes what's unfinished, and only that.
    let id = b.add(&s.link("a.bin?rate=600000&x"));
    b.past(id, 500_000);
    assert_eq!(b.left_over().len(), 1);
    b.files.remove(&b.files.view().rows.iter().map(|r| r.j.id).collect::<Vec<_>>());
    b.wait("tidy folder", |_| b.left_over().is_empty());
    assert!(b.read("a.bin") == f);
}

/// As with a link from the browser, which was logged in.
#[test]
fn asks_like_the_browser_did() {
    let f = data(3_000_000, 17);
    let s = Server::start(&[("a.bin", f.clone())]);
    let b = Bench::new("browser", |_| {});
    let link = s.link("a.bin?cookie&fox&rate=900000");
    assert!(matches!(b.files.look(&link, &AtomicBool::new(false)), Err(Trouble::Login)));
    b.files.trust(&link, demuse::web::Pass { cookies: "127.0.0.1\tFALSE\t/\tFALSE\t0\tpass\tok".into(), referer: "http://a.b/".into(), agent: "Fox".into(), from: 2 });
    assert_eq!(b.files.caught(&link), Some((2, "http://a.b/".into())));
    let id = b.add(&link);
    b.past(id, 300_000);
    let b = b.again();
    assert!(b.files.caught(&link).is_some());
    b.eng.set(|s| s.conns_per_download = 8);
    b.done();
    assert!(b.read("a.bin") == f);
    b.files.shutdown();
    let list = std::fs::read_to_string(b.dir.join("data/files/downloads.json")).unwrap();
    assert!(list.contains("a.bin") && !list.contains("pass"), "it's forgotten in the end: {list}");
}

/// Some let everyone in but those who only say that they're a browser.
#[test]
fn says_who_it_is_when_doubted() {
    let f = data(3_000_000, 23);
    let s = Server::start(&[("a.bin", f.clone())]);
    let b = Bench::new("doubt", |s| s.conns_per_download = 4);
    let link = s.link("a.bin?person");
    b.files.trust(&link, demuse::web::Pass { agent: "Mozilla/5.0 Firefox/150.0".into(), ..Default::default() });
    b.add(&link);
    b.add(&s.link("a.bin?person&2"));
    b.done();
    assert!(b.read("a.bin") == f && b.read("a (2).bin") == f);
}

#[test]
fn links_that_lead_elsewhere() {
    let f = data(400_000, 13);
    let s = Server::start(&[("a.bin", f.clone())]);
    let b = Bench::new("elsewhere", |_| {});
    b.add(&format!("{}/go/a.bin?cookie", s.at));
    b.add(&s.link("a.bin?auth&name=b.bin").replace("http://", "http://me:pw@"));
    b.done();
    assert!(b.read("a.bin") == f && b.read("b.bin") == f);
    let look = |l: String| b.files.look(&l, &AtomicBool::new(false));
    assert!(matches!(look(format!("{}/page", s.at)), Ok(Found::Page(_))));
    assert!(matches!(look(s.link("a.bin?auth")), Err(Trouble::Login)));
    assert!(matches!(look(s.link("none.bin")), Err(Trouble::Stale(_))));
    assert!(matches!(look("http://127.0.0.1:1/x".into()), Err(Trouble::Passing(..))));
}

#[test]
fn a_snail_crawls_but_stays_connected() {
    let f = data(30_000_000, 15);
    let s = Server::start(&[("a.bin", f.clone()), ("b.bin", f.clone())]);
    let b = Bench::new("snail", |s| s.limit = 5_000_000);
    let ids = [b.add(&s.link("a.bin?hasty")), b.add(&s.link("b.bin?hasty&noranges"))];
    ids.iter().for_each(|i| b.past(*i, 3_000_000));
    b.eng.set(|s| s.snail = true);
    std::thread::sleep(Duration::from_secs(4));
    let got = |v: &View| v.rows.iter().map(|r| r.j.done).sum::<u64>();
    let (before, t, asked) = (got(&b.files.view()), Instant::now(), s.starts.lock().unwrap().len());
    assert!(s.now.load(SeqCst) <= 2, "{} connections", s.now.load(SeqCst));
    std::thread::sleep(Duration::from_secs(18));
    let v = b.files.view();
    let rate = (got(&v) - before) as f64 / t.elapsed().as_secs_f64();
    assert!((5_000.0..60_000.0).contains(&rate), "{rate}");
    assert!(v.rows.iter().all(|r| r.j.status == Status::Active && r.j.error.is_none()), "{:#?}", v.rows);
    assert_eq!(s.starts.lock().unwrap().iter().filter(|a| **a == 0).count(), 3, "looked at twice, and the one that can't resume was never cut off");
    assert!(s.starts.lock().unwrap().len() - asked <= 3);
    b.eng.set(|s| (s.snail, s.limit) = (false, 0));
    b.done();
    assert!(b.read("a.bin") == f && b.read("b.bin") == f);
}

/// Run in a network of its own: `unshare -rn sh -c 'ip link set lo up; …'`.
#[test]
#[ignore = "needs a computer without internet"]
fn waits_for_the_internet() {
    assert!(!demuse::net::online(), "run it without a network");
    let f = data(4_000_000, 14);
    let s = Server::start(&[("a.bin", f.clone())]);
    let b = Bench::new("offline", |_| {});
    let id = b.add(&s.link("a.bin?rate=700000&key=k"));
    b.past(id, 1_000_000);
    let lo = |on: &str| assert!(std::process::Command::new("ip").args(["link", "set", "lo", on]).status().unwrap().success());
    lo("down");
    let v = b.wait("a pause", |v| row(v, id).again.is_some());
    assert_eq!(row(&v, id).j.error.as_deref(), Some("No internet connection"));
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(row(&b.files.view(), id).j.status == Status::Failed, false);
    lo("up");
    b.done();
    assert!(b.read("a.bin") == f);
}

/// A ZIP with something of everything, made by Python and 7z.
fn a_zip(dir: &std::path::Path) -> Vec<u8> {
    let make = r#"
import sys, zipfile, random, os
r = random.Random(1); d = sys.argv[1]; z = os.path.join(d, 'z.zip')
with zipfile.ZipFile(z, 'w', zipfile.ZIP_DEFLATED) as f:
    f.writestr('big/noise.bin', r.randbytes(6_000_000))
    f.mkdir('empty') if hasattr(f, 'mkdir') else None
    f.writestr('docs/größe/lies mich.txt', 'hello ' * 200_000)
    f.writestr('docs/../../sly.txt', 'out')
    f.writestr(zipfile.ZipInfo('stored.dat'), bytes(range(256)) * 12_000)
    f.writestr('nothing', '')
    with f.open('large.txt', 'w', force_zip64=True) as x: x.write(b'x' * 3_000_000)
    f.comment = b'PK\x05\x06 a comment that looks like the end'
open(os.path.join(d, 'secret.txt'), 'w').write('psst')
"#;
    std::fs::create_dir_all(dir).unwrap();
    assert!(std::process::Command::new(if cfg!(windows) { "python" } else { "python3" }).args(["-I", "-c", make]).arg(dir).status().unwrap().success());
    std::fs::read(dir.join("z.zip")).unwrap()
}

#[test]
fn takes_single_files_out_of_a_zip() {
    use demuse::web::zip;
    let b = Bench::new("zip", |_| {});
    let whole = a_zip(&b.dir.join("make"));
    let mut behind = data(5000, 9);
    behind.extend(&whole);
    let mut broken = whole.clone();
    broken[1_000_000] ^= 1;
    let s = Server::start(&[("all.zip", whole.clone()), ("setup.zip", behind), ("broken.zip", broken), ("cut.zip", whole[..whole.len() - 9000].to_vec()), ("other.zip", data(90_000, 3))]);
    let no = AtomicBool::new(false);
    let p = demuse::net::Patience { cancel: &no, connect: Duration::from_secs(5), stall: Duration::from_secs(5) };
    let see = |e: &Entry| zip::list(e.source.as_ref().unwrap(), p);

    let e = b.look(&s.link("all.zip"));
    let l = see(&e).unwrap();
    let names: Vec<&str> = l.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(names, ["big/noise.bin", "docs/größe/lies mich.txt", "docs/sly.txt", "stored.dat", "nothing", "large.txt"]);
    assert_eq!((l.closed, l.files[1].size, l.files[5].size), (0, 1_200_000, 3_000_000));
    assert!(s.served.load(SeqCst) < 200_000);

    let take = |e: &Entry, l: &zip::Contents, want: &[&str]| -> Vec<Entry> {
        l.files.iter().filter(|f| want.contains(&f.path.as_str())).map(|f| {
            let mut path: Vec<String> = f.path.split('/').map(String::from).collect();
            Entry { name: path.pop().unwrap(), path, inner: Some(f.clone()), ..e.clone() }
        }).collect()
    };
    let some = take(&e, &l, &names[1..]);
    assert_eq!(b.files.add(&some, &b.out(), Some("all")), 5);
    assert_eq!(b.files.add(&[e.clone()], &b.out(), None), 1, "the whole one is something else");
    b.files.pause(&[b.files.view().rows.last().unwrap().j.id]);
    b.wait("files", |v| v.rows.iter().filter(|r| r.j.status == Status::Done).count() == 5);
    let text = "hello ".repeat(200_000).into_bytes();
    assert!(b.read("all/docs/größe/lies mich.txt") == text && b.read("all/large.txt") == vec![b'x'; 3_000_000]);
    assert!(b.read("all/stored.dat") == (0..3_072_000).map(|i| i as u8).collect::<Vec<_>>() && b.read("all/nothing").is_empty());
    assert_eq!(b.read("all/docs/sly.txt"), b"out");
    assert!(!std::fs::read_dir(b.out().join("all")).unwrap().flatten().any(|f| f.file_name().to_string_lossy().contains(".demuse")));
    b.files.remove(&b.files.view().rows.iter().map(|r| r.j.id).collect::<Vec<_>>());

    // Goes on where it was, with something in front of it, over several
    // connections, and with another link.
    let e = b.look(&s.link("setup.zip?key=7&rate=600000"));
    let l = see(&e).unwrap();
    let id = { b.files.add(&take(&e, &l, &["big/noise.bin"]), &b.out(), None); b.files.view().rows.last().unwrap().j.id };
    b.past(id, 2_000_000);
    s.expired.lock().unwrap().insert("7".into());
    let had = b.failed(id).j.done;
    assert!(b.files.relink(id, &s.link("other.zip"), &no).is_err());
    let before = s.served.load(SeqCst);
    b.files.relink(id, &s.link("all.zip"), &no).unwrap();
    b.done();
    assert!(b.read("noise.bin").len() == 6_000_000 && s.served.load(SeqCst) - before < 6_000_000 - had + 1_200_000);

    // What's damaged is said to be.
    let e = b.look(&s.link("broken.zip"));
    let l = see(&e).unwrap();
    b.files.add(&take(&e, &l, &["big/noise.bin"]), &b.out(), None);
    let id = b.files.view().rows.last().unwrap().j.id;
    assert!(b.failed(id).j.error.unwrap().contains("damaged"));
    for (n, why) in [("cut.zip", "whole ZIP"), ("other.zip", "whole ZIP"), ("all.zip?noranges", "whole ZIP")] {
        assert!(see(&b.look(&s.link(n))).unwrap_err().to_string().contains(why), "{n}");
    }
}
