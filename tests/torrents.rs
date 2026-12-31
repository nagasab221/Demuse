//! Torrents between two Demuses on this computer, without any network.

use demuse::engine::store::{ProxyMode, Share, Settings, Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::torrent::meta::Info;
use demuse::torrent::native::{Dict, Value};
use demuse::torrent::{New, Part, Row, Torrents};
use sha1::{Digest, Sha1};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PIECE: usize = 32 * 1024;

fn data(n: usize, seed: u64) -> Vec<u8> {
    let mut r = fastrand::Rng::with_seed(seed);
    (0..n).map(|_| r.u8(..)).collect()
}

/// Makes a torrent; one file without a folder if its name is the torrent's.
fn make(name: &str, files: &[(&str, &[u8])], trackers: &[&str]) -> Vec<u8> {
    let all: Vec<u8> = files.iter().flat_map(|f| f.1.iter().copied()).collect();
    let pieces: Vec<u8> = all.chunks(PIECE).flat_map(|c| Sha1::digest(c).to_vec()).collect();
    let info = Dict::default().with("name", name).with("piece length", PIECE).with("pieces", pieces);
    let info = if files.len() == 1 && files[0].0 == name { info.with("length", files[0].1.len()) } else {
        info.with("files", files.iter().map(|(p, d)| Value::from(Dict::default().with("length", d.len()).with("path", p.split('/').map(Value::from).collect::<Vec<_>>()))).collect::<Vec<_>>())
    };
    let mut d = Dict::default().with("info", info);
    if let Some(t) = trackers.first() {
        d = d.with("announce", *t).with("announce-list", trackers.iter().map(|t| Value::from(vec![Value::from(*t)])).collect::<Vec<_>>());
    }
    d.encode()
}

struct Demuse {
    dir: PathBuf,
    eng: Arc<Engine>,
    t: Arc<Torrents>,
    port: u16,
}

impl Demuse {
    fn new(name: &str) -> Demuse {
        let dir = std::env::temp_dir().join(format!("demuse-t-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self::open(dir)
    }

    fn open(dir: PathBuf) -> Demuse {
        let store = Store::open(dir.join("data")).unwrap();
        if store.read("settings.json").is_none() {
            let s = Settings { dest: dir.join("m"), torrent_dest: dir.join("down"), torrent_public: false, proxy_torrents: false, ..Default::default() };
            store.write("settings.json", &serde_json::to_vec(&s).unwrap()).unwrap();
        }
        let eng = Engine::start(store, Api::default()).unwrap();
        // Not one that the system may give to somebody else in the meantime.
        let port = std::iter::repeat_with(|| fastrand::u16(12_000..32_000)).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()).unwrap();
        let fixed = Dict::default().with("listen_interfaces", format!("127.0.0.1:{port}").as_str()).with("enable_dht", false).with("enable_lsd", false).with("enable_upnp", false).with("enable_natpmp", false)
            .with("allow_multiple_connections_per_ip", true).with("min_reconnect_time", 1i64);
        let t = Torrents::start_with(Store::open(dir.join("data/torrents")).unwrap(), eng.clone(), fixed).unwrap();
        Demuse { dir, eng, t, port }
    }

    fn down(&self) -> PathBuf { self.dir.join("down") }

    fn put(&self, path: &str, d: &[u8]) {
        let p = self.down().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, d).unwrap();
    }

    fn has(&self, path: &str, d: &[u8]) -> bool { std::fs::read(self.down().join(path)).is_ok_and(|x| x == d) }

    fn new_one(&self, torrent: &[u8], from: Option<&Demuse>) -> New {
        New { torrent: Some(torrent.into()), dest: self.down(), peers: from.map(|f| ("127.0.0.1".into(), f.port)).into_iter().collect(), ..Default::default() }
    }

    fn row(&self, id: u64) -> Row { self.t.view().rows.into_iter().find(|r| r.j.id == id).expect("on the list") }

    fn until(&self, id: u64, what: &str, f: impl Fn(&Row) -> bool) -> Row {
        let t = Instant::now();
        loop {
            let r = self.row(id);
            if f(&r) { return r }
            // After a first try that failed, libtorrent waits a minute.
            assert!(t.elapsed() < Duration::from_secs(90), "{what}: {r:?}, {:?}, port {}, {:?}", self.t.detail(id, Part::Peers).peers, self.t.view().port, self.t.view().deaf);
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    fn done(&self, id: u64) -> Row { self.until(id, "isn't done", |r| r.j.status.0 == Status::Done) }

    /// Has these files already and shares them.
    fn share(&self, torrent: &[u8]) -> u64 {
        let id = self.t.add(self.new_one(torrent, None)).unwrap();
        self.t.set_share(&[id], Some(Share::Forever));
        self.until(id, "doesn't share", |r| r.j.status.0 == Status::Done && r.j.sharing && r.running && r.task.is_none());
        id
    }

    fn close(self) -> PathBuf {
        self.t.shutdown();
        self.eng.shutdown();
        self.dir.clone()
    }
}

fn gone(p: &Path) { std::fs::remove_dir_all(p).unwrap(); }

#[test]
fn downloads_chooses_shares_and_carries_on() {
    let (a, b, c) = (data(700_000, 1), data(300_000, 2), data(90_000, 3));
    let files: [(&str, &[u8]); 3] = [("a.bin", &a), ("sub/b?.bin", &b), ("c.txt", &c)];
    let tor = make("Set", &files, &[]);
    let (s, d) = (Demuse::new("seed1"), Demuse::new("get1"));
    for (n, x) in &files { s.put(&format!("Set/{}", if cfg!(windows) { n.replace('?', "_") } else { n.to_string() }), x) }
    let sid = s.share(&tor);
    assert!(s.row(sid).j.found, "it was there before");

    // Without the last file.
    let id = d.t.add(New { prio: "440".into(), ..d.new_one(&tor, Some(&s)) }).unwrap();
    assert!(d.t.add(d.new_one(&tor, None)).unwrap_err().contains("already"));
    let r = d.done(id);
    assert_eq!((r.j.size, r.j.done, r.j.sharing, r.j.found), (1_000_000, 1_000_000, false, false));
    assert!(d.has("Set/a.bin", &a) && d.has("Set/sub/b_.bin", &b) && !d.down().join("Set/c.txt").exists(), "a name for every drive");
    assert_eq!(d.t.target(id), Some(d.down().join("Set")));
    d.until(id, "still runs", |r| !r.running);
    let left: Vec<_> = std::fs::read_dir(d.down()).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(left, ["Set"], "nothing else is left in the folder");
    s.until(sid, "didn't count", |r| r.j.given >= 1_000_000 && r.ratio() > 0.9);

    // Now that one too.
    d.t.choose(id, "444");
    assert_eq!(d.row(id).j.status.0, Status::Queued);
    let r = d.done(id);
    assert!(r.j.size == 1_090_000 && d.has("Set/c.txt", &c), "{r:?}");
    assert_eq!(d.t.detail(id, Part::Files).files, [700_000, 300_000, 90_000]);
    assert_eq!(d.t.detail(id, Part::Pieces).map, "2".repeat(1_090_000usize.div_ceil(PIECE)));

    // Shares on demand, and only then.
    d.t.share(&[id], true);
    d.until(id, "doesn't share", |r| r.running && r.task.is_none());
    d.t.share(&[id], false);
    d.until(id, "still shares", |r| !r.running && r.j.status.0 == Status::Done);
    std::fs::remove_file(d.down().join("Set/a.bin")).unwrap();
    d.t.share(&[id], true);
    let r = d.until(id, "shares what's gone", |r| !r.j.sharing);
    assert!(r.j.note.is_some() && r.j.status.0 == Status::Done && !d.down().join("Set/a.bin").exists(), "{r:?}");
    // A check finds that out as well, and fetches it again.
    d.t.recheck(&[id]);
    d.until(id, "didn't look", |r| r.j.status.0 != Status::Done);
    d.done(id);
    assert!(d.has("Set/a.bin", &a));

    // Removing leaves the files, unless they're to go too.
    d.t.remove(&[id]);
    assert!(d.t.view().rows.is_empty() && d.has("Set/a.bin", &a));
    let id = d.t.add(d.new_one(&tor, None)).unwrap();
    let r = d.done(id);
    assert!(r.j.found && r.j.got == 0, "what's there isn't fetched again");
    d.put("Set/mine.txt", b"mine");
    d.t.remove_with(&[id], true);
    let t = Instant::now();
    while (d.down().join("Set/a.bin").exists() || d.down().join("Set/sub").exists()) && t.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(50)) }
    assert!(!d.down().join("Set/a.bin").exists() && !d.down().join("Set/sub").exists() && d.has("Set/mine.txt", b"mine"));
    gone(&s.close());
    gone(&d.close());
}

#[test]
fn survives_a_restart_and_obeys_the_limits() {
    let a = data(3_000_000, 4);
    let tor = make("one.bin", &[("one.bin", &a)], &[]);
    let (s, d) = (Demuse::new("seed2"), Demuse::new("get2"));
    s.put("one.bin", &a);
    s.share(&tor);
    d.eng.set(|x| x.limit = 300 * 1024);
    let id = d.t.add(d.new_one(&tor, Some(&s))).unwrap();
    d.until(id, "doesn't start", |r| r.j.done > 200_000);
    let (n, t) = (d.row(id).j.got, Instant::now());
    std::thread::sleep(Duration::from_secs(3));
    let rate = (d.row(id).j.got - n) as f64 / t.elapsed().as_secs_f64();
    assert!((150e3..450e3).contains(&rate), "{rate} instead of 307200");
    d.eng.set(|x| x.snail = true);
    // What was on its way still comes. Then it's slow, and evenly so.
    std::thread::sleep(Duration::from_millis(3500));
    let (from, mut last, mut most) = (d.row(id).j.got, d.row(id).j.got, 0);
    for _ in 0..8 {
        std::thread::sleep(Duration::from_secs(1));
        let n = d.row(id).j.got;
        (most, last) = (most.max(n - last), n);
    }
    assert!((60 << 10..400 << 10).contains(&(last - from)) && most < 130 << 10, "{} in 8 seconds of snail mode, {most} in one", last - from);
    assert!(d.t.detail(id, Part::Peers).peers.iter().any(|p| p.progress == 1_000_000), "the other one has all of it");

    d.t.pause(&[id]);
    d.until(id, "still runs", |r| !r.running && r.j.status.0 == Status::Paused);
    let had = d.row(id).j.done;
    d.t.resume(&[id]);
    d.until(id, "doesn't go on", |r| r.running);
    let dir = d.close();
    let d = Demuse::open(dir);
    d.eng.set(|x| (x.snail, x.limit) = (false, 0));
    let r = d.row(id);
    assert!(r.j.done >= had && had > 200_000, "{} after {had}", r.j.done);
    let r = d.done(id);
    assert!(d.has("one.bin", &a) && r.j.got < 3_300_000, "fetched {} for 3000000", r.j.got);
    // The list stays when it's opened once more, and nothing runs for it.
    let dir = d.close();
    let d = Demuse::open(dir);
    std::thread::sleep(Duration::from_millis(500));
    assert!(d.row(id).j.status.0 == Status::Done && d.t.view().port == 0);
    gone(&s.close());
    gone(&d.close());
}

#[test]
fn an_even_download_shows_an_even_speed() {
    let a = data(18_000_000, 9);
    let tor = make("even.bin", &[("even.bin", &a)], &[]);
    let (s, d) = (Demuse::new("seed-even"), Demuse::new("get-even"));
    s.put("even.bin", &a);
    s.share(&tor);
    d.eng.set(|x| x.limit = 1 << 20);
    let id = d.t.add(d.new_one(&tor, Some(&s))).unwrap();
    d.until(id, "doesn't start", |r| r.j.got > 0);
    // The speed is shown over eight seconds.
    std::thread::sleep(Duration::from_secs(9));
    let (mut low, mut high) = (f64::MAX, 0f64);
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        let v = d.t.view().speed;
        (low, high) = (low.min(v), high.max(v));
    }
    assert!(d.row(id).running, "it was over too soon");
    assert!(low > 800e3 && high < low * 1.4, "between {low:.0} and {high:.0}, with a limit of 1048576");
    gone(&d.close());
    gone(&s.close());
}

#[test]
fn a_magnet_link_and_nothing_overwritten() {
    let (a, b) = (data(400_000, 5), data(200_000, 6));
    let tor = make("Pair", &[("a.bin", &a), ("b.bin", &b)], &[]);
    let info = Info::read(&tor).unwrap();
    let (s, d) = (Demuse::new("seed3"), Demuse::new("get3"));
    s.put("Pair/a.bin", &a);
    s.put("Pair/b.bin", &b);
    s.share(&tor);

    // Looked at first, as in the window.
    let magnet = format!("{}&x.pe=127.0.0.1:{}", info.magnet, s.port);
    assert!(d.t.look("magnet:?dn=x").is_err());
    let look = d.t.look(&magnet).unwrap();
    let t = Instant::now();
    let found = loop {
        if let Some(f) = d.t.looked(look).unwrap().found { break f.unwrap() }
        assert!(t.elapsed() < Duration::from_secs(15), "nothing found");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!((found.1.files.len(), found.1.total(), found.1.name.as_str()), (2, 600_000, "Pair"));
    d.t.unlook(look);
    assert!(!d.down().exists(), "looking leaves nothing");

    // Someone else's files are in the way: one that has nothing to do with it...
    d.put("Pair/a.bin", b"my own notes");
    let id = d.t.add(New { magnet: magnet.clone(), dest: d.down(), ..Default::default() }).unwrap();
    let r = d.done(id);
    assert!(r.j.known && d.has("Pair/a.bin", b"my own notes") && d.has("Pair (2)/a.bin", &a) && d.has("Pair (2)/b.bin", &b), "{r:?}");
    assert_eq!(d.t.target(id), Some(d.down().join("Pair (2)")));
    d.t.remove_with(&[id], true);
    // ... one that's larger...
    d.put("Pair/a.bin", &data(500_000, 9));
    let id = d.t.add(d.new_one(&found.0, Some(&s))).unwrap();
    d.done(id);
    assert!(d.has("Pair/a.bin", &data(500_000, 9)));
    d.t.remove_with(&[id], true);
    std::thread::sleep(Duration::from_secs(2));
    assert!(!d.down().join("Pair (2)").exists() && !d.down().join("Pair (3)").exists());
    // ... and one of two, next to a half that belongs to it.
    let mut half = a.clone();
    half[200_000..].fill(0);
    d.put("Pair/a.bin", &half);
    d.put("Pair/b.bin", &data(150_000, 10));
    let id = d.t.add(d.new_one(&tor, Some(&s))).unwrap();
    let r = d.done(id);
    assert!(d.has("Pair/a.bin", &a) && d.has("Pair/b.bin", &data(150_000, 10)) && d.has("Pair/b (2).bin", &b), "{r:?}");
    assert!(r.j.got < 500_000, "the half was used, but {} came", r.j.got);
    gone(&s.close());
    gone(&d.close());
}

#[test]
fn moves_renames_and_plays_on_the_way() {
    let a = data(24_000_000, 7);
    let tor = make("Film", &[("film.mkv", &a), ("info.txt", b"hello")], &["udp://127.0.0.1:9/announce"]);
    let (s, d) = (Demuse::new("seed4"), Demuse::new("get4"));
    s.put("Film/film.mkv", &a);
    s.put("Film/info.txt", b"hello");
    s.share(&tor);
    // The whole takes 24 seconds at this speed.
    d.eng.set(|x| x.limit = 1000 * 1024);
    let id = d.t.add(New { later: true, ..d.new_one(&tor, Some(&s)) }).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(d.row(id).j.status.0 == Status::Paused && !d.down().exists());
    assert_eq!(d.t.film(id), Some(0));

    // A player jumps to where it would be only after 16 seconds.
    let link = d.t.link(id, 0).unwrap();
    let (host, path) = link.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let get = |range: &str| {
        let mut c = std::net::TcpStream::connect(host).unwrap();
        write!(c, "GET /{path} HTTP/1.1\r\nHost: x\r\nRange: bytes={range}\r\n\r\n").unwrap();
        let mut b = vec![];
        c.read_to_end(&mut b).unwrap();
        let at = b.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        b.split_off(at)
    };
    let t = Instant::now();
    assert!(get("16000000-16299999") == a[16_000_000..16_300_000]);
    let r = d.row(id);
    assert!(t.elapsed() < Duration::from_secs(7) && r.j.status.0 == Status::Active && r.j.done < 10_000_000, "took {:?} at {}", t.elapsed(), r.j.done);
    d.eng.set(|x| x.limit = 0);
    assert!(get("0-23999999") == a);
    let mut c = std::net::TcpStream::connect(host).unwrap();
    c.write_all(b"GET /guess/film.mkv HTTP/1.1\r\n\r\n").unwrap();
    let mut b = String::new();
    c.read_to_string(&mut b).unwrap();
    assert!(b.starts_with("HTTP/1.1 404"));
    d.done(id);

    // More trackers; the ones it has don't count.
    assert_eq!(d.t.track(id, &["udp://127.0.0.1:9/announce".into(), "http://127.0.0.1:9/announce".into()]), 1);
    assert_eq!(d.t.detail(id, Part::Trackers).trackers.len(), 2);

    let other = d.dir.join("other");
    d.t.move_to(&[id], &other);
    d.until(id, "isn't moved", |r| r.j.dest == other);
    assert!(std::fs::read(other.join("Film/film.mkv")).unwrap() == a && !d.down().join("Film").exists());
    d.t.rename(id, "My: Film");
    let t = Instant::now();
    while d.t.target(id) != Some(other.join("My_ Film")) { assert!(t.elapsed() < Duration::from_secs(5)); std::thread::sleep(Duration::from_millis(50)) }
    assert!(other.join("My_ Film/film.mkv").exists() && !other.join("Film").exists());
    // And it can still be shared from there.
    d.t.share(&[id], true);
    std::thread::sleep(Duration::from_secs(1));
    let r = d.until(id, "doesn't share", |r| r.running && r.task.is_none());
    assert!(r.j.sharing && r.j.note.is_none(), "{r:?}");
    gone(&s.close());
    gone(&d.close());
}

#[test]
fn waits_its_turn_and_stops_at_the_ratio() {
    let all: Vec<Vec<u8>> = (0..3).map(|n| data(600_000, 20 + n)).collect();
    let (s, d) = (Demuse::new("seed5"), Demuse::new("get5"));
    let tors: Vec<Vec<u8>> = all.iter().enumerate().map(|(n, a)| make(&format!("{n}.bin"), &[(&format!("{n}.bin"), a)], &[])).collect();
    for (n, a) in all.iter().enumerate() { s.put(&format!("{n}.bin"), a) }
    let sid: Vec<u64> = tors.iter().map(|t| s.share(t)).collect();
    d.eng.set(|x| (x.limit, x.max_torrents) = (250 * 1024, 1));
    let ids: Vec<u64> = tors.iter().map(|t| d.t.add(d.new_one(t, Some(&s))).unwrap()).collect();
    d.until(ids[0], "doesn't start", |r| r.j.status.0 == Status::Active && r.j.done > 0);
    assert!(ids[1..].iter().all(|i| d.row(*i).j.status.0 == Status::Queued));
    d.t.set_high(&[ids[2]], true);
    d.until(ids[2], "isn't let through", |r| r.j.status.0 == Status::Active);
    assert_eq!(d.row(ids[1]).j.status.0, Status::Queued);
    d.t.pause_all(true);
    for i in &ids { d.until(*i, "still runs", |r| !r.running && r.j.status.0 == Status::Queued); }
    d.eng.set(|x| (x.limit, x.share, x.share_ratio) = (0, Share::Ratio, 50));
    d.t.pause_all(false);
    for i in &ids { d.done(*i); }
    assert!(ids.iter().all(|i| d.row(*i).j.sharing), "until half is given back");
    // Somebody new takes one from there alone.
    s.t.share(&sid, false);
    let e = Demuse::new("third5");
    let id = e.t.add(e.new_one(&tors[1], Some(&d))).unwrap();
    e.done(id);
    let r = d.until(ids[1], "goes on sharing", |r| !r.j.sharing);
    assert!(r.ratio() >= 0.5 && d.row(ids[0]).j.sharing);

    // Torrent files that appear in a folder add themselves.
    let watch = d.dir.join("watch");
    std::fs::create_dir_all(&watch).unwrap();
    let extra = data(50_000, 30);
    std::fs::write(watch.join("old.torrent"), make("old.bin", &[("old.bin", &extra)], &[])).unwrap();
    d.eng.set(|x| (x.watch_folder, x.watch_quiet, x.torrent_tidy) = (Some(watch.clone()), true, true));
    std::thread::sleep(Duration::from_secs(5));
    d.put("new.bin", &extra);
    std::fs::write(watch.join("new.torrent"), make("new.bin", &[("new.bin", &extra)], &[])).unwrap();
    let t = Instant::now();
    while d.t.view().rows.len() < 4 || d.t.view().rows[3].j.status.0 != Status::Done { assert!(t.elapsed() < Duration::from_secs(15), "wasn't picked up"); std::thread::sleep(Duration::from_millis(50)) }
    assert_eq!(d.t.view().rows[3].j.name, "new.bin");
    assert!(!watch.join("new.torrent").exists() && watch.join("old.torrent").exists());
    for x in [s, d, e] { gone(&x.close()) }
}

/// A free film whose link and torrent file name no tracker, over the real
/// network: `cargo test --test torrents real_ -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_without_trackers() {
    let name = std::env::var("DEMUSE_CASE").unwrap_or("plain".into());
    let dir = std::env::temp_dir().join(format!("demuse-t-real-{name}-{}", std::process::id()));
    let store = Store::open(dir.join("data")).unwrap();
    let s = Settings { dest: dir.join("m"), torrent_dest: dir.join("down"), torrent_public: std::env::var("DEMUSE_PUBLIC").is_ok(), ..Default::default() };
    store.write("settings.json", &serde_json::to_vec(&s).unwrap()).unwrap();
    let eng = Engine::start(store, Api::default()).unwrap();
    let t = Torrents::start(Store::open(dir.join("data/torrents")).unwrap(), eng.clone()).unwrap();
    let torrent = std::env::var("DEMUSE_TORRENT").ok().map(|p| std::fs::read(p).unwrap());
    let magnet = if torrent.is_some() { String::new() } else { "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10".into() };
    t.add(New { torrent, magnet, dest: dir.join("down"), ..Default::default() }).unwrap();
    let begin = Instant::now();
    let mut last = String::new();
    while begin.elapsed() < Duration::from_secs(45) {
        let v = t.view();
        let r = &v.rows[0];
        let now = format!("{:?} known {} peers {} seeds {} of {}/{} got {} MB {:?} deaf {:?}", r.j.status.0, r.j.known, r.live.peers, r.live.seeds, r.live.known_peers, r.live.known_seeds, r.j.done >> 20, r.j.error, v.deaf);
        if now != last { println!("{name} {:>4.1}s {now}", begin.elapsed().as_secs_f64()); last = now }
        if r.j.done > 12 << 20 { break }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Ok(k) = std::env::var("DEMUSE_KEEP") {
        for f in std::fs::read_dir(dir.join("data/torrents")).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "torrent")) { std::fs::copy(f.path(), &k).unwrap(); }
    }
    t.shutdown(); eng.shutdown();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A little of everything that the smart proxies need: a list of proxies, a
/// tracker to test them with, and the proxies, which note where they lead.
fn world(good: bool) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let led: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let line = |s: &mut TcpStream| {
        let (mut h, mut b) = (vec![], [0]);
        while !h.ends_with(b"\r\n\r\n") && s.read(&mut b).is_ok_and(|n| n == 1) { h.push(b[0]) }
        String::from_utf8_lossy(&h).into_owned()
    };
    let mut list = String::new();
    for n in 0..3 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        list += &format!("127.0.0.1:{}\n", l.local_addr().unwrap().port());
        let led = led.clone();
        std::thread::spawn(move || for mut s in l.incoming().flatten() {
            let led = led.clone();
            std::thread::spawn(move || {
                let head = line(&mut s);
                let Some(to) = head.strip_prefix("CONNECT ").and_then(|h| h.split(' ').next()) else { return };
                // One of them only leads to places it likes.
                let up = if n == 0 || !good { None } else { TcpStream::connect(to).ok() };
                let Some(mut up) = up else { let _ = s.write_all(b"HTTP/1.1 403 No\r\n\r\n"); return };
                led.lock().unwrap().push(to.into());
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
                let (mut a, mut b) = (s.try_clone().unwrap(), up.try_clone().unwrap());
                std::thread::spawn(move || { let _ = std::io::copy(&mut a, &mut b); let _ = b.shutdown(std::net::Shutdown::Both); });
                let _ = std::io::copy(&mut up, &mut s);
                let _ = s.shutdown(std::net::Shutdown::Both);
            });
        });
    }
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || for mut s in l.incoming().flatten() {
        let h = line(&mut s);
        let b = if h.starts_with("GET /list") { list.clone() } else { "d14:failure reason4:whate".into() };
        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{b}", b.len()).as_bytes());
    });
    (base, led)
}

impl Demuse {
    /// With smart proxies for torrents.
    fn smart(name: &str, base: &str, mode: ProxyMode) -> Demuse {
        let dir = std::env::temp_dir().join(format!("demuse-t-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(dir.join("data")).unwrap();
        let s = Settings { dest: dir.join("m"), torrent_dest: dir.join("down"), torrent_public: false, proxy_mode: mode, ..Default::default() };
        store.write("settings.json", &serde_json::to_vec(&s).unwrap()).unwrap();
        let eng = Engine::start_with(store, Api::at(base), vec![format!("{base}/list")], |_: &mut Settings| {}).unwrap();
        eng.set_aims(vec![format!("{base}/announce")]);
        let port = fastrand::u16(12_000..32_000);
        let fixed = Dict::default().with("listen_interfaces", format!("127.0.0.1:{port}").as_str()).with("enable_dht", false).with("enable_lsd", false).with("enable_upnp", false).with("enable_natpmp", false)
            .with("allow_multiple_connections_per_ip", true).with("min_reconnect_time", 1i64).with("near", true);
        let t = Torrents::start_with(Store::open(dir.join("data/torrents")).unwrap(), eng.clone(), fixed).unwrap();
        Demuse { dir, eng, t, port }
    }
}

#[test]
fn free_proxies_lead_to_peers() {
    let a = data(9_000_000, 77);
    let tor = make("Set", &[("p.bin", &a)], &[]);
    let s = Demuse::new("seed-p");
    s.put("Set/p.bin", &a);
    s.share(&tor);
    let peer = format!("127.0.0.1:{}", s.port);

    // Only by proxies: nothing goes to the peer directly.
    let (base, led) = world(true);
    let d = Demuse::smart("get-p", &base, ProxyMode::Always);
    let id = d.t.add(d.new_one(&tor, Some(&s))).unwrap();
    d.done(id);
    assert!(d.has("Set/p.bin", &a) && led.lock().unwrap().contains(&peer));
    let v = d.eng.view();
    assert!(v.proxies.iter().any(|p| p.torrents && !p.mega && p.bytes >= 9_000_000), "all of it came by proxies: {:?}", v.proxies);
    gone(&d.close());

    // Without a single good one, nothing comes; with the own connection allowed, all of it.
    let (base, led) = world(false);
    let d = Demuse::smart("get-q", &base, ProxyMode::Always);
    let id = d.t.add(d.new_one(&tor, Some(&s))).unwrap();
    std::thread::sleep(Duration::from_secs(5));
    assert!(d.row(id).j.done == 0 && d.eng.view().peers_wait && led.lock().unwrap().is_empty());
    d.eng.set(|s| s.proxy_mode = ProxyMode::Auto);
    d.done(id);
    assert!(d.has("Set/p.bin", &a));
    gone(&d.close());
    gone(&s.close());
}
