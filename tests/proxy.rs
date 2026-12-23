//! The user's own proxy: everything goes through it, or nowhere at all.
//! In a file of its own, as the proxy counts for the whole program.

use demuse::engine::store::{OwnProxy, Settings, Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::net::{self, NetError, Patience};
use demuse::video::{ytdlp::{Quality, Tools}, Videos, Wish};
use demuse::web::{Files, Found};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where one was asked to lead, whatever kind it is.
#[derive(Default)]
struct Asked { to: Mutex<Vec<String>>, wrong: AtomicUsize }

fn exact(s: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut b = vec![0; n];
    let _ = s.read_exact(&mut b);
    b
}

/// Knows only names that nobody else does, and leads all of them to `web`.
fn proxy(socks: bool, web: u16) -> (u16, Arc<Asked>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (port, asked) = (l.local_addr().unwrap().port(), Arc::new(Asked::default()));
    let a = asked.clone();
    std::thread::spawn(move || for mut s in l.incoming().flatten() {
        let a = a.clone();
        std::thread::spawn(move || {
            let to = if socks {
                let n = exact(&mut s, 2)[1] as usize;
                if !exact(&mut s, n).contains(&2) {
                    let _ = s.write_all(&[5, 255]);
                    return;
                }
                let _ = s.write_all(&[5, 2]);
                let n = exact(&mut s, 2)[1] as usize;
                let name = exact(&mut s, n);
                let n = exact(&mut s, 1)[0] as usize;
                let good = name == b"me" && exact(&mut s, n) == b"p:w";
                if !good {
                    a.wrong.fetch_add(1, SeqCst);
                }
                let _ = s.write_all(&[1, !good as u8]);
                if !good {
                    return;
                }
                let n = exact(&mut s, 5)[4] as usize;
                let host = String::from_utf8(exact(&mut s, n)).unwrap();
                let port = exact(&mut s, 2);
                format!("{host}:{}", u16::from_be_bytes([port[0], port[1]]))
            } else {
                let mut head = vec![];
                while !head.ends_with(b"\r\n\r\n") { head.extend(exact(&mut s, 1)) }
                let head = String::from_utf8(head).unwrap();
                if !head.contains("Proxy-Authorization: Basic bWU6cDp3\r\n") {
                    a.wrong.fetch_add(1, SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 407 No\r\n\r\n");
                    return;
                }
                head.split(' ').nth(1).unwrap().to_string()
            };
            let known = to.contains(".example:");
            a.to.lock().unwrap().push(to);
            if !known {
                let _ = s.write_all(if socks { &[5, 4, 0, 1, 0, 0, 0, 0, 0, 0] } else { b"HTTP/1.1 502 Bad\r\n\r\n" });
                return;
            }
            let _ = s.write_all(if socks { &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0] } else { b"HTTP/1.1 200 OK\r\n\r\n" });
            let mut up = TcpStream::connect(("127.0.0.1", web)).unwrap();
            let (mut x, mut y) = (s.try_clone().unwrap(), up.try_clone().unwrap());
            std::thread::spawn(move || { let _ = std::io::copy(&mut x, &mut y); let _ = y.shutdown(std::net::Shutdown::Both); });
            let _ = std::io::copy(&mut up, &mut s);
            let _ = s.shutdown(std::net::Shutdown::Both);
        });
    });
    (port, asked)
}

/// Hands out the same bytes at every address, in parts if that's asked for.
fn web(body: Arc<Vec<u8>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || for mut s in l.incoming().flatten() {
        let body = body.clone();
        std::thread::spawn(move || loop {
            let mut head = vec![];
            while !head.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                if s.read(&mut b).unwrap_or(0) == 0 { return }
                head.push(b[0]);
            }
            let head = String::from_utf8(head).unwrap().to_lowercase();
            let range = head.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(|r| r.split_once('-')).map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap_or(usize::MAX)));
            let (a, b) = range.map_or((0, body.len()), |(a, b)| (a, b.saturating_add(1).min(body.len())));
            let said = if range.is_some() { format!("206 Partial Content\r\nContent-Range: bytes {a}-{}/{}", b - 1, body.len()) } else { "200 OK".into() };
            if s.write_all(format!("HTTP/1.1 {said}\r\nContent-Length: {}\r\n\r\n", b - a).as_bytes()).and_then(|_| s.write_all(&body[a..b])).is_err() { return }
        });
    });
    port
}

fn wait(what: &str, ok: impl Fn() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(25), "no {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn files_and_videos_go_through_the_users_own_proxy() {
    let dir = std::env::temp_dir().join(format!("demuse-p-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let body = Arc::new((0..4_000_000u32).map(|i| (i * 7 >> 3) as u8).collect::<Vec<_>>());
    let site = web(body.clone());
    let eng = Engine::start_with(Store::open(dir.join("data")).unwrap(), Api::at("http://127.0.0.1:1"), vec![], |_: &mut Settings| {}).unwrap();
    let files = Files::start_with(Store::open(dir.join("data/files")).unwrap(), eng.clone(), "/nowhere".into()).unwrap();
    let t = |n: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(n);
    let tools = Tools { ytdlp: t("fake-yt-dlp.py"), ffprobe: t("fake-ffprobe.py"), ffmpeg: "ffmpeg".into(), profile: Some("/nowhere".into()), ..Default::default() };
    let vids = Videos::start_with(Store::open(dir.join("data")).unwrap(), eng.clone(), tools).unwrap();
    let no = AtomicBool::new(false);
    let p = Patience { cancel: &no, connect: Duration::from_secs(5), stall: Duration::from_secs(5) };
    let mine = |socks: bool, port: u16, password: &str| OwnProxy { on: true, socks, at: format!("127.0.0.1:{port}"), name: "me".into(), password: password.into(), torrents: false };

    for socks in [false, true] {
        let (port, asked) = proxy(socks, site);
        eng.set(|s| s.own_proxy = mine(socks, port, "p:w"));
        let Ok(Found::File(f)) = files.look(&format!("http://files.example/part-{socks}.bin"), &no) else { panic!("nothing found") };
        files.add(&[f], &dir.join("out"), None);
        wait("file", || files.view().rows.iter().all(|r| r.j.status == Status::Done));
        assert!(std::fs::read(dir.join(format!("out/part-{socks}.bin"))).unwrap() == *body);
        assert!(asked.to.lock().unwrap().iter().all(|a| a == "files.example:80"));

        // yt-dlp's downloads have the relay in between.
        let link = format!("http://videos.example/ok-{socks}/x");
        let found = demuse::video::ytdlp::probe(&vids.tools(), &link, false, &no).unwrap();
        vids.add(&found.items, &Wish { quality: Quality::Lines(1080), subs: None, dest: dir.join("out"), folder: None, list: None, total: 1, extra: Default::default(), later: false });
        wait("video", || vids.view().rows.iter().all(|r| r.j.status == Status::Done));
        assert!(asked.to.lock().unwrap().iter().any(|a| a == "videos.example:80"));

        // What's near isn't its business.
        let before = asked.to.lock().unwrap().len();
        assert!(files.look(&format!("http://127.0.0.1:{site}/near.bin"), &no).is_ok());
        assert_eq!(asked.to.lock().unwrap().len(), before);

        // Nothing slips past it when it doesn't work.
        let why = |e: Result<TcpStream, NetError>| e.unwrap_err().to_string();
        assert!(why(net::reach("other.test", 80, p)).contains("can't reach the site"));
        eng.set(|s| s.own_proxy = mine(socks, port, "wrong"));
        assert!(why(net::reach("files.example", 80, p)).contains("another name and password"));
        assert_eq!(asked.wrong.load(SeqCst), 1);
        eng.set(|s| s.own_proxy = mine(socks, 1, "p:w"));
        assert!(why(net::reach("files.example", 80, p)).contains("doesn't answer"));
        let said = files.look("http://files.example/again.bin", &no).err().unwrap().to_string();
        assert!(said.contains("Your proxy"), "{said}");
        eng.set(|s| s.own_proxy.at = "nonsense".into());
        assert!(net::reach("files.example", 80, p).is_err());
    }
    vids.shutdown();
    files.shutdown();
    eng.set(|s| s.own_proxy = mine(true, 9, "p:w"));
    eng.shutdown();
    // It counts from the first moment on when Demuse starts the next time.
    net::set_own(None);
    let eng = Engine::start_with(Store::open(dir.join("data")).unwrap(), Api::at("http://127.0.0.1:1"), vec![], |_: &mut Settings| {}).unwrap();
    assert_eq!(net::own().map(|o| o.port), Some(9));
    eng.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
