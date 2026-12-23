//! A login from the browser, alone in its own process as it needs a home
//! folder of its own. Its stand-in for yt-dlp is a shell script.
#![cfg(not(windows))]

use demuse::engine::store::{Status, Store};
use demuse::engine::Engine;
use demuse::mega::api::Api;
use demuse::web::{Files, Found, Trouble};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[test]
fn used_only_when_allowed_and_asked_for() {
    let d = std::env::temp_dir().join(format!("demuse-login-{}", std::process::id()));
    let profile = d.join(".config/BraveSoftware/Brave-Browser/Default");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("Cookies"), "").unwrap();
    std::env::set_var("HOME", &d);
    std::env::set_var("XDG_RUNTIME_DIR", &d);
    // Stands in for yt-dlp, which writes the cookies to the last argument.
    let tool = d.join("tool");
    std::fs::write(&tool, format!("#!/bin/sh\necho \"$3\" >> {0}/asked\nstat -c %a \"$5\" >> {0}/asked\nprintf '127.0.0.1\\tFALSE\\t/\\tFALSE\\t0\\tsid\\tme\\n.elsewhere.org\\tTRUE\\t/\\tFALSE\\t0\\tx\\ty\\n' >> \"$5\"\nexit 2\n", d.display())).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();

    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/file.pdf", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut out = s.try_clone().unwrap();
            let mut cookie = String::new();
            for h in BufReader::new(s).lines().map_while(Result::ok).take_while(|h| !h.is_empty()) {
                if let Some(c) = h.strip_prefix("Cookie: ") { cookie = c.into() }
            }
            let _ = match cookie.as_str() {
                "sid=me" => write!(out, "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata"),
                // Many send a page to log in on instead of an error.
                _ => write!(out, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\nConnection: close\r\n\r\nlog in"),
            };
        }
    });

    let eng = Engine::start_with(Store::open(d.join("data")).unwrap(), Api::at("http://127.0.0.1:1"), vec![], |_| {}).unwrap();
    let files = Files::start_with(Store::open(d.join("data/files")).unwrap(), eng.clone(), tool).unwrap();
    let no = AtomicBool::new(false);
    assert!(matches!(files.look(&at, &no), Ok(Found::Page(_))));
    assert!(!d.join("asked").exists(), "nobody looked into the browser");
    eng.set(|s| s.login = true);
    let Ok(Found::File(e)) = files.look(&at, &no) else { panic!("the login should do") };
    assert!(e.login);
    files.add(&[e], &d.join("out"), None);
    for _ in 0..200 {
        if files.view().rows[0].j.status == Status::Done { break }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(std::fs::read(d.join("out/file.pdf")).unwrap(), b"data");
    let asked = std::fs::read_to_string(d.join("asked")).unwrap();
    assert_eq!(asked, format!("brave:{}\n600\n", profile.parent().unwrap().display()), "once, and nobody else can read it");
    assert!(!std::fs::read_dir(&d).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("demuse-")), "the cookies are gone from the disk");
    assert!(matches!(files.look("http://127.0.0.1:1/x.pdf", &no), Err(Trouble::Passing(..))));
    files.shutdown();
    eng.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}
