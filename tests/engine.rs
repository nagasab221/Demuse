//! The engine against a stand-in for MEGA: a local server with real encryption,
//! transfer limits and expiring links, and proxies that are good, dead, slow
//! or out of limit themselves.

use demuse::engine::{store::{ProxyMode, Settings, Status, Store}, Engine, View};
use demuse::mega::api::{Api, Listing};
use demuse::mega::crypto::{encrypt_name, file_mac, to_b64, wrap_key, FileKey};
use demuse::mega::link::Link;
use demuse::net::Scheme;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SHARE: [u8; 16] = [42; 16];

struct Remote { name: String, plain: Vec<u8>, cipher: Vec<u8>, key: FileKey }

/// One "IP address" as the server sees it.
struct Ip { left: AtomicI64, resets_secs: u64, resets_at: Mutex<Option<Instant>>, served: AtomicU64, bytes_per_sec: u64 }

struct Mega {
    files: HashMap<String, Remote>,
    ips: Vec<Arc<Ip>>,
    ports: Vec<u16>,
    /// Links handed out before this number are refused.
    valid_from: AtomicUsize,
    links: AtomicUsize,
    proxies: Mutex<String>,
}

fn data(n: usize, seed: u64) -> Vec<u8> {
    let mut r = fastrand::Rng::with_seed(seed);
    (0..n).map(|_| r.u8(..)).collect()
}

fn remote(name: &str, plain: Vec<u8>, seed: u8) -> Remote {
    let mut key = FileKey { aes: [seed; 16], nonce: [seed ^ 0x55; 8], mac: [0; 8] };
    let tmp = std::env::temp_dir().join(format!("demuse-mac-{}-{seed}-{}", std::process::id(), fastrand::u64(..)));
    std::fs::write(&tmp, &plain).unwrap();
    key.mac = file_mac(&std::fs::File::open(&tmp).unwrap(), plain.len() as u64, &key, &AtomicBool::new(false), &|_| {}).unwrap().unwrap();
    std::fs::remove_file(tmp).unwrap();
    let mut cipher = plain.clone();
    key.apply(0, &mut cipher);
    Remote { name: name.into(), plain, cipher, key }
}

fn ip(limit: i64, resets_secs: u64, bytes_per_sec: u64) -> Arc<Ip> {
    Arc::new(Ip { left: limit.into(), resets_secs, resets_at: Mutex::new(None), served: 0.into(), bytes_per_sec })
}

impl Mega {
    fn start(files: Vec<(&str, Remote)>, ips: Vec<Arc<Ip>>) -> Arc<Mega> {
        let ls: Vec<_> = ips.iter().map(|_| TcpListener::bind("127.0.0.1:0").unwrap()).collect();
        let m = Arc::new(Mega {
            files: files.into_iter().map(|(h, f)| (h.to_string(), f)).collect(),
            ips,
            ports: ls.iter().map(|l| l.local_addr().unwrap().port()).collect(),
            valid_from: 0.into(),
            links: 0.into(),
            proxies: Default::default(),
        });
        for (i, l) in ls.into_iter().enumerate() {
            let m = m.clone();
            std::thread::spawn(move || {
                for s in l.incoming().flatten() {
                    let m = m.clone();
                    std::thread::spawn(move || m.serve(s, i));
                }
            });
        }
        m
    }

    fn api(&self) -> Api { Api::at(&format!("http://127.0.0.1:{}", self.ports[0])) }
    fn source(&self) -> String { format!("http://127.0.0.1:{}/proxies.txt", self.ports[0]) }

    fn serve(&self, s: TcpStream, who: usize) -> Option<()> {
        let mut out = s.try_clone().ok()?;
        let mut r = BufReader::new(s);
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).ok()? == 0 { return None }
            let path = line.split(' ').nth(1)?.to_string();
            let mut len = 0;
            loop {
                let mut h = String::new();
                r.read_line(&mut h).ok()?;
                if h == "\r\n" { break }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") { len = v.trim().parse().ok()? }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).ok()?;
            let reply = |out: &mut TcpStream, status: &str, b: &[u8]| {
                write!(out, "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", b.len()).and_then(|_| out.write_all(b)).ok()
            };
            if path.starts_with("/cs") {
                let cmd: serde_json::Value = serde_json::from_slice(&body).ok()?;
                reply(&mut out, "200 OK", self.answer(&cmd[0]).to_string().as_bytes())?;
            } else if path == "/thumbs" {
                // Files whose name has "pic" in it; what it shows is their first byte.
                let mut all = vec![];
                for id in body.chunks(8) {
                    let f = &self.files[std::str::from_utf8(id).ok()?];
                    let pic = encrypt_name(&format!("{:?}", f.plain[0]), &f.key.aes);
                    all.extend([id, &(pic.len() as u32).to_le_bytes(), &pic].concat());
                }
                reply(&mut out, "200 OK", &all)?;
            } else if path == "/proxies.txt" {
                let list = self.proxies.lock().unwrap().clone();
                reply(&mut out, "200 OK", list.as_bytes())?;
            } else {
                // /dl/<link number>/<handle>/<from>-<to>
                let p: Vec<&str> = path.split('/').collect();
                let (a, b) = p[4].split_once('-')?;
                let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
                if p[2].parse::<usize>().ok()? < self.valid_from.load(SeqCst) {
                    reply(&mut out, "403 Forbidden", b"")?;
                    continue;
                }
                let me = &self.ips[who];
                let wait = {
                    let mut at = me.resets_at.lock().unwrap();
                    if at.is_some_and(|t| t <= Instant::now()) { *at = None; me.left.store(i64::MAX, SeqCst) }
                    if me.left.fetch_sub((b + 1 - a) as i64, SeqCst) <= 0 {
                        let t = *at.get_or_insert_with(|| Instant::now() + Duration::from_secs(me.resets_secs));
                        Some(t.saturating_duration_since(Instant::now()).as_secs())
                    } else { None }
                };
                if let Some(secs) = wait {
                    write!(out, "HTTP/1.1 509 Bandwidth Limit Exceeded\r\nX-MEGA-Time-Left: {secs}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").ok()?;
                    return None;
                }
                write!(out, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", b + 1 - a).ok()?;
                for c in self.files[p[3]].cipher[a..=b].chunks(16 * 1024) {
                    out.write_all(c).ok()?;
                    me.served.fetch_add(c.len() as u64, SeqCst);
                    if me.bytes_per_sec > 0 { std::thread::sleep(Duration::from_secs_f64(c.len() as f64 / me.bytes_per_sec as f64)) }
                }
            }
        }
    }

    fn answer(&self, cmd: &serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        if cmd["a"] == "f" {
            let sub_key = [9u8; 16];
            let mut nodes = vec![
                json!({"h": "rootroot", "p": "xxxxxxxx", "t": 1, "a": to_b64(&encrypt_name("Test share", &[3; 16])), "k": format!("rootroot:{}", to_b64(&wrap_key(&[3; 16], &SHARE)))}),
                json!({"h": "subfoldr", "p": "rootroot", "t": 1, "a": to_b64(&encrypt_name("Inner", &sub_key)), "k": format!("rootroot:{}", to_b64(&wrap_key(&sub_key, &SHARE)))}),
            ];
            for (h, f) in &self.files {
                let parent = if f.name.starts_with("in-") { "subfoldr" } else { "rootroot" };
                let fa = if f.name.contains("pic") { format!("881:1*AAAAAAAAAAA/881:0*{}", to_b64(h.as_bytes())) } else { String::new() };
                nodes.push(json!({"h": h, "fa": fa, "p": parent, "t": 0, "s": f.plain.len(), "a": to_b64(&encrypt_name(&f.name, &f.key.aes)),
                    "k": format!("rootroot:{}", to_b64(&wrap_key(&f.key.to_bytes(), &SHARE)))}));
            }
            return json!([{ "f": nodes }]);
        }
        if cmd["a"] == "ufa" {
            return json!([{"p": format!("http://127.0.0.1:{}/thumbs", self.ports[0])}]);
        }
        let h = cmd["n"].as_str().or(cmd["p"].as_str()).unwrap_or("");
        match self.files.get(h) {
            Some(f) => {
                let n = self.links.fetch_add(1, SeqCst);
                json!([{"s": f.plain.len(), "at": to_b64(&encrypt_name(&f.name, &f.key.aes)), "g": format!("http://127.0.0.1:{}/dl/{n}/{h}", self.ports[0])}])
            }
            None => json!([-9]),
        }
    }

    fn served(&self) -> u64 { self.ips.iter().map(|i| i.served.load(SeqCst)).sum() }

    /// A proxy whose traffic reaches the server as address number `who`.
    fn proxy(&self, scheme: Scheme, who: usize) -> String { self.slow_proxy(scheme, who, 0) }
    /// One that takes `ms` to connect.
    fn slow_proxy(&self, scheme: Scheme, who: usize, ms: u64) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (at, port) = (l.local_addr().unwrap(), self.ports[who]);
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                std::thread::spawn(move || -> Option<()> {
                    std::thread::sleep(Duration::from_millis(ms));
                    if scheme == Scheme::Http {
                        let mut h = Vec::new();
                        while !h.ends_with(b"\r\n\r\n") { let mut b = [0]; s.read_exact(&mut b).ok()?; h.push(b[0]) }
                        assert!(h.starts_with(b"CONNECT 127.0.0.1:"));
                        s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").ok()?;
                    } else {
                        let mut b = [0; 3]; s.read_exact(&mut b).ok()?; s.write_all(&[5, 0]).ok()?;
                        let mut b = [0; 5]; s.read_exact(&mut b).ok()?;
                        s.read_exact(&mut vec![0; b[4] as usize + 2]).ok()?;
                        s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).ok()?;
                    }
                    let up = TcpStream::connect(("127.0.0.1", port)).ok()?;
                    let (mut a, mut b) = (s.try_clone().ok()?, up.try_clone().ok()?);
                    std::thread::spawn(move || { let _ = std::io::copy(&mut a, &mut b); let _ = b.shutdown(std::net::Shutdown::Both); });
                    let (mut a, mut b) = (up, s);
                    let _ = std::io::copy(&mut a, &mut b);
                    let _ = b.shutdown(std::net::Shutdown::Both);
                    Some(())
                });
            }
        });
        format!("{}{at}", if scheme == Scheme::Socks5 { "socks5://" } else { "" })
    }
}

impl Mega {
    /// A proxy that only fetches plain pages. `sly` ones change what they pass
    /// on: always (1), or only once they've passed the test (2).
    fn plain_proxy(&self, who: usize, sly: u8) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (at, port) = (l.local_addr().unwrap(), self.ports[who]);
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                std::thread::spawn(move || -> Option<()> {
                    let mut up = TcpStream::connect(("127.0.0.1", port)).ok()?;
                    let head = |s: &mut TcpStream| {
                        let mut h = Vec::new();
                        while !h.ends_with(b"\r\n\r\n") { let mut b = [0]; s.read_exact(&mut b).ok()?; h.push(b[0]) }
                        String::from_utf8(h).ok()
                    };
                    loop {
                        let h = head(&mut s)?;
                        let Some((_, rest)) = h.strip_prefix("GET http://").and_then(|r| r.split_once('/')) else {
                            s.write_all(b"HTTP/1.1 405 No\r\nContent-Length: 0\r\n\r\n").ok()?;
                            continue;
                        };
                        let test = rest.split(' ').next()?.ends_with("/0-1023");
                        up.write_all(format!("GET /{rest}").as_bytes()).ok()?;
                        let h = head(&mut up)?;
                        let len: usize = h.split("Content-Length: ").nth(1)?.split('\r').next()?.parse().ok()?;
                        let mut body = vec![0; len];
                        up.read_exact(&mut body).ok()?;
                        if len > 0 && (sly == 1 || sly == 2 && !test) { body[len / 2] ^= 1 }
                        s.write_all(h.as_bytes()).ok()?;
                        s.write_all(&body).ok()?;
                    }
                });
            }
        });
        at.to_string()
    }
}

struct Bench { dir: PathBuf }
impl Bench {
    fn new(name: &str) -> Bench {
        let dir = std::env::temp_dir().join(format!("demuse-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Bench { dir }
    }
    fn engine(&self, m: &Mega, tweak: impl FnOnce(&mut Settings)) -> Arc<Engine> {
        Engine::start_with(Store::open(self.dir.join("data")).unwrap(), m.api(), vec![m.source()], tweak).unwrap()
    }
    fn out(&self) -> PathBuf { self.dir.join("out") }
}
impl Drop for Bench { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.dir); } }

fn list(m: &Mega) -> Listing {
    m.api().list(&Link::Folder { handle: "AbCd1234".into(), key: SHARE, sub: None }, &AtomicBool::new(false)).unwrap()
}

fn wait(e: &Engine, secs: u64, what: &str, mut ok: impl FnMut(&View) -> bool) -> View {
    let t = Instant::now();
    loop {
        let v = e.view();
        if ok(&v) { return v }
        if t.elapsed() > Duration::from_secs(secs) { panic!("timed out waiting for {what}: {:#?} route {:?} proxies {:?}", v.rows, v.route, v.proxies) }
        std::thread::sleep(Duration::from_millis(25));
    }
}
fn all_done(v: &View) -> bool { v.rows.iter().all(|r| r.status == Status::Done) }

#[test]
fn downloads_a_folder() {
    let m = Mega::start(vec![
        ("aaaaaaaa", remote("big.bin", data(5_000_003, 1), 1)), ("bbbbbbbb", remote("one.txt", data(1, 2), 2)),
        ("cccccccc", remote("empty.txt", vec![], 3)), ("dddddddd", remote("in-side.bin", data(700_000, 4), 4)),
    ], vec![ip(i64::MAX, 0, 0)]);
    let b = Bench::new("folder");
    let l = list(&m);
    assert_eq!((l.title.as_str(), l.files.len()), ("Test share", 4));
    let inner = l.files.iter().find(|f| f.name == "in-side.bin").unwrap();
    assert_eq!(inner.path, ["Inner"]);
    let e = b.engine(&m, |_| {});
    assert_eq!(e.add(&l, &l.files, &b.out()), 4);
    assert_eq!(e.add(&l, &l.files, &b.out()), 0, "already queued");
    wait(&e, 20, "folder", all_done);
    let base = b.out().join("Test share");
    for (path, h) in [("big.bin", "aaaaaaaa"), ("one.txt", "bbbbbbbb"), ("empty.txt", "cccccccc"), ("Inner/in-side.bin", "dddddddd")] {
        assert!(std::fs::read(base.join("Completed").join(path)).unwrap() == m.files[h].plain, "{path}");
    }
    assert!(!base.join("big.bin.part").exists());
    assert!(l.files.iter().all(|f| Engine::already_have(&l, f, &b.out())));
    e.shutdown();
}

#[test]
fn every_link_is_its_own_download() {
    let m = Mega::start(vec![
        ("aaaaaaaa", remote("a.bin", data(2_000_000, 1), 1)), ("bbbbbbbb", remote("b.bin", data(3_000_000, 2), 2)), ("cccccccc", remote("c.bin", data(1_000_000, 3), 3)),
    ], vec![ip(i64::MAX, 0, 2_000_000)]);
    let b = Bench::new("ops");
    let l = list(&m);
    let file = |h: &str| l.files.iter().find(|f| f.handle == h).unwrap().clone();
    let other = Listing { title: "Other".into(), is_folder: true, files: vec![file("bbbbbbbb")] };
    let e = b.engine(&m, |s| s.max_files = 1);
    e.add(&l, &[file("aaaaaaaa")], &b.out());
    let v = wait(&e, 10, "the first link", all_done);
    let o = v.current().unwrap();
    assert_eq!((o.title.as_str(), o.done, o.size, v.ops.len()), ("Test share", 2_000_000, 2_000_000, 1), "the last one stays in sight");

    e.add(&other, &other.files, &b.out());
    let v = e.view();
    let o = v.current().unwrap();
    assert_eq!((o.title.as_str(), o.size, v.ops.len()), ("Other", 3_000_000, 2));
    assert!(o.done < 1_000_000, "starts from nothing: {}", o.done);
    let other_id = o.id;

    // The first link again: a new one, as that's finished. It waits its turn.
    e.add(&l, &[file("cccccccc")], &b.out());
    let v = e.view();
    assert_eq!((v.ops.len(), v.current().unwrap().id), (3, other_id));
    let third = v.ops.iter().map(|o| o.id).max().unwrap();
    // And once more while it's unfinished: no other one.
    e.add(&l, &[file("aaaaaaaa"), file("cccccccc")], &b.out());
    let v = e.view();
    let o = v.ops.iter().find(|o| o.id == third).unwrap();
    assert_eq!((v.ops.len(), o.files, o.size), (3, 2, 3_000_000));

    // All of that is still so after a restart.
    e.shutdown();
    let e = b.engine(&m, |s| s.max_files = 1);
    let w = e.view();
    let names = |v: &View| v.ops.iter().map(|o| (o.id, o.title.clone(), o.files)).collect::<Vec<_>>();
    assert_eq!(names(&w), names(&v));

    let v = wait(&e, 15, "the third link's turn", |v| v.current().unwrap().id == third);
    assert!(v.ops.iter().find(|o| o.id == other_id).unwrap().complete());
    wait(&e, 15, "half of it", |v| v.ops.iter().any(|o| o.id == third && o.finished == 1));
    e.clear_done();
    let v = e.view();
    assert_eq!((v.ops.len(), v.ops[0].id, v.ops[0].files), (1, third, 2), "an unfinished one keeps its files");
    wait(&e, 15, "everything", all_done);
    e.clear_done();
    assert!(e.view().ops.is_empty() && e.view().current().is_none());
    e.shutdown();
}

#[test]
fn finds_copies_uploaded_separately() {
    use demuse::mega::copies::{self, Clue};
    let (pic, part) = (data(50_000, 20), data(90_000, 21));
    let mut other_pic = data(50_000, 22);
    other_pic[0] = !pic[0];
    let m = Mega::start(vec![
        ("aaaaaaaa", remote("pic.jpg", pic.clone(), 1)), ("bbbbbbbb", remote("pic (1).jpg", pic, 2)), ("cccccccc", remote("pic 2.jpg", other_pic, 3)),
        ("dddddddd", remote("x.part1.rar", part.clone(), 4)), ("eeeeeeee", remote("x.part2.rar", data(90_000, 23), 5)), ("ffffffff", remote("in-x.part1.rar", part, 6)),
        ("gggggggg", remote("blank 1", vec![0; 70_000], 7)), ("hhhhhhhh", remote("blank 2", vec![0; 70_000], 8)),
        ("iiiiiiii", remote("alone", data(123, 24), 9)),
    ], vec![ip(i64::MAX, 0, 0)]);
    let l = list(&m);
    let files: Vec<_> = l.files.iter().collect();
    let search = |slices| {
        let mut clues = vec![Clue::default(); files.len()];
        copies::look(&m.api(), &files, slices, &AtomicBool::new(false), |news| news.iter().for_each(|(i, c)| clues[*i].add(*c)));
        let (of, unsure) = copies::find(&files, &clues, |i| files[i].name.len());
        let mut pairs: Vec<_> = of.iter().enumerate().filter_map(|(i, j)| Some((files[i].name.as_str(), files[(*j)?].name.as_str()))).collect();
        pairs.sort();
        (pairs, unsure)
    };
    assert_eq!(search(false), (vec![("pic (1).jpg", "pic.jpg")], 3));
    assert_eq!(m.served(), 0, "thumbnails were enough");
    assert_eq!(search(true), (vec![("in-x.part1.rar", "x.part1.rar"), ("pic (1).jpg", "pic.jpg")], 1));
}

#[test]
fn switches_to_proxies_and_back() {
    // Address 0 is the user's own: 2 MB, then nothing for 6 s.
    let m = Mega::start(vec![("aaaaaaaa", remote("film.mp4", data(24_000_000, 5), 5))],
        vec![ip(2_000_000, 6, 0), ip(i64::MAX, 0, 600_000), ip(0, 9999, 0), ip(i64::MAX, 0, 3_000), ip(i64::MAX, 0, 600_000)]);
    let dead = { let l = TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().to_string() };
    *m.proxies.lock().unwrap() = [m.proxy(Scheme::Http, 1), m.proxy(Scheme::Http, 2), m.proxy(Scheme::Http, 3), m.proxy(Scheme::Socks5, 4), dead, "junk".into()].join("\n");
    let b = Bench::new("proxies");
    let l = list(&m);
    let e = b.engine(&m, |_| {});
    e.add(&l, &l.files, &b.out());
    use demuse::engine::RouteView;
    let v = wait(&e, 10, "the switch to proxies", |v| matches!(v.route, RouteView::Proxies { .. }) && v.speed > 0.0 && v.proxies.iter().any(|p| p.bytes > 500_000));
    let RouteView::Proxies { resets_in: Some(s) } = v.route else { panic!() };
    assert!(s <= 6);
    let v = wait(&e, 15, "the switch back", |v| matches!(v.route, RouteView::Direct | RouteView::Both) || all_done(v));
    assert!(v.proxies.iter().filter(|p| p.bytes > 0).count() >= 2, "both good proxies, HTTP and SOCKS5, were used");
    wait(&e, 40, "the end", all_done);
    assert!(std::fs::read(b.out().join("Test share/Completed/film.mp4")).unwrap() == m.files["aaaaaaaa"].plain);
    assert!(m.ips[1].served.load(SeqCst) > 500_000 && m.ips[4].served.load(SeqCst) > 500_000);
    e.shutdown();
}

#[test]
fn plain_proxies_help_and_are_not_trusted() {
    // The own connection brings a few MB, then nothing more. That has to leave
    // plenty for both proxies.
    let m = Mega::start(vec![("aaaaaaaa", remote("film.mp4", data(10_000_000, 30), 30))],
        vec![ip(1_000_000, 9999, 0), ip(i64::MAX, 0, 400_000), ip(i64::MAX, 0, 0), ip(i64::MAX, 0, 400_000)]);
    let b = Bench::new("plain");
    let l = list(&m);
    // Plain proxies are checked against the file's first block, so that has to be
    // there before they are: one connection fetches it before any other.
    let e = b.engine(&m, |s| s.conns_per_file = 1);
    e.add(&l, &l.files, &b.out());
    wait(&e, 10, "the first block", |v| v.rows[0].done >= 256 * 1024);
    *m.proxies.lock().unwrap() = [m.plain_proxy(1, 0), m.plain_proxy(2, 1), m.plain_proxy(3, 2)].join("\n");
    e.find_proxies();
    // A block from each will do: how the rest is shared out is up to chance.
    let v = wait(&e, 20, "plain proxies", |v| v.proxies.iter().filter(|p| p.bytes > 200_000).count() == 2);
    assert!(v.proxies.iter().all(|p| p.addr.scheme == Scheme::Plain));
    assert!(m.ips[2].served.load(SeqCst) < 20_000, "the one that failed the test brought nothing");
    assert!(!all_done(&e.view()));
    *m.proxies.lock().unwrap() = m.proxy(Scheme::Http, 1);
    // The sly one spoils the file. That shows, and it's downloaded again.
    wait(&e, 60, "a sound file", all_done);
    assert!(std::fs::read(b.out().join("Test share/Completed/film.mp4")).unwrap() == m.files["aaaaaaaa"].plain);
    assert!(m.served() > 13_000_000, "it took two goes");
    e.shutdown();
}

#[test]
fn proxies_only_never_touches_the_own_connection() {
    let m = Mega::start(vec![("aaaaaaaa", remote("a.bin", data(3_000_000, 6), 6))], vec![ip(i64::MAX, 0, 0), ip(i64::MAX, 0, 0)]);
    *m.proxies.lock().unwrap() = m.proxy(Scheme::Http, 1);
    let b = Bench::new("only");
    let l = list(&m);
    let e = b.engine(&m, |s| s.proxy_mode = ProxyMode::Always);
    e.add(&l, &l.files, &b.out());
    wait(&e, 20, "proxies only", all_done);
    assert_eq!(m.ips[0].served.load(SeqCst), 0);
    e.shutdown();
}

#[test]
fn continues_after_restart_and_pause() {
    let size = 12_000_000;
    let m = Mega::start(vec![("aaaaaaaa", remote("a.bin", data(size, 7), 7))], vec![ip(i64::MAX, 0, 800_000)]);
    let b = Bench::new("resume");
    let l = list(&m);
    let e = b.engine(&m, |_| {});
    e.add(&l, &l.files, &b.out());
    wait(&e, 20, "some progress", |v| v.rows[0].done > 3_000_000);
    let t = Instant::now();
    e.shutdown();
    assert!(t.elapsed() < Duration::from_secs(1) && m.served() < 8_000_000, "quitting stops at once");
    let e = b.engine(&m, |_| {});
    let v = e.view();
    assert!(v.rows[0].done > 2_500_000, "progress survived: {}", v.rows[0].done);
    let id = v.rows[0].id;
    wait(&e, 20, "more progress", |v| v.rows[0].done > 6_000_000);
    e.pause(&[id]);
    assert_eq!(e.view().rows[0].status, Status::Paused, "at {}", e.view().rows[0].done);
    std::thread::sleep(Duration::from_millis(600));
    let at = e.view().rows[0].done;
    let served = m.served();
    std::thread::sleep(Duration::from_millis(500));
    assert!(m.served() - served < 300_000, "paused means paused");
    e.resume(&[id]);
    let v = wait(&e, 5, "restart", |v| v.rows[0].status == Status::Active && v.rows[0].conns > 0);
    assert!(v.rows[0].done >= at.saturating_sub(300_000), "pausing keeps progress: {at} -> {}", v.rows[0].done);
    wait(&e, 30, "the end", all_done);
    assert!(std::fs::read(b.out().join("Test share/Completed/a.bin")).unwrap() == m.files["aaaaaaaa"].plain);
    // Each interruption costs at most one unfinished block per connection.
    assert!(m.served() < size as u64 + 2 * 7 * 256 * 1024 + 2_000_000, "served {}", m.served());
    e.shutdown();
}

#[test]
fn expired_links_bad_checksums_and_removal() {
    let mut bad = remote("bad.bin", data(400_000, 8), 8);
    bad.key.mac[0] ^= 1;
    let m = Mega::start(vec![("aaaaaaaa", remote("good.bin", data(6_000_000, 9), 9)), ("bbbbbbbb", bad)], vec![ip(i64::MAX, 0, 500_000)]);
    let b = Bench::new("odd");
    let l = list(&m);
    let e = b.engine(&m, |_| {});
    e.add(&l, &l.files, &b.out());
    wait(&e, 20, "a start", |v| v.rows.iter().any(|r| r.name == "good.bin" && r.done > 1_000_000));
    m.valid_from.store(m.links.load(SeqCst), SeqCst); // every link so far expires
    let v = wait(&e, 30, "both to end", |v| v.rows.iter().all(|r| matches!(r.status, Status::Done | Status::Failed)));
    let bad = v.rows.iter().find(|r| r.name == "bad.bin").unwrap();
    assert!(bad.status == Status::Failed && bad.error.as_ref().unwrap().contains("checksum"));
    assert!(v.rows.iter().any(|r| r.name == "good.bin" && r.status == Status::Done));
    e.resume(&[bad.id]);
    wait(&e, 20, "a retry", |v| v.rows.iter().any(|r| r.id == bad.id && r.done > 0 && r.status == Status::Active));
    e.remove(&[bad.id]);
    let t = Instant::now();
    while b.out().join("Test share/bad.bin.part").exists() {
        assert!(t.elapsed() < Duration::from_secs(8), "left behind");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(e.view().rows.len(), 1);
    e.shutdown();
}

#[test]
fn the_speed_limit_holds_and_can_be_lifted() {
    let m = Mega::start(vec![("aaaaaaaa", remote("a.bin", data(30_000_000, 10), 10))], vec![ip(i64::MAX, 0, 0)]);
    let b = Bench::new("limit");
    let l = list(&m);
    let e = b.engine(&m, |s| s.limit = 1_000_000);
    e.add(&l, &l.files, &b.out());
    wait(&e, 5, "a start", |v| v.speed > 0.0);
    std::thread::sleep(Duration::from_secs(4));
    let s = e.view().speed;
    assert!((850_000.0..1_150_000.0).contains(&s), "speed {s}");
    e.set(|s| s.limit = 0);
    wait(&e, 15, "the rest at full speed", all_done);
    e.shutdown();
}

#[test]
fn uses_the_own_connection_and_proxies_together() {
    let m = Mega::start(vec![("aaaaaaaa", remote("a.bin", data(20_000_000, 40), 40))], vec![ip(i64::MAX, 0, 150_000), ip(i64::MAX, 0, 150_000)]);
    // By then the own connection has taken all of the file, and the proxy gets
    // a long piece of that. It counts before the end of it.
    *m.proxies.lock().unwrap() = m.slow_proxy(Scheme::Http, 1, 1500);
    let b = Bench::new("both");
    let l = list(&m);
    let e = b.engine(&m, |_| {});
    e.add(&l, &l.files, &b.out());
    wait(&e, 15, "both", |v| matches!(v.route, demuse::engine::RouteView::Both) && v.proxies.iter().any(|p| p.bytes > 1_000_000));
    let served = || [0, 1].map(|i| m.ips[i].served.load(SeqCst));
    let before = served();
    std::thread::sleep(Duration::from_millis(700));
    let after = served();
    assert!(after[0] > before[0] + 100_000 && after[1] > before[1] + 100_000, "both go on: {before:?} {after:?}");
    wait(&e, 40, "the end", all_done);
    e.shutdown();
}

#[test]
fn high_priority_goes_first_and_several_at_once() {
    let names = ["aaaaaaaa", "bbbbbbbb", "cccccccc", "dddddddd", "eeeeeeee"];
    let files = names.iter().enumerate().map(|(i, n)| (*n, remote(&format!("{i}.bin"), data([40_000_000, 3_000_000, 3_000_000, 3_000_000, 9_000_000][i], 50 + i as u64), 50 + i as u8))).collect();
    let m = Mega::start(files, vec![ip(i64::MAX, 0, 1_500_000)]);
    let b = Bench::new("first");
    let l = list(&m);
    let e = b.engine(&m, |s| (s.max_files, s.conns_per_file) = (1, 1));
    e.add(&l, &l.files, &b.out());
    let id = |n: &str| e.view().rows.iter().find(|r| r.name == n).unwrap().id;
    let row = |v: &View, i: u64| v.rows.iter().find(|r| r.id == i).unwrap().clone();
    let (first, last) = (id("0.bin"), id("4.bin"));
    wait(&e, 10, "a start", |v| row(v, first).done > 500_000);
    e.move_to_top(&[id("3.bin"), id("2.bin")]);
    assert_eq!(e.view().rows.iter().map(|r| &r.name[..1]).collect::<String>(), "02314");
    e.set_high(&[last], true);
    let v = wait(&e, 10, "the important one", |v| row(v, last).conns == 2 && row(v, first).conns == 0);
    assert_eq!(row(&v, first).status, Status::Active, "its slot is kept");
    let v = wait(&e, 20, "its end", |v| row(v, last).status == Status::Done);
    assert!(row(&v, first).status != Status::Done && v.rows.iter().filter(|r| r.status == Status::Queued).count() == 3);
    wait(&e, 10, "the first again", |v| row(v, first).conns > 0);
    let rest: Vec<u64> = e.view().rows.iter().filter(|r| r.status != Status::Done).map(|r| r.id).collect();
    e.pause(&rest);
    assert!(e.view().rows.iter().filter(|r| r.status == Status::Paused).count() == 4);
    e.remove(&rest);
    assert_eq!(e.view().rows.len(), 1);
    e.add(&l, &l.files, &b.out()); // straight back in, while the old data is being deleted
    e.set(|s| s.max_files = 5);
    wait(&e, 10, "new starts", |v| v.rows.iter().filter(|r| r.status == Status::Active && r.done > 0).count() == 5);
    e.shutdown();
}

#[test]
fn sleeps_once_when_everything_has_finished() {
    use demuse::power::Power;
    let m = Mega::start(vec![("aaaaaaaa", remote("a.bin", data(1_500_000, 60), 60)), ("bbbbbbbb", remote("b.bin", data(1_500_000, 61), 61))], vec![ip(i64::MAX, 0, 400_000)]);
    let b = Bench::new("sleep");
    let l = list(&m);
    let e = b.engine(&m, |_| {});
    let slept = Arc::new(Mutex::new(vec![]));
    let s = slept.clone();
    e.on_power(move |p| { s.lock().unwrap().push(p); Err("no".into()) });
    let off = |v: &View| v.power.is_none() && v.power_in.is_none();
    e.set_power(Some(Power::Sleep));
    wait(&e, 3, "nothing to wait for", off);

    e.add(&l, &l.files[..1], &b.out());
    e.set_power(Some(Power::Sleep));
    wait(&e, 10, "a start", |v| v.rows[0].done > 0);
    e.pause(&[e.view().rows[0].id]);
    std::thread::sleep(Duration::from_millis(700));
    let v = e.view();
    assert!(v.power == Some(Power::Sleep) && v.power_in.is_none(), "pausing the last one isn't an end");
    e.resume(&[v.rows[0].id]);
    let v = wait(&e, 15, "the countdown", |v| v.power_in.is_some());
    assert!(all_done(&v) && v.power_in.unwrap() > 55);
    e.add(&l, &l.files[1..], &b.out());
    let v = wait(&e, 5, "a file added meanwhile", |v| v.power_in.is_none());
    assert_eq!(v.power, Some(Power::Sleep), "still to come");
    wait(&e, 15, "the countdown again", |v| v.power_in.is_some());
    assert!(slept.lock().unwrap().is_empty());
    e.power_now();
    let v = wait(&e, 3, "sleep", |v| off(v) && v.notice.is_some());
    assert!(v.notice.unwrap().contains("sleep: no"));
    assert_eq!(*slept.lock().unwrap(), [Power::Sleep]);

    e.clear_done();
    std::fs::remove_dir_all(b.out()).unwrap();
    e.add(&l, &l.files, &b.out());
    wait(&e, 20, "more downloads", all_done);
    std::thread::sleep(Duration::from_millis(600));
    assert!(off(&e.view()), "only that once");

    // A command runs at once, and says so if it fails.
    e.dismiss_notice();
    e.clear_done();
    std::fs::remove_dir_all(b.out()).unwrap();
    e.set(|s| s.after_command = if cfg!(windows) { format!("echo ran> \"{}\\ran\"& exit 3", b.dir.display()) } else { format!("echo ran > '{}/ran'; exit 3", b.dir.display()) });
    e.add(&l, &l.files[..1], &b.out());
    e.set_power(Some(Power::Command));
    let v = wait(&e, 15, "the command", |v| off(v) && v.notice.is_some());
    assert!(v.notice.unwrap().contains("error 3") && std::fs::read_to_string(b.dir.join("ran")).unwrap().trim() == "ran");
    e.shutdown();
}

#[test]
fn another_upload_of_the_same_file_continues_it() {
    let (f, mut other) = (data(6_000_000, 70), data(6_000_000, 71));
    other[..100].copy_from_slice(&f[..100]);
    let m = Mega::start(vec![
        ("aaaaaaaa", remote("a.bin", f.clone(), 1)), ("bbbbbbbb", remote("renamed.bin", f.clone(), 2)), ("cccccccc", remote("a.bin", other, 3)),
    ], vec![ip(i64::MAX, 0, 300_000)]);
    let b = Bench::new("kin");
    let l = list(&m);
    let file = |h: &str| l.files.iter().find(|f| f.handle == h).unwrap().clone();
    let e = b.engine(&m, |_| {});
    let no = AtomicBool::new(false);
    e.add(&l, &[file("aaaaaaaa")], &b.out());
    let v = wait(&e, 20, "a part of it", |v| v.rows[0].done > 2_000_000);
    let id = v.rows[0].id;
    e.pause(&[id]);
    let had = e.view().rows[0].done;

    let kins = e.kin(&[file("cccccccc"), file("bbbbbbbb")], &no);
    assert_eq!(kins.iter().map(|(i, k)| (*i, k.id, k.same, k.going)).collect::<Vec<_>>(), [(1, id, false, false)], "only the one with the same contents");
    let kins = e.kin(&[file("aaaaaaaa")], &no);
    assert!(kins[0].1.same);
    let before = m.served();
    e.adopt(id, &file("bbbbbbbb"));
    wait(&e, 30, "the rest", all_done);
    let done = std::fs::read(b.out().join("Test share/Completed/a.bin")).unwrap();
    assert!(done == f, "under its first name, and whole");
    let more = m.served() - before;
    assert!(more < 6_000_000 - had + 800_000, "{more} for the {} missing", 6_000_000 - had);
    e.shutdown();
}
