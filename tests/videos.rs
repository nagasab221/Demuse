//! The videos against stand-ins for yt-dlp and ffprobe, and a local server
//! that they download from through Demuse's own relay.

use demuse::engine::store::{Settings, Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::power::Power;
use demuse::video::ytdlp::{self, Item, Quality, Subs, Tools, Trouble};
use demuse::video::extra::{Extra, Sponsors, Voice};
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
                let (all, start) = (to + 1 - from, Instant::now());
                let mut left = all;
                while left > 0 {
                    let k = left.min(16384);
                    out.write_all(&vec![7; k as usize]).ok()?;
                    left -= k;
                    // By the clock, as a busy Windows wakes up late every time.
                    if rate > 0 { std::thread::sleep(Duration::from_secs_f64((all - left) as f64 / rate as f64).saturating_sub(start.elapsed())) }
                }
                // Closing right away could take what's still on its way with it.
                let _ = out.shutdown(std::net::Shutdown::Write);
                let _ = r.read_line(&mut String::new());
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
    fn wish(&self) -> Wish { Wish { quality: Quality::Lines(1080), subs: None, dest: self.out(), folder: None, list: None, total: 1, extra: Extra::default(), later: false } }
    fn files(&self) -> Vec<String> {
        fn all(d: &Path, base: &Path, v: &mut Vec<String>) {
            for f in std::fs::read_dir(d).unwrap().flatten() {
                if f.path().is_dir() { all(&f.path(), base, v) } else { v.push(f.path().strip_prefix(base).unwrap().display().to_string().replace('\\', "/")) }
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

mod stand_ins;
use stand_ins::stand_in;

fn tools() -> Tools {
    Tools { ytdlp: stand_in("fake-yt-dlp.py"), ffprobe: stand_in("fake-ffprobe.py"), ffmpeg: "ffmpeg".into(), profile: Some("/nowhere".into()), ..Default::default() }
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
fn does_more_than_whole_videos() {
    let (at, _) = server(0, 0);
    let b = Bench::new("extra");
    let (e, v) = b.start(|_| {});
    let with = |x: Extra| Wish { extra: x, ..b.wish() };
    let en = Some(Subs { code: "en".into(), name: "English".into(), auto: true });
    v.add(&[item(format!("{at}/ok?1"), "Words")], &Wish { quality: Quality::Subs, subs: en.clone(), ..b.wish() });
    v.add(&[item(format!("{at}/silent?2"), "Nothing")], &Wish { quality: Quality::Subs, subs: en, ..b.wish() });
    let long = Item { secs: Some(60), ..item(format!("{at}/ok?3"), "Long") };
    v.add(std::slice::from_ref(&long), &with(Extra { part: Some((5, 20)), ..Extra::default() }));
    // Another part of the same video is another download.
    assert_eq!(v.add(&[long], &with(Extra { part: Some((30, 40)), ..Extra::default() })), 1);
    let cut = Extra { sponsors: Sponsors::Cut, ..Extra::default() };
    v.add(&[Item { secs: Some(60), ..item(format!("{at}/ok?4"), "Ads") }], &with(cut.clone()));
    v.add(&[item(format!("{at}/sponsors?5"), "Still")], &with(cut));
    v.add(&[item(format!("{at}/ok?6"), "Dubbed")], &with(Extra { voice: Some(Voice { code: "es".into(), name: "Spanish".into() }), ..Extra::default() }));
    assert_eq!(v.add(&[item(format!("{at}/ok?7"), "Later")], &Wish { later: true, ..b.wish() }), 1);
    let w = wait(&v, 30, "end", |w| w.rows.iter().filter(|r| r.j.title != "Later").all(|r| matches!(r.j.status, Status::Done | Status::Failed)));
    let of = |t: &str| w.rows.iter().find(|r| r.j.title == t).unwrap().j.clone();
    assert_eq!((of("Words").status, of("Words").kind()), (Status::Done, "Subtitles".to_string()));
    assert_eq!((of("Nothing").status, of("Nothing").error.unwrap()), (Status::Failed, "There are no subtitles in that language".into()));
    assert_eq!(of("Ads").info.unwrap(), "0:07 of sponsors cut out");
    assert!(of("Still").status == Status::Done && of("Still").note.unwrap().contains("SponsorBlock"));
    assert_eq!(of("Dubbed").note.unwrap(), "It isn't available in Spanish");
    assert_eq!(of("Later").status, Status::Paused);
    assert_eq!(b.files(), ["Ads.mp4", "Dubbed.mp4", "Long (0.05 - 0.20).mp4", "Long (0.30 - 0.40).mp4", "Still.mp4", "Words.srt"]);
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
    e.set(|s| s.login = true);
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
    assert!((300_000.0..620_000.0).contains(&w.speed), "{}", w.speed);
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

/// Runs ffmpeg or ffprobe and returns what it says.
fn run(program: &str, args: &str, files: &[&Path]) -> String {
    let mut c = std::process::Command::new(program);
    c.args(["-v", "error"]).args(args.split(' ').map(|a| match a.strip_prefix('@') {
        Some(n) => files[n.parse::<usize>().unwrap()].to_str().unwrap(),
        None => a,
    }));
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn a_recording_comes_out_in_sync() {
    let b = Bench::new("vod");
    // An advert that's built differently, then a stream whose clock is late,
    // with 10 s missing in the middle, and at last a clock that starts over.
    // Each second there's a beep, together with a white picture.
    let piece = |name: &str, secs: u32, late: u32, more: &str| {
        let to = b.0.join(name);
        run("ffmpeg", &format!("-f lavfi -i color=black:s=320x180:r=50:d={secs},geq=lum='255*lt(mod(N,50),5)':cb=128:cr=128 -f lavfi -i aevalsrc=sin(2500*t)*lt(mod(t\\,1)\\,0.1):s=48000:d={secs} -c:v libx264 -preset ultrafast -bf 2 -g 50 -c:a aac -b:a 128k -output_ts_offset {late} {more} -f mpegts @0"), &[&to]);
        std::fs::read(to).unwrap()
    };
    let mut all = piece("ad.ts", 5, 1, "-r 25 -s 160x90 -streamid 0:257 -streamid 1:256");
    all.extend(piece("one.ts", 8, 62, "-streamid 0:256 -streamid 1:257"));
    all.extend(piece("two.ts", 8, 80, "-streamid 0:256 -streamid 1:257"));
    all.extend(piece("three.ts", 6, 3, "-streamid 0:256 -streamid 1:257"));
    std::fs::write(b.0.join("vod.ts"), all).unwrap();

    let store = Store::open(b.0.join("data")).unwrap();
    let e = Engine::start_with(store.clone(), Api::at("http://127.0.0.1:1"), vec![], |_| {}).unwrap();
    let v = Videos::start_with(store, e.clone(), Tools { ffprobe: "ffprobe".into(), ..tools() }).unwrap();
    let one = Item { vod: true, ..item("http://127.0.0.1:1/vod".into(), "Stream") };
    v.add(std::slice::from_ref(&one), &b.wish());
    v.add(std::slice::from_ref(&one), &Wish { quality: Quality::Mp3, ..b.wish() });
    let w = wait(&v, 40, "end", |w| w.rows.iter().all(|r| matches!(r.j.status, Status::Done | Status::Failed)));
    assert!(done(&w), "{:#?}", w.rows);
    assert_eq!(b.files(), ["Stream.mp3", "Stream.mp4"]);
    let info = w.rows[0].j.info.clone().unwrap();
    assert!(info.contains("5 s advert left out") && info.contains("a pause of 10 s cut"), "{info}");

    let mp4 = b.out().join("Stream.mp4");
    let about = run("ffprobe", "-show_entries stream=start_time,duration -of csv=p=0 @0", &[&mp4]);
    for l in about.lines() {
        let n: Vec<f64> = l.split(',').map(|n| n.parse().unwrap()).collect();
        assert!(n[0].abs() < 0.03 && (n[1] - 22.0).abs() < 0.1, "{about}");
    }
    in_sync(&b, &mp4, 1100);
    end(e, v);
}

/// An editor lays the sound end to end, and the pictures: every beep is under
/// its white picture, of which there are 50 a second.
fn in_sync(b: &Bench, mp4: &Path, pictures: i64) {
    let raw = b.0.join("raw");
    run("ffmpeg", "-y -i @0 -map 0:a -ac 1 -ar 1000 -f s16le @1", &[mp4, &raw]);
    let sound: Vec<i16> = std::fs::read(&raw).unwrap().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let beeps: Vec<usize> = (100..sound.len()).filter(|i| sound[*i].unsigned_abs() > 6000 && sound[i - 100..*i].iter().all(|s| s.unsigned_abs() < 6000)).collect();
    let raw = b.0.join("raw2");
    run("ffmpeg", "-y -i @0 -map 0:v -vf scale=1:1 -pix_fmt gray -fps_mode passthrough -f rawvideo @1", &[mp4, &raw]);
    let picture = std::fs::read(&raw).unwrap();
    assert!((picture.len() as i64 - pictures).abs() <= 1, "all the pictures are there: {}", picture.len());
    let flashes: Vec<usize> = (1..picture.len()).filter(|i| picture[*i] > 128 && picture[i - 1] < 128).map(|i| i * 20).collect();
    assert!(flashes.len() as i64 >= pictures / 50 - 2);
    assert!(flashes.iter().all(|f| beeps.iter().any(|s| s.abs_diff(*f) <= 45)), "{flashes:?} {beeps:?}");
}

#[test]
fn a_recording_without_some_pictures_is_in_sync() {
    let b = Bench::new("gaps");
    // As Kick has it: one picture, and the next one 2 s later, while the sound
    // is there all the time. The same again after 10 s.
    let to = b.0.join("vod.ts");
    run("ffmpeg", "-f lavfi -i color=black:s=320x180:r=50:d=20,geq=lum='255*lt(mod(N,50),5)':cb=128:cr=128,select='not(between(n,1,99)+between(n,500,599))' -f lavfi -i aevalsrc=sin(2500*t)*lt(mod(t\\,1)\\,0.1):s=48000:d=20 -c:v libx264 -preset ultrafast -bf 2 -g 50 -force_key_frames 2,12 -fps_mode passthrough -c:a aac -b:a 128k -output_ts_offset 62 -f mpegts @0", &[&to]);

    let store = Store::open(b.0.join("data")).unwrap();
    let e = Engine::start_with(store.clone(), Api::at("http://127.0.0.1:1"), vec![], |_| {}).unwrap();
    let v = Videos::start_with(store, e.clone(), Tools { ffprobe: "ffprobe".into(), ..tools() }).unwrap();
    let one = Item { vod: true, ..item("http://127.0.0.1:1/vod".into(), "Stream") };
    v.add(std::slice::from_ref(&one), &b.wish());
    v.add(std::slice::from_ref(&one), &Wish { quality: Quality::Mp3, ..b.wish() });
    let w = wait(&v, 40, "end", |w| w.rows.iter().all(|r| matches!(r.j.status, Status::Done | Status::Failed)));
    assert!(done(&w), "{:#?}", w.rows);
    let info = w.rows[0].j.info.clone().unwrap();
    assert!(info.contains("in sync") && info.contains("4 s without picture cut"), "{info}");
    in_sync(&b, &b.out().join("Stream.mp4"), 800);
    // Who only wants the sound gets all of it.
    let long: f64 = run("ffprobe", "-show_entries format=duration -of csv=p=0 @0", &[&b.out().join("Stream.mp3")]).trim().parse().unwrap();
    assert!((long - 20.0).abs() < 0.2, "{long}");
    end(e, v);
}

/// Serves a list of 100 pieces and says how large each is, but only if it's
/// asked for no more than that.
fn stream() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || -> Option<()> {
                let mut out = s.try_clone().ok()?;
                let mut r = BufReader::new(s);
                loop {
                    let mut lines: Vec<String> = vec![];
                    while lines.last().is_none_or(|l| l != "\r\n") {
                        let mut h = String::new();
                        if r.read_line(&mut h).ok()? == 0 { return None }
                        lines.push(h);
                    }
                    let (what, path) = lines[0].split_once(' ')?;
                    let path = path.split(' ').next()?;
                    let size = |n: usize| if n < 10 { 2_000_000 } else { 6_000_000 };
                    let (status, length, body) = if path.ends_with("pieces.m3u8") {
                        let list = format!("#EXTM3U\n{}", (0..100).map(|n| format!("#EXTINF:10.0,\n{n}.ts\n")).collect::<String>());
                        ("200 OK", list.len(), list)
                    } else if let Some(n) = path.trim_start_matches('/').strip_suffix(".ts").and_then(|n| n.parse().ok()) {
                        assert_eq!(what, "HEAD", "only the sizes");
                        std::thread::sleep(Duration::from_millis(30));
                        ("200 OK", size(n), String::new())
                    } else {
                        ("403 Forbidden", 0, String::new())
                    };
                    write!(out, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n{body}").ok()?;
                }
            });
        }
    });
    at
}

#[test]
fn a_recordings_size_stays() {
    const ALL: u64 = 10 * 2_000_000 + 90 * 6_000_000;
    let at = stream();
    let b = Bench::new("size");
    let (e, v) = b.start(|_| {});
    let sizes = |kind: &str| {
        let i = Item { vod: true, secs: Some(1000), ..item(format!("{at}/{kind}"), kind) };
        v.add(&[i], &b.wish());
        let mut seen = vec![];
        let w = wait(&v, 20, "progress", |w| {
            let j = &w.rows[0].j;
            if j.size > 0 && seen.last() != Some(&j.size) { seen.push(j.size) }
            j.done > 280_000_000
        });
        v.remove(&[w.rows[0].j.id]);
        (seen, w.rows[0].j.sure)
    };
    // Those that say how large their pieces are: nearly right, and then right.
    let (seen, sure) = sizes("pieces");
    assert!(sure && seen.len() <= 2 && seen.last() == Some(&ALL) && seen[0].abs_diff(ALL) < ALL / 20, "{seen:?}");
    // Others can only be guessed, but the guess doesn't jump with every piece.
    let (seen, sure) = sizes("secret");
    let back = seen.windows(2).filter(|w| w[1] < w[0]).count();
    assert!(!sure && seen.len() < 15 && back <= 1 && seen.last().unwrap().abs_diff(ALL) < ALL / 8, "{seen:?}");
    end(e, v);
}

#[test]
fn another_link_to_the_same_video_continues_it() {
    let (at, _) = server(1_500_000, 0);
    let b = Bench::new("kin");
    let (e, v) = b.start(|_| {});
    let one = |link: &str, key: &str| Item { key: key.into(), ..item(format!("{at}/{link}"), "Same") };
    v.add(&[one("ok", "site 1")], &b.wish());
    wait(&v, 10, "start", |w| w.rows[0].j.done > 1_000_000);
    let id = v.view().rows[0].j.id;
    v.pause(&[id]);
    let was = v.view().rows[0].j.done;
    assert!(v.kin(&one("ok2", "site 2")).is_none(), "another video by the same name");
    let k = v.kin(&one("ok2", "site 1")).expect("the same one");
    assert!(k.id == id && !k.same && !k.going);
    v.adopt(id, &one("ok2", "site 1"));
    let w = wait(&v, 10, "continuing", |w| w.rows[0].j.status == Status::Active && w.speed > 0.0);
    assert!(w.rows[0].j.done + 200_000 > was, "{} after {was}", w.rows[0].j.done);
    let w = wait(&v, 15, "end", done);
    assert!(w.rows.len() == 1 && w.rows[0].j.url.ends_with("ok2"));
    assert_eq!(std::fs::metadata(w.rows[0].j.target.as_ref().unwrap()).unwrap().len(), 4_000_000);
    end(e, v);
}
