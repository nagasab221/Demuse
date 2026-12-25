//! New versions: finds out about them, fetches them and puts them in place.
//!
//! Each release on GitHub has a file `update.txt`: a line with a signature and,
//! below it, what it's the signature of, a little JSON that names the version
//! and the checksums of its files. The key it's signed with never leaves the
//! computer where Demuse is made, so whoever gets hold of the releases can't
//! hand out anything. See `scripts/release.sh`.

use crate::net::Patience;
use crate::web::http::{content_range, Session};
use crate::web::Trouble;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Where new versions come from: GitHub's releases, or a folder.
const FROM: &str = "https://github.com/nagasab221/Demuse/releases";
/// Says which one of several builds for the same system this is.
const BUILD: &str = "";
const KEY: &str = "d2be457808e3b19a144eb12e365285c58b49f08100d667a5114534a9ee0d98dd";
/// The largest file that's believed.
const MOST: u64 = 300 << 20;

/// This one.
pub fn version() -> String {
    // Builds for testing can say they're older.
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("DEMUSE_VERSION") {
        return v;
    }
    env!("CARGO_PKG_VERSION").into()
}

/// A version that's newer than this one.
#[derive(Clone, Debug, PartialEq)]
pub struct New {
    pub version: String,
    /// What's new in it, a line each.
    pub notes: Vec<String>,
    pub size: u64,
    file: String,
    sha256: String,
    /// It's the whole installer, as the programs that come along are new too.
    setup: bool,
}

#[derive(Deserialize)]
struct Latest {
    version: String,
    #[serde(default)]
    notes: Vec<String>,
    /// For each kind of system.
    files: HashMap<String, Item>,
}

#[derive(Deserialize)]
struct Item {
    name: String,
    size: u64,
    sha256: String,
    /// Which set of other programs it needs beside it, and what brings them.
    #[serde(default)]
    tools: String,
    setup: Option<Box<Item>>,
}

fn kind() -> String {
    format!("{}-{}{BUILD}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Another place to look can't do harm: it has to be signed all the same.
fn from() -> String {
    std::env::var("DEMUSE_UPDATES").unwrap_or_else(|_| FROM.into())
}

/// Only builds for testing take another key.
fn key() -> Vec<u8> {
    #[cfg(debug_assertions)]
    if let Ok(k) = std::env::var("DEMUSE_UPDATE_KEY") {
        return unhex(&k);
    }
    unhex(KEY)
}

fn unhex(s: &str) -> Vec<u8> {
    s.as_bytes().chunks(2).filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect()
}

fn numbers(v: &str) -> Option<Vec<u32>> {
    v.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<u32>>>().filter(|l| l.len() == 3)
}

fn newer(a: &str, than: &str) -> bool {
    matches!((numbers(a), numbers(than)), (Some(a), Some(b)) if a > b)
}

/// The set of programs that came with this one.
fn tools() -> String {
    crate::sys::own_tools().and_then(|d| fs::read_to_string(d.join("set.txt")).ok()).unwrap_or_default().trim().into()
}

/// What's in there, if it's from us and newer than `now`.
fn read(b: &[u8], key: &[u8], now: &str, kind: &str, tools: &str) -> Result<Option<New>, String> {
    let bad = "What came as the newest version isn't genuine, so it was ignored.";
    let n = b.iter().position(|b| *b == b'\n').ok_or(bad)?;
    let sig = B64.decode(b[..n].trim_ascii()).map_err(|_| bad)?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(&b[n + 1..], &sig).map_err(|_| bad)?;
    let mut l: Latest = serde_json::from_slice(&b[n + 1..]).map_err(|_| "The newest version is described in a way this one doesn't understand. Please get it from Demuse's page.")?;
    if !newer(&l.version, now) {
        return Ok(None);
    }
    // There may be none for this kind of system.
    let Some(mut f) = l.files.remove(kind) else { return Ok(None) };
    let setup = f.tools != tools;
    if setup {
        f = *f.setup.ok_or(bad)?;
    }
    if f.name.is_empty() || f.size > MOST || !f.name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
        return Err(bad.into());
    }
    Ok(Some(New { version: l.version, notes: l.notes, size: f.size, file: f.name, sha256: f.sha256.to_lowercase(), setup }))
}

const OFFLINE: &str = "GitHub can't be reached right now.";

fn patience(stop: &AtomicBool) -> Patience<'_> {
    Patience { cancel: stop, connect: Duration::from_secs(20), stall: Duration::from_secs(30) }
}

/// Asks for the newest version. Waits for the answer.
pub fn look() -> Result<Option<New>, String> {
    let from = from();
    let b = if from.starts_with("http") {
        let no = AtomicBool::new(false);
        let mut r = Session::default().open(&format!("{from}/latest/download/update.txt"), None, patience(&no)).map_err(|_| OFFLINE)?;
        match r.head.status {
            200 => r.conn.read_all(&r.head, 64 << 10, patience(&no)).map_err(|_| OFFLINE)?,
            404 => return Err("The newest version is only just being put online. Try again later.".into()),
            _ => return Err(OFFLINE.into()),
        }
    } else {
        match fs::read(Path::new(&from).join("update.txt")) {
            // Nothing was ever put there.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            b => b.map_err(|e| format!("{from} can't be read: {e}"))?,
        }
    };
    read(&b, &key(), &version(), &kind(), &tools())
}

/// Whether this one can be replaced: only where it was installed to.
pub fn possible() -> bool {
    crate::install::place().is_some_and(|p| crate::sys::me().is_ok_and(|me| me == p || p.canonicalize().is_ok_and(|p| p == me)))
}

fn disk(e: io::Error) -> String {
    format!("The update couldn't be written to the disk: {e}")
}

/// Fetches it into `dir`, checks it, and puts it in place of this one, which
/// goes on until it's started again. Returns the installer if that still has
/// to run then. An empty error means it was called off.
pub fn install(new: &New, dir: &Path, got: &AtomicU64, stop: &AtomicBool) -> Result<Option<PathBuf>, String> {
    let r = (|| {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir).map_err(disk)?;
        let to = dir.join(&new.file);
        let from = from();
        if from.starts_with("http") {
            fetch(&format!("{from}/download/v{}/{}", new.version, new.file), &to, new, got, stop)?;
        } else {
            let mut f = File::open(Path::new(&from).join(&new.file)).map_err(|e| format!("{from} can't be read: {e}"))?;
            io::copy(&mut f, &mut File::create(&to).map_err(disk)?).map_err(disk)?;
            got.store(new.size, Relaxed);
        }
        check(&to, new)?;
        if new.setup {
            return Ok(Some(to));
        }
        let program = dir.join(format!("demuse{}", std::env::consts::EXE_SUFFIX));
        unpack(&to, &program)?;
        let run = |c: &mut Command| {
            let o = crate::sys::quiet(c).stdin(std::process::Stdio::null()).output().map_err(|e| format!("The update couldn't be put in place: {e}"))?;
            if o.status.success() {
                return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
            }
            let why = String::from_utf8_lossy(&o.stderr);
            Err(format!("The update couldn't be put in place: {}", why.lines().last().unwrap_or("nobody knows why")))
        };
        // It has to start here before it may replace this one.
        let says = run(Command::new(&program).arg("--version")).unwrap_or_default();
        if says.trim() != format!("Demuse {}", new.version) {
            return Err("The new version doesn't start on this computer, so this one stays.".into());
        }
        if stop.load(Relaxed) {
            return Err(String::new());
        }
        let place = crate::install::place().ok_or("This Demuse wasn't installed, so it can't be replaced.")?;
        run(Command::new(&program).arg("install").arg("--over").arg(place))?;
        Ok(None)
    })();
    if !matches!(r, Ok(Some(_))) {
        let _ = fs::remove_dir_all(dir);
    }
    r
}

/// Downloads it, going on where it was when the connection breaks off.
fn fetch(link: &str, to: &Path, new: &New, got: &AtomicU64, stop: &AtomicBool) -> Result<(), String> {
    let mut f = File::create(to).map_err(disk)?;
    let (mut have, mut tries) = (0, 0);
    let mut b = vec![0; 64 << 10];
    let mut why = String::from("The connection broke off. Try again.");
    while tries < 6 {
        if tries > 0 {
            std::thread::sleep(Duration::from_millis(500 << tries));
        }
        tries += 1;
        let mut r = match Session::default().open(link, (have > 0).then(|| (have, new.size - 1)), patience(stop)) {
            Ok(r) => r,
            Err(Trouble::Cancelled) => return Err(String::new()),
            Err(_) => {
                why = OFFLINE.into();
                continue;
            }
        };
        match r.head.status {
            206 if content_range(&r.head).is_some_and(|c| c.0 == have) => {}
            200 => {
                have = 0;
                f = File::create(to).map_err(disk)?;
            }
            s => {
                why = format!("The update isn't where it should be (error {s}). Try again later.");
                continue;
            }
        }
        while have < new.size {
            let most = b.len().min((new.size - have) as usize);
            match r.conn.read_on(&r.head, &mut b[..most], patience(stop)) {
                Ok(0) => break,
                Ok(n) => {
                    f.write_all(&b[..n]).map_err(disk)?;
                    (have, tries) = (have + n as u64, 1);
                    got.store(have, Relaxed);
                }
                Err(_) if stop.load(Relaxed) => return Err(String::new()),
                Err(_) => break,
            }
        }
        if have >= new.size {
            return f.sync_all().map_err(disk);
        }
    }
    Err(why)
}

fn check(f: &Path, new: &New) -> Result<(), String> {
    let mut sum = Sha256::new();
    let mut f = File::open(f).map_err(disk)?;
    let size = io::copy(&mut f, &mut sum).map_err(disk)?;
    let sum: String = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if size != new.size || sum != new.sha256 {
        return Err("The update didn't arrive the way it was made. Try again later.".into());
    }
    Ok(())
}

/// Takes the program out of its package, a `tar.gz` with one folder.
fn unpack(package: &Path, to: &Path) -> Result<(), String> {
    let bad = |_| "The update can't be unpacked.".to_string();
    let name = to.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let mut z = flate2::read::GzDecoder::new(io::BufReader::new(File::open(package).map_err(disk)?));
    let mut head = [0; 512];
    loop {
        z.read_exact(&mut head).map_err(bad)?;
        let text = |r: std::ops::Range<usize>| std::str::from_utf8(&head[r]).unwrap_or("").trim_matches(['\0', ' ']).to_string();
        let path = head[..100].split(|b| *b == 0).next().and_then(|n| std::str::from_utf8(n).ok()).unwrap_or("");
        let size = u64::from_str_radix(&text(124..136), 8).map_err(|_| "The update can't be unpacked.")?;
        if matches!(head[156], b'0' | 0) && path.split_once('/').is_some_and(|p| p.1 == name) {
            let mut f = File::create(to).map_err(disk)?;
            if io::copy(&mut (&mut z).take(size), &mut f).map_err(bad)? != size {
                return Err("The update can't be unpacked.".into());
            }
            #[cfg(unix)]
            f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o755)).map_err(disk)?;
            return f.sync_all().map_err(disk);
        }
        io::copy(&mut (&mut z).take(size.div_ceil(512) * 512), &mut io::sink()).map_err(bad)?;
    }
}

/// Starts the new version, or the installer that does so, once this one has
/// ended. Only returns where that takes two of them.
pub fn start_again(setup: Option<&Path>, hidden: bool) {
    let r = match (setup, crate::sys::me()) {
        (Some(s), _) => crate::sys::apart(Command::new(s).args(["/S", "/UPDATE"])),
        (None, Ok(me)) => {
            let mut c = Command::new(me);
            if hidden {
                c.arg("--hidden");
            }
            crate::sys::start_again(&mut c)
        }
        (None, Err(e)) => Err(e),
    };
    if let Err(e) = r {
        eprintln!("demuse: can't start again: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn pair() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&std::array::from_fn::<u8, 32, _>(|_| fastrand::u8(..))).unwrap()
    }

    fn signed(k: &Ed25519KeyPair, s: &str) -> Vec<u8> {
        [B64.encode(k.sign(s.as_bytes())).as_bytes(), b"\n", s.as_bytes()].concat()
    }

    #[test]
    fn only_what_is_signed_and_newer() {
        let k = pair();
        let p = k.public_key().as_ref().to_vec();
        let s = r#"{"version":"0.10.0","notes":["More room"],"files":{"linux-x86_64":{"name":"t.tar.gz","size":3,"sha256":"00"},
            "windows-x86_64":{"name":"w.tar.gz","size":4,"sha256":"01","tools":"2","setup":{"name":"S.exe","size":90,"sha256":"02"}}}}"#;
        let b = signed(&k, s);
        let n = read(&b, &p, "0.9.1", "linux-x86_64", "").unwrap().unwrap();
        assert_eq!((n.version.as_str(), n.notes.len(), n.size, n.setup), ("0.10.0", 1, 3, false));
        // The same one, an older one, and another kind of system.
        for (now, kind) in [("0.10.0", "linux-x86_64"), ("1.0.0", "linux-x86_64"), ("0.9.1", "linux-aarch64")] {
            assert_eq!(read(&b, &p, now, kind, ""), Ok(None));
        }
        // Only the program, or all of it when the other programs are new too.
        for (tools, file) in [("2", "w.tar.gz"), ("1", "S.exe"), ("", "S.exe")] {
            let n = read(&b, &p, "0.9.1", "windows-x86_64", tools).unwrap().unwrap();
            assert_eq!((n.file.as_str(), n.setup), (file, file == "S.exe"));
        }
        // Somebody changed it, or signed it themselves.
        let mut x = b.clone();
        let at = x.len() - 6;
        x[at] ^= 1;
        assert!(read(&x, &p, "0.9.1", "linux-x86_64", "").is_err());
        assert!(read(&signed(&pair(), s), &p, "0.9.1", "linux-x86_64", "").is_err());
        assert!(read(b"", &p, "0.9.1", "linux-x86_64", "").is_err());
        assert!(read(b"<html>Sign in to the Wi-Fi</html>\n", &p, "0.9.1", "linux-x86_64", "").is_err());
        assert!(read(&signed(&k, &s.replace("t.tar.gz", "../t")), &p, "0.9.1", "linux-x86_64", "").is_err());
        assert_eq!(unhex(KEY).len(), 32);
    }

    fn new(b: &[u8]) -> New {
        New { version: "1.0.0".into(), notes: vec![], size: b.len() as u64, file: "x".into(), sha256: Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect(), setup: false }
    }

    #[test]
    fn a_broken_connection_goes_on_and_a_damaged_file_is_refused() {
        use std::net::TcpListener;
        let d = std::env::temp_dir().join(format!("demuse-update-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let all: Vec<u8> = (0..300_000u32).map(|i| (i / 7) as u8).collect();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}/x", l.local_addr().unwrap());
        let body = all.clone();
        std::thread::spawn(move || for (n, s) in l.incoming().enumerate() {
            let mut s = s.unwrap();
            let mut b = [0; 4096];
            let k = s.read(&mut b).unwrap();
            let ask = String::from_utf8_lossy(&b[..k]).to_lowercase();
            let from: usize = ask.split_once("bytes=").and_then(|r| r.1.split('-').next()?.parse().ok()).unwrap_or(0);
            let end = body.len();
            let head = if from > 0 { format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{end}\r\nContent-Length: {}\r\n\r\n", end - 1, end - from) } else { format!("HTTP/1.1 200 OK\r\nContent-Length: {end}\r\n\r\n") };
            let _ = s.write_all(head.as_bytes());
            // The first one hangs up in the middle.
            let _ = s.write_all(&body[from..if n == 0 { 100_000 } else { end }]);
        });
        let (got, stop, f) = (AtomicU64::new(0), AtomicBool::new(false), d.join("f"));
        let n = new(&all);
        assert_eq!(fetch(&link, &f, &n, &got, &stop), Ok(()));
        assert_eq!((got.load(Relaxed), check(&f, &n)), (300_000, Ok(())));
        for bad in [&all[..299_999], &[&all[..], b"x"].concat(), &[&all[1..], b"x"].concat()] {
            fs::write(&f, bad).unwrap();
            assert!(check(&f, &n).is_err());
        }
        stop.store(true, Relaxed);
        assert_eq!(fetch(&link, &f, &n, &got, &stop), Err(String::new()));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn finds_the_program_in_its_package() {
        let d = std::env::temp_dir().join(format!("demuse-package-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let entry = |name: &str, kind: u8, body: &[u8]| {
            let mut h = vec![0; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[124..136].copy_from_slice(format!("{:011o}\0", body.len()).as_bytes());
            h[156] = kind;
            h.extend(body);
            h.resize(h.len().div_ceil(512) * 512, 0);
            h
        };
        let pack = |all: Vec<u8>| {
            let mut z = flate2::write::GzEncoder::new(File::create(d.join("p")).unwrap(), Default::default());
            z.write_all(&all).unwrap();
            z.finish().unwrap();
        };
        pack([entry("d-1/", b'5', b""), entry("d-1/LICENSE", b'0', &[7; 700]), entry("d-1/demuse", b'0', &[9; 1300]), vec![0; 1024]].concat());
        unpack(&d.join("p"), &d.join("demuse")).unwrap();
        assert_eq!(fs::read(d.join("demuse")).unwrap(), [9; 1300]);
        pack([entry("d-1/other", b'0', b"x"), vec![0; 1024]].concat());
        assert!(unpack(&d.join("p"), &d.join("demuse")).is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
