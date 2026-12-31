//! Extracting archives that finished downloading, made with 7-Zip and tar.

use demuse::engine::store::{Settings, Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::torrent::native::Dict;
use demuse::torrent::Torrents;
use demuse::unpack::{find, unpack, List, Meter, State, Trouble, Unpacker};
use demuse::web::Files;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("demuse-u-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn data(n: usize, seed: u64) -> Vec<u8> {
    let mut r = fastrand::Rng::with_seed(seed);
    (0..n).map(|_| r.u8(..)).collect()
}

fn pack(at: &Path, args: &[&str]) {
    let o = Command::new(args[0]).args(&args[1..]).current_dir(at).output().unwrap();
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

fn go(p: &Path, password: &str) -> Result<demuse::unpack::Done, Trouble> {
    unpack(&find(p).map_err(Trouble::Failed)?, password, &Meter::default(), &AtomicBool::new(false), &|_| {})
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// A folder with "in/Stuff/{a.bin,deep/b.txt}" and "in/{one,two}.txt".
fn stuff(d: &Path) -> Vec<u8> {
    let a = data(2_500_000, 1);
    std::fs::create_dir_all(d.join("in/Stuff/deep")).unwrap();
    std::fs::write(d.join("in/Stuff/a.bin"), &a).unwrap();
    std::fs::write(d.join("in/Stuff/deep/b.txt"), "b").unwrap();
    std::fs::write(d.join("in/one.txt"), "1").unwrap();
    std::fs::write(d.join("in/two.txt"), "2").unwrap();
    a
}

#[test]
fn every_kind_comes_out_whole() {
    let d = dir("kinds");
    let a = stuff(&d);
    let i = d.join("in");
    pack(&i, &["7z", "a", "../loose.zip", "one.txt", "two.txt"]);
    pack(&i, &["7z", "a", "../whole.7z", "Stuff"]);
    pack(&i, &["7z", "a", "-tzip", "-v1m", "../parts.zip", "Stuff"]);
    pack(&i, &["7z", "a", "-v900k", "../split.7z", "one.txt", "Stuff"]);
    pack(&i, &["tar", "-czf", "../src-1.0.tar.gz", "Stuff"]);
    pack(&i, &["tar", "--zstd", "-cf", "../z.tar.zst", "one.txt", "two.txt"]);
    std::fs::write(d.join("other.7z"), "not part of anything").unwrap();

    // Several files get a folder of the archive's name.
    let r = go(&d.join("loose.zip"), "").unwrap();
    assert_eq!((r.folder.clone(), r.warning), (d.join("loose"), None));
    assert_eq!(names(&r.folder), ["one.txt", "two.txt"]);
    assert!(!d.join("loose.zip").exists());
    // One folder comes as it is, next to one that's there already.
    for (n, to) in [("whole.7z", "Stuff"), ("parts.zip.002", "Stuff (2)"), ("src-1.0.tar.gz", "Stuff (3)")] {
        let r = go(&d.join(n), "").unwrap_or_else(|e| panic!("{n}: {e:?}"));
        assert_eq!(r.folder, d.join(to), "{n}");
        assert!(std::fs::read(r.folder.join("a.bin")).unwrap() == a && r.folder.join("deep/b.txt").exists());
    }
    assert_eq!(go(&d.join("split.7z.001"), "").unwrap().folder, d.join("split"));
    assert_eq!(go(&d.join("z.tar.zst"), "").unwrap().folder, d.join("z"));
    assert_eq!(names(&d), ["Stuff", "Stuff (2)", "Stuff (3)", "in", "loose", "other.7z", "split", "z"], "archives gone, nothing else");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn whatever_goes_wrong_the_archive_stays() {
    let d = dir("wrong");
    stuff(&d);
    let i = d.join("in");
    pack(&i, &["7z", "a", "-v900k", "../split.7z", "Stuff"]);
    pack(&i, &["7z", "a", "-mx0", "../bad.zip", "Stuff"]);
    pack(&i, &["7z", "a", "-psecret", "-mhe=on", "../hidden.7z", "Stuff"]);
    pack(&i, &["7z", "a", "-psecret", "../names.zip", "Stuff"]);
    pack(&i, &["tar", "-czf", "../cut.tar.gz", "Stuff"]);
    std::fs::rename(d.join("split.7z.002"), d.join("kept")).unwrap();
    let mut b = std::fs::read(d.join("bad.zip")).unwrap();
    b[1_000_000] ^= 1;
    std::fs::write(d.join("bad.zip"), &b).unwrap();
    let c = std::fs::read(d.join("cut.tar.gz")).unwrap();
    std::fs::write(d.join("cut.tar.gz"), &c[..c.len() / 2]).unwrap();
    std::fs::write(d.join("junk.rar"), data(5000, 3)).unwrap();
    let before = names(&d);
    let failed = |n: &str| match go(&d.join(n), "") { Err(Trouble::Failed(s)) => s, o => panic!("{n}: {o:?}") };
    assert_eq!(failed("split.7z.001"), "Part 2 of this archive is missing");
    assert!(failed("bad.zip").contains("damaged"), "{}", failed("bad.zip"));
    assert!(failed("cut.tar.gz").contains("kept"));
    assert!(failed("junk.rar").contains("Can't"));
    assert_eq!(go(&d.join("hidden.7z"), ""), Err(Trouble::Password));
    assert_eq!(go(&d.join("hidden.7z"), "guess"), Err(Trouble::Password));
    assert_eq!(go(&d.join("names.zip"), ""), Err(Trouble::Password));
    assert_eq!(go(&d.join("names.zip"), "guess"), Err(Trouble::Password));
    let stopped = unpack(&find(&d.join("names.zip")).unwrap(), "secret", &Meter::default(), &AtomicBool::new(true), &|_| {});
    assert_eq!(stopped, Err(Trouble::Cancelled));
    assert_eq!(names(&d), before, "nothing gone, nothing left behind");
    assert_eq!(go(&d.join("hidden.7z"), "secret").unwrap().folder, d.join("Stuff"));
    assert_eq!(go(&d.join("names.zip"), "secret").unwrap().folder, d.join("Stuff (2)"));
    std::fs::remove_dir_all(&d).unwrap();
}

/// Free bytes where `d` is.
fn free(d: &Path) -> u64 {
    demuse::sys::free_space(d).unwrap()
}

/// tar calls these fine, before libarchive 3.8.12. They're packed so weakly that a wrong byte
/// only shows in the sum at the end.
#[test]
fn a_quietly_damaged_tar_stays() {
    let d = dir("quiet");
    std::fs::create_dir(d.join("in")).unwrap();
    std::fs::write(d.join("in/big"), data(3_000_000, 9)).unwrap();
    pack(&d.join("in"), &["tar", "-czf", "../a.tar.gz", "big"]);
    let good = std::fs::read(d.join("a.tar.gz")).unwrap();
    let mut b = good.clone();
    b[1_500_000] ^= 1;
    std::fs::write(d.join("a.tar.gz"), &b).unwrap();
    let r = go(&d.join("a.tar.gz"), "");
    assert!(matches!(&r, Err(Trouble::Failed(s)) if s.contains("kept")), "{r:?}");
    assert_eq!(names(&d), ["a.tar.gz", "in"]);
    std::fs::write(d.join("a.tar.gz"), &good).unwrap();
    assert_eq!(go(&d.join("a.tar.gz"), "").unwrap().folder, d.join("a"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn some_space_has_to_stay_free() {
    assert!(demuse::unpack::SPARE >= 2 << 30, "a few gigabytes");
    let d = dir("space");
    std::fs::create_dir(d.join("in")).unwrap();
    // Small when packed, and nobody knows before how large it gets.
    std::fs::write(d.join("in/zeros"), vec![0u8; 400 << 20]).unwrap();
    pack(&d.join("in"), &["7z", "a", "-mx1", "../a.7z", "zeros"]);
    pack(&d.join("in"), &["tar", "-czf", "../b.tar.gz", "zeros"]);
    std::fs::remove_dir_all(d.join("in")).unwrap();
    let with = |n: &str, spare: u64| unpack(&find(&d.join(n)).unwrap(), "", &Meter { spare, ..Default::default() }, &AtomicBool::new(false), &|_| {});
    // It would fit, but leave too little.
    let r = with("a.7z", free(&d) - (200 << 20));
    assert!(matches!(&r, Err(Trouble::Failed(s)) if s.starts_with("Not enough space") && s.contains("to spare")), "{r:?}");
    let r = with("b.tar.gz", free(&d) - (200 << 20));
    assert!(matches!(&r, Err(Trouble::Failed(s)) if s.starts_with("Stopped extracting")), "{r:?}");
    assert_eq!(names(&d), ["a.7z", "b.tar.gz"], "both kept, and nothing left behind");
    assert!(with("a.7z", 1 << 20).is_ok() && with("b.tar.gz", 1 << 20).is_ok());
    std::fs::remove_dir_all(&d).unwrap();
}

/// What the bar shows goes from nothing to everything, whatever does the work.
#[test]
fn tells_how_far_it_is() {
    let d = dir("meter");
    std::fs::create_dir(d.join("in")).unwrap();
    std::fs::write(d.join("in/big"), data(60 << 20, 5)).unwrap();
    // Bzip2 is slow to unpack, so that there's something to see in between.
    pack(&d.join("in"), &["7z", "a", "-mx1", "-m0=bzip2", "../a.7z", "big"]);
    pack(&d.join("in"), &["tar", "-czf", "../b.tar.gz", "big"]);
    pack(&d.join("in"), &["tar", "-cjf", "../c.tar.bz2", "big"]);
    for n in ["a.7z", "b.tar.gz", "c.tar.bz2"] {
        let (m, over) = (Meter::default(), AtomicBool::new(false));
        let seen = std::thread::scope(|s| {
            let t = s.spawn(|| {
                let mut seen = vec![];
                while !over.load(Ordering::Relaxed) {
                    seen.push(m.done.load(Ordering::Relaxed));
                    std::thread::sleep(Duration::from_millis(5));
                }
                seen
            });
            let end = unpack(&find(&d.join(n)).unwrap(), "", &m, &AtomicBool::new(false), &|_| {});
            over.store(true, Ordering::Relaxed);
            end.unwrap();
            t.join().unwrap()
        });
        let size = m.size.load(Ordering::Relaxed);
        assert!(size >= 60 << 20 && seen.is_sorted(), "{n}");
        // The gzip one goes in within 30 ms, which a busy machine can miss.
        assert!(n == "b.tar.gz" || seen.iter().filter(|x| **x > 0 && **x < size).count() > 1, "{n}: nothing in between");
        assert!(seen.iter().max().unwrap() * 100 >= size * 90, "{n}: {:?} of {size}", seen.iter().max());
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// A tar with links and names that try to get out of their folder.
/// An archive with one file by any name, also one that no program would give it.
fn tar(name: &str, data: &[u8]) -> Vec<u8> {
    let mut h = [0u8; 512];
    let mut put = |at: usize, s: &str| h[at..at + s.len()].copy_from_slice(s.as_bytes());
    put(0, name);
    put(100, "0000644\0");
    put(108, "0000000\0");
    put(116, "0000000\0");
    put(124, &format!("{:011o}\0", data.len()));
    put(136, "00000000000\0");
    put(148, "        0");
    put(257, "ustar\x0000");
    let sum: u32 = h.iter().map(|b| *b as u32).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut v = h.to_vec();
    v.extend(data);
    v.resize(v.len().next_multiple_of(512) + 1024, 0);
    v
}

#[test]
fn nothing_gets_out_of_its_folder() {
    let d = dir("escape");
    std::fs::create_dir(d.join("box")).unwrap();
    std::fs::write(d.join("precious"), "mine").unwrap();
    // Windows also goes up with the other slash.
    for name in if cfg!(windows) { &["../precious", "..\\precious"][..] } else { &["../precious"] } {
        std::fs::write(d.join("box/evil.tar"), tar(name, b"evil")).unwrap();
        pack(&d, &["tar", "-tf", "box/evil.tar"]);
        let r = go(&d.join("box/evil.tar"), "");
        assert_eq!(std::fs::read_to_string(d.join("precious")).unwrap(), "mine", "{name}: {r:?}");
        assert!(r.is_err() && names(&d.join("box")) == ["evil.tar"], "{name}: {r:?}");
    }
    std::fs::remove_dir_all(&d).unwrap();
}

fn srv_parts(d: &Path) -> usize {
    names(d).iter().filter(|n| n.starts_with("set.7z")).count()
}

/// The list keeps pointing to what came out, also after a restart.
#[test]
fn the_list_follows_and_does_it_by_itself() {
    let d = dir("list");
    stuff(&d);
    let down = d.join("down");
    std::fs::create_dir(&down).unwrap();
    pack(&d.join("in"), &["7z", "a", "../down/one.zip", "Stuff"]);
    pack(&d.join("in"), &["7z", "a", "-pkey", "../down/two.7z", "Stuff"]);
    let job = |id: u64, name: &str, status: &str| serde_json::json!({"id": id, "url": format!("https://a.b/{id}"), "name": name, "dest": down, "part": down.join(format!("{name}.demuse")), "target": down.join(name), "size": 5, "done": 5, "status": status});
    let store = |sub: &str| Store::open(d.join("data").join(sub)).unwrap();
    store("files").write("downloads.json", &serde_json::to_vec(&vec![job(1, "one.zip", "done"), job(2, "two.7z", "done")]).unwrap()).unwrap();
    store("").write("settings.json", &serde_json::to_vec(&Settings { dest: d.join("m"), extract: true, ..Default::default() }).unwrap()).unwrap();
    // Left over from a crash.
    let old = down.join(".demuse-extract-00000001");
    std::fs::create_dir(&old).unwrap();
    store("").write("extracting.json", &serde_json::to_vec(&old).unwrap()).unwrap();
    let start = || {
        let eng = Engine::start(store(""), Api::default()).unwrap();
        let f = Files::start(store("files"), eng.clone()).unwrap();
        let t = Torrents::start_with(store("torrents"), eng.clone(), Dict::default()).unwrap();
        let u = Unpacker::start(store(""), eng.clone(), f.clone(), t.clone());
        (eng, f, t, u)
    };
    let (eng, f, t, u) = start();
    assert!(!old.exists());
    std::thread::sleep(Duration::from_millis(1200));
    assert!(u.view().is_empty() && down.join("one.zip").exists(), "what had finished before isn't touched");
    let row = |f: &Files, id| f.view().rows.into_iter().find(|r| r.j.id == id).unwrap();
    let wait = |what: &str, ok: &dyn Fn() -> bool| {
        let t = Instant::now();
        while !ok() { assert!(t.elapsed() < Duration::from_secs(10), "{what}"); std::thread::sleep(Duration::from_millis(20)) }
    };
    u.add(List::Files, 1, None);
    wait("one isn't extracted", &|| row(&f, 1).j.extracted);
    assert_eq!(row(&f, 1).j.target, Some(down.join("Stuff")));
    assert!(row(&f, 1).j.status == Status::Done && !down.join("one.zip").exists());
    u.add(List::Files, 2, None);
    wait("no password asked for", &|| u.view().get(&(List::Files, 2)) == Some(&State::Password(false)));
    assert!(down.join("two.7z").exists());
    u.add(List::Files, 2, Some("key"));
    wait("two isn't extracted", &|| row(&f, 2).j.extracted);
    wait("still busy", &|| u.view().is_empty());
    let stop = |(eng, f, t, u): (std::sync::Arc<Engine>, std::sync::Arc<Files>, std::sync::Arc<Torrents>, std::sync::Arc<Unpacker>)| { u.shutdown(); t.shutdown(); f.shutdown(); eng.shutdown() };
    stop((eng, f, t, u));
    let (eng, f, t, u) = start();
    assert_eq!((row(&f, 1).j.target, row(&f, 2).j.target), (Some(down.join("Stuff")), Some(down.join("Stuff (2)"))));

    // Two parts from a real server: only after the last one, and by itself.
    // At first there's too little space, which counts then as well.
    let u = { u.shutdown(); Unpacker::start_with(store(""), eng.clone(), f.clone(), t.clone(), u64::MAX / 4) };
    std::thread::sleep(Duration::from_millis(600));
    std::fs::create_dir(d.join("srv")).unwrap();
    pack(&d.join("in"), &["7z", "a", "-v1500k", "../srv/set.7z", "Stuff"]);
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = l.local_addr().unwrap();
    let srv = d.join("srv");
    static HOLD: AtomicBool = AtomicBool::new(true);
    std::thread::spawn(move || for c in l.incoming().flatten() {
        let srv = srv.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let mut r = std::io::BufReader::new(c.try_clone().unwrap());
            let (mut first, mut c) = (String::new(), c);
            r.read_line(&mut first).unwrap();
            let mut l = String::new();
            while r.read_line(&mut l).is_ok_and(|n| n > 2) { l.clear() }
            let name = first.split(['/', ' ', '?']).nth(2).unwrap_or("").to_string();
            let b = std::fs::read(srv.join(&name)).unwrap_or_default();
            while name.ends_with("2") && HOLD.load(Ordering::Relaxed) { std::thread::sleep(Duration::from_millis(30)) }
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len()).and_then(|_| c.write_all(&b));
        });
    });
    let e = |n: &str| demuse::web::Entry { link: format!("http://{at}/{n}"), name: n.into(), ..Default::default() };
    f.add(&[e("set.7z.001"), e("set.7z.002")], &down, None);
    wait("the first part isn't there", &|| row(&f, 3).j.status == Status::Done);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(u.view().is_empty() && !row(&f, 3).j.extracted, "it waits for the second");
    HOLD.store(false, Ordering::Relaxed);
    wait("space isn't looked at", &|| u.view().values().any(|s| matches!(s, State::Failed(e) if e.starts_with("Not enough space"))));
    assert!(srv_parts(&down) == 2 && !row(&f, 3).j.extracted && row(&f, 3).j.status == Status::Done, "the archive is kept");
    let list = u.view().into_iter().next().unwrap().0;
    u.shutdown();
    let u = Unpacker::start(store(""), eng.clone(), f.clone(), t.clone());
    u.add(list.0, list.1, None);
    wait("the set isn't extracted", &|| row(&f, 3).j.extracted && row(&f, 4).j.extracted);
    assert_eq!(row(&f, 4).j.target, Some(down.join("Stuff (3)")));
    assert_eq!(names(&down), ["Stuff", "Stuff (2)", "Stuff (3)"]);
    stop((eng, f, t, u));
    std::fs::remove_dir_all(&d).unwrap();
}

/// Real RAR files, which only RAR itself can make: put some into a folder and
/// name that in DEMUSE_RARS. libarchive's tests have good ones.
#[test]
#[ignore]
fn real_rars() {
    let d = dir("rars");
    for f in std::fs::read_dir(std::env::var("DEMUSE_RARS").unwrap()).unwrap().flatten() {
        std::fs::copy(f.path(), d.join(f.file_name())).unwrap();
    }
    while let Some(n) = names(&d).into_iter().find(|n| n.ends_with(".rar")) {
        let r = go(&d.join(&n), "");
        println!("{n}: {r:?} {:?}", r.as_ref().map(|r| names(&r.folder)));
        if r.is_err() || r.is_ok_and(|r| r.warning.is_some()) { let _ = std::fs::remove_file(d.join(&n)); }
    }
    println!("{:?}", names(&d));
    std::fs::remove_dir_all(&d).unwrap();
}

/// A torrent that's being shared stops that first, and nobody misses the
/// archive afterwards.
#[test]
fn a_shared_torrent_is_extracted_too() {
    use demuse::engine::store::Share;
    use sha1::Digest;
    let d = dir("torrent");
    let a = stuff(&d);
    std::fs::create_dir(d.join("down")).unwrap();
    pack(&d.join("in"), &["7z", "a", "-mx1", "../down/Pack.zip", "Stuff"]);
    let zip = std::fs::read(d.join("down/Pack.zip")).unwrap();
    let sums: Vec<u8> = zip.chunks(65536).flat_map(|c| sha1::Sha1::digest(c).to_vec()).collect();
    let mut tor = format!("d4:infod6:lengthi{}e4:name8:Pack.zip12:piece lengthi65536e6:pieces{}:", zip.len(), sums.len()).into_bytes();
    tor.extend(sums);
    tor.extend(b"ee");
    let store = |sub: &str| Store::open(d.join("data").join(sub)).unwrap();
    store("").write("settings.json", &serde_json::to_vec(&Settings { dest: d.join("m"), extract: true, share: Share::Forever, torrent_public: false, ..Default::default() }).unwrap()).unwrap();
    let start = || {
        let eng = Engine::start(store(""), Api::default()).unwrap();
        let f = Files::start(store("files"), eng.clone()).unwrap();
        let fixed = Dict::default().with("listen_interfaces", "127.0.0.1:0").with("enable_dht", false).with("enable_lsd", false).with("enable_upnp", false).with("enable_natpmp", false);
        let t = Torrents::start_with(store("torrents"), eng.clone(), fixed).unwrap();
        let u = Unpacker::start(store(""), eng.clone(), f.clone(), t.clone());
        (eng, f, t, u)
    };
    let (eng, f, t, u) = start();
    let id = t.add(demuse::torrent::New { torrent: Some(tor), dest: d.join("down"), ..Default::default() }).unwrap();
    let row = |t: &Torrents| t.view().rows.into_iter().find(|r| r.j.id == id).unwrap();
    let wait = |t: &Torrents, u: &Unpacker, what: &str, ok: &dyn Fn(&demuse::torrent::Row) -> bool| {
        let s = Instant::now();
        while !ok(&row(t)) { assert!(s.elapsed() < Duration::from_secs(15), "{what}: {:?} {:?}", row(t), u.view()); std::thread::sleep(Duration::from_millis(30)) }
    };
    wait(&t, &u, "isn't shared", &|r| r.j.sharing && r.running);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(row(&t).j.extracted.is_none() && d.join("down/Pack.zip").exists(), "by itself only once sharing is over");
    u.add(List::Torrents, id, None);
    wait(&t, &u, "isn't extracted", &|r| r.j.extracted.is_some());
    let there = |r: demuse::torrent::Row| r.j.extracted == Some(d.join("down/Stuff")) && r.j.status.0 == Status::Done && !r.j.sharing && r.j.error.is_none();
    assert!(there(row(&t)), "{:?}", row(&t));
    assert!(std::fs::read(d.join("down/Stuff/a.bin")).unwrap() == a && names(&d.join("down")) == ["Stuff"]);
    u.shutdown(); t.shutdown(); f.shutdown(); eng.shutdown();
    let (eng, f, t, u) = start();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(there(row(&t)), "after a restart: {:?}", row(&t));
    // Nothing that's told to it makes it look for the archive.
    t.recheck(&[id]);
    t.share(&[id], true);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(there(row(&t)), "{:?}", row(&t));
    t.remove_with(&[id], true);
    std::thread::sleep(Duration::from_millis(500));
    println!("left after deleting with files: {:?}", names(&d.join("down")));
    u.shutdown(); t.shutdown(); f.shutdown(); eng.shutdown();
    std::fs::remove_dir_all(&d).unwrap();
}

/// Prints how a real archive goes. It's deleted afterwards, so give a copy.
#[test]
#[ignore]
fn real_time_left() {
    let p = PathBuf::from(std::env::var("DEMUSE_ARCHIVE").unwrap());
    let d = p.parent().unwrap().to_path_buf();
    let a = demuse::unpack::find(&p).unwrap();
    let m = Meter::default();
    let mut pace = demuse::pace::Pace::default();
    let (begin, over) = (Instant::now(), AtomicBool::new(false));
    std::thread::scope(|s| {
        s.spawn(|| {
            let (mut before, mut k) = ((0, 0), 0);
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                let (done, size, f) = (m.done.load(Ordering::Relaxed), m.size.load(Ordering::Relaxed), m.files());
                if size == 0 { continue }
                pace.add(done - before.0, f.0 - before.1, 0.5, (size - done, f.1 - f.0));
                (before, k) = ((done, f.0), k + 1);
                if k % 8 == 0 { println!("{:>3.0}s  {} of {} files  {:.0}%  {:.0} MB/s  left {:?} still {}", begin.elapsed().as_secs_f64(), f.0, f.1, done as f64 / size as f64 * 100.0, pace.speed() / 1e6, pace.left().map(|l| l.round()), pace.still()) }
            }
        });
        let r = demuse::unpack::unpack(&a, "", &m, &AtomicBool::new(false), &|_| ());
        over.store(true, Ordering::Relaxed);
        println!("{:.0}s in all: {:?} in {d:?}", begin.elapsed().as_secs_f64(), r.is_ok());
    });
}
