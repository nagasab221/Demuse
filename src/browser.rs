//! Demuse as Firefox's helper: the extension (`extension/`) hands downloads
//! over by starting Demuse with a message, which is passed on to the one that
//! has the window.

use crate::sys;
use crate::web::Pass;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::path::Path;
#[cfg(not(windows))]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The extension's name; only that one may talk to Demuse.
pub const ID: &str = "browser@demuse.app";
/// What the extension calls Demuse.
pub const NAME: &str = "demuse";
/// How a message for the running Demuse begins, unlike any link.
const MARK: &str = "\u{4}web";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Torrent,
    Video,
}

/// Something out of the browser.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Caught {
    #[serde(rename = "do")]
    pub kind: Kind,
    pub link: String,
    #[serde(flatten)]
    pub pass: Pass,
}

impl Caught {
    /// Reads what [`host`] passed on.
    pub fn read(text: &str) -> Option<Caught> {
        Self::parse(text.strip_prefix(MARK)?.as_bytes())
    }

    fn parse(b: &[u8]) -> Option<Caught> {
        let c: Caught = serde_json::from_slice(b).ok()?;
        let fine = ["http://", "https://"].iter().any(|s| c.link.starts_with(s)) && !c.link.contains(|x: char| x.is_whitespace() || x.is_control());
        fine.then_some(c)
    }
}

/// Answers Firefox until it has no more to say, and tells it what Demuse would
/// rather leave to it.
pub fn host(tag: &str) -> io::Result<()> {
    let out = Arc::new(Mutex::new(io::stdout()));
    let mut from = 0;
    if let Some((n, mut door)) = (1..=SEATS).find_map(|n| Some((n, sys::Door::claim(&seat(tag, n), "")?))) {
        from = n;
        let out = out.clone();
        std::thread::spawn(move || {
            while let Some(text) = door.next() {
                if text == crate::single::QUIT {
                    // The installer waits for this file.
                    std::process::exit(0);
                }
                if let Some(b) = text.strip_prefix(BACK) {
                    let _ = say(&out, b);
                }
            }
        });
    }
    talk(&mut io::stdin().lock(), &out, from, |text| pass_on(tag, text))
}

fn say(to: &Mutex<impl Write>, text: &str) -> io::Result<()> {
    let mut to = to.lock().unwrap_or_else(|p| p.into_inner());
    to.write_all(&(text.len() as u32).to_ne_bytes())?;
    to.write_all(text.as_bytes())?;
    to.flush()
}

fn talk(from: &mut impl Read, to: &Mutex<impl Write>, me: u8, mut pass_on: impl FnMut(&str) -> bool) -> io::Result<()> {
    loop {
        let mut n = [0; 4];
        if from.read_exact(&mut n).is_err() {
            return Ok(());
        }
        let n = u32::from_ne_bytes(n) as usize;
        if n > 1 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut b = vec![0; n];
        from.read_exact(&mut b)?;
        let ok = Caught::parse(&b).is_some_and(|mut c| {
            c.pass.from = if c.kind == Kind::Video { 0 } else { me };
            pass_on(&format!("{MARK}{}", serde_json::to_string(&c).unwrap_or_default()))
        });
        // Its number says what this is the answer to.
        let id = serde_json::from_slice::<serde_json::Value>(&b).ok().and_then(|v| v.get("id")?.as_u64());
        say(to, &match id {
            Some(id) => format!("{{\"id\":{id},\"ok\":{ok}}}"),
            None => format!("{{\"ok\":{ok}}}"),
        })?;
    }
}

/// How many Firefoxes at a time can be told something.
const SEATS: u8 = 9;
/// How a message for one of them begins.
const BACK: &str = "\u{4}back";

fn seat(tag: &str, n: u8) -> String {
    format!("{tag}-firefox{n}")
}

/// Has the Firefox that a link is from download it after all. False if it
/// isn't open any more.
pub fn give_back(tag: &str, from: u8, link: &str, referer: &str) -> bool {
    from > 0 && sys::Door::tell(&seat(tag, from), &format!("{BACK}{}", serde_json::json!({ "back": link, "referer": referer })))
}

/// Ends the helpers, so that the program can be replaced.
pub fn dismiss(tag: &str) {
    for n in 1..=SEATS {
        sys::Door::tell(&seat(tag, n), crate::single::QUIT);
    }
}

/// Hands a message to the Demuse that's running, or to a new one.
fn pass_on(tag: &str, text: &str) -> bool {
    if sys::Door::tell(tag, text) {
        return true;
    }
    let Ok(me) = std::env::current_exe() else { return false };
    if sys::apart(std::process::Command::new(me).arg("--hidden")).is_err() {
        return false;
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
        if sys::Door::tell(tag, text) {
            return true;
        }
    }
    false
}

/// What tells Firefox where Demuse is.
pub fn manifest(me: &Path) -> String {
    serde_json::json!({ "name": NAME, "description": "Demuse, the download manager", "path": me, "type": "stdio", "allowed_extensions": [ID] }).to_string()
}

/// Where Firefox looks for that, wherever its profiles are. Only a folder
/// `firefox` next to it would move those.
#[cfg(not(windows))]
pub fn place() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".mozilla/native-messaging-hosts").join(format!("{NAME}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talks_to_the_extension() {
        let say = |s: &str| [&(s.len() as u32).to_ne_bytes()[..], s.as_bytes()].concat();
        let good = r#"{"do":"file","link":"https://a.b/c.zip","cookies":"a.b\tFALSE\t/\tTRUE\t0\tk\tv","referer":"https://a.b/","agent":"X"}"#;
        let from = [say(good), say(r#"{"id":7,"do":"video","link":"https://y.z/w"}"#), say(r#"{"do":"file","link":"file:///etc/passwd"}"#), say("nonsense")].concat();
        let (out, mut got) = (Mutex::new(vec![]), vec![]);
        talk(&mut &from[..], &out, 3, |t| { got.push(Caught::read(t).unwrap()); got.len() == 1 }).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].kind, got[0].pass.agent.as_str(), got[1].kind, &got[1].pass), (Kind::File, "X", Kind::Video, &Pass::default()));
        assert_eq!((got[0].pass.from, got[1].pass.from), (3, 0));
        assert_eq!(*out.lock().unwrap(), [say(r#"{"ok":true}"#), say(r#"{"id":7,"ok":false}"#), say(r#"{"ok":false}"#), say(r#"{"ok":false}"#)].concat());
        assert!(Caught::read(good).is_none(), "only what came through the helper");
        assert!(talk(&mut &[255u8, 255, 255, 255][..], &Mutex::new(vec![]), 0, |_| true).is_err());
    }
}
