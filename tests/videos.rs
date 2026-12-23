//! The videos against stand-ins for yt-dlp and ffprobe, and a local server
//! that they download from through Demuse's own relay.

use demuse::engine::store::{Settings, Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::power::Power;
use demuse::video::ytdlp::{self, Item, Quality, Subs, Tools, Trouble};
use demuse::video::{Row, Videos, View, Wish};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Serves any range of a made-up file, `rate` bytes a second.
fn server(rate: u64, fail_first: usize) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let n = n.clone();
            std::thread::spawn(move || -> Option<()> {
                let mut out = s.try_clone().ok()?;
                let mut r = BufReader::new(s);
                let (mut from, mut to) = (0u64, 0u64);
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).ok()?;
                    if h == "\r\n" { break }
                    assert!(!h.to_lowercase().starts_with("proxy-"), "the relay's password stays here");
                    if let Some(v) = h.to_lowercase().strip_prefix("range: bytes=") {
                        let (a, b) = v.trim().split_once('-')?;
                        (from, to) = (a.parse().ok()?, b.parse().ok()?);
                    }
                }
                if n.fetch_add(1, SeqCst) < fail_first {
                    return write!(out, "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").ok();
                }
                write!(out, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", to + 1 - from).ok()?;
                let mut left = to + 1 - from;
                while left > 0 {
                    let k = left.min(16384);
                    out.write_all(&vec![7; k as usize]).ok()?;
                    left -= k;
                    if rate > 0 { std::thread::sleep(Duration::from_secs_f64(k as f64 / rate as f64)) }
                }
                Some(())
            });
        }
    });
    (at, asked)
}

struct Bench(PathBuf);

impl Bench {
    fn new(name: &str) -> Bench {
        let d = std::env::temp_dir().join(format!("demuse-v-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("out")).unwrap();
        Bench(d)
    }
    fn out(&self) -> PathBuf { self.0.join("out") }
    fn start(&self, tweak: impl FnOnce(&mut Settings)) -> (Arc<Engine>, Arc<Videos>) {
        let store = Store::open(self.0.join("data")).unwrap();
        let e = Engine::start_with(store.clone(), Api::at("http://127.0.0.1:1"), vec![], tweak).unwrap();
        let v = Videos::start_with(store, e.clone(), tools()).unwrap();
        (e, v)
    }
    fn wish(&self) -> Wish { Wish { quality: Quality::Lines(1080), subs: None, dest: self.out(), folder: None, list: None, total: 1 } }
    fn files(&self) -> Vec<String> {
        fn all(d: &Path, base: &Path, v: &mut Vec<String>) {
            for f in std::fs::read_dir(d).unwrap().flatten() {
                if f.path().is_dir() { all(&f.path(), base, v) } else { v.push(f.path().strip_prefix(base).unwrap().display().to_string()) }
            }
        }
        let mut v = vec![];
        all(&self.out(), &self.out(), &mut v);
        v.sort();
        v
    }
}

impl Drop for Bench {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

fn tools() -> Tools {
    let t = |n: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(n);
    Tools { ytdlp: t("fake-yt-dlp.py"), ffprobe: t("fake-ffprobe.py"), profile: Some("/nowhere".into()) }
}

fn item(url: String, title: &str) -> Item { Item { url, title: title.into(), ..Default::default() } }

fn wait(v: &Videos, secs: u64, what: &str, mut ok: impl FnMut(&View) -> bool) -> View {
    let t = Instant::now();
    loop {
        let w = v.view();
        if ok(&w) { return w }
        assert!(t.elapsed() < Duration::from_secs(secs), "no {what} after {secs} s: {:#?}", w.rows);
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn is(s: Status) -> impl Fn(&Row) -> bool { move |r| r.j.status == s }
fn done(v: &View) -> bool { v.rows.iter().all(is(Status::Done)) }

fn end(e: Arc<Engine>, v: Arc<Videos>) { v.shutdown(); e.shutdown(); }

#[test]
fn downloads_and_names_files() {
    let (at, _) = server(0, 0);
    let b = Bench::new("names");
    let (e, v) = b.start(|_| {});
    // The same title twice, and one that isn't a file name.
    for (n, t) in ["Same", "Same", "../a/b: v1.5?"].iter().enumerate() {
        assert_eq!(v.add(&[item(format!("{at}/ok?{n}"), t)], &b.wish()), 1);
    }
    assert_eq!(v.add(&[item(format!("{at}/ok?0"), "Same")], &b.wish()), 0, "already on the list");
    let w = wait(&v, 15, "end", done);
    assert_eq!(b.files(), ["Same (2).mp4", "Same.mp4", "_a_b_ v1.5_.mp4"]);
    assert!(w.rows.iter().all(|r| r.j.size == 4_000_000 && r.j.done == r.j.size && r.j.lines == Some(1080)));
    assert!(!b.out().join(".demuse").exists());
    v.add(&[item(format!("{at}/ok?9"), "Song")], &Wish { quality: Quality::Mp3, ..b.wish() });
    wait(&v, 10, "song", done);
    assert!(b.files().contains(&"Song.mp3".to_string()));
    v.clear_done();
    assert!(v.view().rows.is_empty() && b.files().len() == 4, "the files stay");
    end(e, v);
}

#[test]
fn a_playlist_gets_a_numbered_folder() {
    let (at, _) = server(0, 0);
    let b = Bench::new("list");
    let (e, v) = b.start(|_| {});
    let f = ytdlp::probe(&tools(), &format!("{at}/list"), false, &AtomicBool::new(false)).unwrap();
    assert_eq!((f.list.as_deref(), f.items.len(), f.items[0].flat), (Some("A: list"), 3, true));
    v.add(&f.items, &Wish { folder: f.list.clone(), list: f.list.clone(), total: 3, ..b.wish() });
    let w = wait(&v, 15, "end", done);
    assert_eq!(b.files(), ["A_ list/01 Part 0.mp4", "A_ list/02 Part 1.mp4", "A_ list/03 Part 2.mp4"]);
    assert!(w.rows.iter().all(|r| r.j.set == w.rows[0].j.set && r.j.set.is_some()));
    end(e, v);
}

#[test]
fn looks_links_up() {
    let (at, _) = server(0, 0);
    let no = AtomicBool::new(false);
    let p = |k: &str, login: bool| ytdlp::probe(&tools(), &format!("{at}/{k}"), login, &no);
    let f = p("ok", false).unwrap();
    assert!(f.list.is_none() && f.items[0].choices[0].size == Some(4_000_000) && f.items[0].audio == Some(1_000_000));
    assert_eq!(p("login", false), Err(Trouble::Login));
    assert!(p("login", true).unwrap().items[0].login);
    assert!(matches!(p("bad", false), Err(Trouble::Final(_))));
    let f = p("moved", false).unwrap();
    assert!(f.items[0].title == "ok" && !f.items[0].flat, "followed to where the video is");
    let gone = Tools { ytdlp: "/nowhere/yt-dlp".into(), ..tools() };
    assert_eq!(ytdlp::probe(&gone, "https://x.y/z", false, &no), Err(Trouble::Missing));
    assert_eq!(gone.missing(), ["yt-dlp"]);
    // Giving up doesn't take long.
    let stop = Arc::new(AtomicBool::new(false));
    let (s, t) = (stop.clone(), Instant::now());
    std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(400)); s.store(true, SeqCst) });
    assert_eq!(ytdlp::probe(&tools(), &format!("{at}/hang"), false, &stop), Err(Trouble::Cancelled));
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn pauses_and_continues_even_after_a_restart() {
    let (at, _) = server(1_500_000, 0);
    let b = Bench::new("pause");
    let (e, v) = b.start(|_| {});
    v.add(&[item(format!("{at}/ok"), "Long")], &b.wish());
    let id = v.view().rows[0].j.id;
    wait(&v, 10, "start", |w| w.rows[0].j.done > 600_000 && w.speed > 0.0 && w.rows[0].speed > 0.0);
    v.pause(&[id]);
    let was = v.view().rows[0].j.done;
    std::thread::sleep(Duration::from_millis(1200));
    let w = v.view();
    assert!(w.rows[0].j.status == Status::Paused && w.rows[0].j.done == was && w.rows[0].speed == 0.0);
    // At once, while the old one may still be stopping.
    v.resume(&[id]);
    v.pause(&[id]);
    v.resume(&[id]);
    wait(&v, 10, "more", |w| w.rows[0].j.status == Status::Active && w.rows[0].j.done > was + 300_000);
    end(e, v);
    let (e, v) = b.start(|_| {});
    let w = v.view();
    assert!(w.rows[0].j.done > was, "progress was saved");
    let from = w.rows[0].j.done;
    let w = wait(&v, 10, "continuing", |w| w.rows[0].j.status == Status::Active && w.rows[0].j.done > 0);
    assert!(w.rows[0].j.done + 200_000 > from, "{} after {from}", w.rows[0].j.done);
    let w = wait(&v, 15, "end", done);
    assert_eq!(std::fs::metadata(w.rows[0].j.target.as_ref().unwrap()).unwrap().len(), 4_000_000);
    end(e, v);
}

#[test]
fn removing_deletes_what_was_unfinished() {
    let (at, _) = server(800_000, 0);
    let b = Bench::new("remove");
    let (e, v) = b.start(|s| s.max_videos = 1);
    for n in 0..3 { v.add(&[item(format!("{at}/ok?{n}"), &format!("V{n}"))], &b.wish()); }
    let w = wait(&v, 10, "start", |w| w.rows[0].j.done > 100_000);
    assert!(w.rows[1..].iter().all(is(Status::Queued)), "one at a time");
    let id = |n: usize| w.rows[n].j.id;
    v.pause(&[id(0)]);
    wait(&v, 10, "the next", |w| w.rows[1].j.done > 100_000);
    v.remove(&[id(0), id(1), id(2)]);
    assert!(v.view().rows.is_empty());
    let t = Instant::now();
    while b.out().join(".demuse").exists() {
        assert!(t.elapsed() < Duration::from_secs(5), "left behind: {:?}", b.files());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(b.files().is_empty());
    end(e, v);
}

#[test]
fn copes_with_trouble() {
    let (at, asked) = server(0, 1);
    let b = Bench::new("trouble");
    let (e, v) = b.start(|_| {});
    // Refused once, then it works.
    v.add(&[item(format!("{at}/ok"), "Flaky")], &b.wish());
    let w = wait(&v, 10, "a second try", |w| w.rows[0].again.is_some());
    assert!(w.rows[0].j.error.as_deref().unwrap().contains("refused"));
    wait(&v, 20, "end", done);
    assert!(asked.load(SeqCst) >= 2);
    // No subtitles is better than no video.
    v.add(&[item(format!("{at}/subs"), "Subs")], &Wish { subs: Some(Subs { code: "en".into(), name: "English".into(), auto: true }), ..b.wish() });
    let w = wait(&v, 10, "end", done);
    assert!(w.rows[1].j.note.as_deref().unwrap().contains("ithout subtitles"));
    // Only with a login, which first isn't allowed.
    v.add(&[item(format!("{at}/login"), "Login")], &b.wish());
    let w = wait(&v, 10, "refusal", |w| w.rows[2].j.status == Status::Failed);
    e.set(|s| s.video_login = true);
    v.resume(&[w.rows[2].j.id]);
    wait(&v, 10, "end", done);
    end(e, v);
}

#[test]
fn half_a_file_doesnt_count() {
    let (at, _) = server(0, 0);
    let b = Bench::new("short");
    let (e, v) = b.start(|_| {});
    v.add(&[item(format!("{at}/short"), "Short")], &b.wish());
    let w = wait(&v, 10, "suspicion", |w| w.rows[0].again.is_some());
    assert!(w.rows[0].j.error.as_deref().unwrap().contains("incomplete") && b.files().is_empty());
    let w = wait(&v, 40, "another kind of stream", done);
    assert_eq!(w.rows[0].j.size, 4_000_000);
    end(e, v);
}

#[test]
fn keeps_to_the_speed_limit() {
    let (at, _) = server(0, 0);
    let b = Bench::new("limit");
    let (e, v) = b.start(|s| s.limit = 500_000);
    v.add(&[item(format!("{at}/ok"), "Slow")], &b.wish());
    wait(&v, 10, "start", |w| w.speed > 0.0);
    std::thread::sleep(Duration::from_secs(4));
    let w = v.view();
    assert!((380_000.0..620_000.0).contains(&w.speed), "{}", w.speed);
    e.set(|s| s.limit = 0);
    wait(&v, 5, "the rest at once", done);
    end(e, v);
}

#[test]
fn order_priority_and_pausing_all() {
    let (at, _) = server(400_000, 0);
    let b = Bench::new("order");
    let (e, v) = b.start(|s| s.max_videos = 1);
    for n in 0..4 { v.add(&[item(format!("{at}/ok?{n}"), &format!("V{n}"))], &b.wish()); }
    let w = wait(&v, 10, "start", |w| w.rows[0].j.done > 0);
    let id = |n: usize| w.rows[n].j.id;
    v.move_to_top(&[id(3)]);
    assert_eq!(v.view().rows.iter().map(|r| r.j.title.clone()).collect::<Vec<_>>(), ["V0", "V3", "V1", "V2"]);
    v.set_high(&[id(2)], true);
    wait(&v, 10, "the important one beside the first", |w| w.rows.iter().filter(|r| is(Status::Active)(r)).map(|r| r.j.id).eq([id(0), id(2)]));
    v.pause_all(true);
    std::thread::sleep(Duration::from_millis(500));
    assert!(v.view().rows.iter().all(is(Status::Queued)), "held, not paused one by one");
    v.pause_all(false);
    wait(&v, 10, "going on", |w| w.rows.iter().filter(|r| is(Status::Active)(r)).count() == 2);
    end(e, v);
}

#[test]
fn sleeping_waits_for_videos_too() {
    let (at, _) = server(2_000_000, 0);
    let b = Bench::new("sleep");
    let (e, v) = b.start(|_| {});
    e.on_power(|_| Err("no".into()));
    v.add(&[item(format!("{at}/ok"), "Last")], &b.wish());
    wait(&v, 10, "start", |w| w.rows[0].j.done > 0);
    e.set_power(Some(Power::Sleep));
    let id = v.view().rows[0].j.id;
    v.pause(&[id]);
    std::thread::sleep(Duration::from_millis(900));
    let w = e.view();
    assert!(w.power.is_some() && w.power_in.is_none(), "pausing isn't an end");
    v.resume(&[id]);
    std::thread::sleep(Duration::from_millis(500));
    assert!(e.view().power_in.is_none());
    wait(&v, 15, "end", done);
    let t = Instant::now();
    while e.view().power_in.is_none() {
        assert!(t.elapsed() < Duration::from_secs(2), "no countdown");
        std::thread::sleep(Duration::from_millis(50));
    }
    end(e, v);
}
