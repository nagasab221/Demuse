//! A small proxy on this computer that yt-dlp downloads through. It passes
//! everything on untouched, but lets Demuse count the bytes of each video and
//! hold them to the speed limit, which can then change at any moment.

use crate::engine::Engine;
use crate::net;
use base64::Engine as _;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// What one video has received.
#[derive(Default)]
pub struct Meter {
    pub received: AtomicU64,
    pub cancel: AtomicBool,
}

pub struct Relay {
    port: u16,
    /// Who may use it: the password handed to each yt-dlp.
    open: Mutex<HashMap<String, Arc<Meter>>>,
    eng: Arc<Engine>,
}

impl Relay {
    pub fn start(eng: Arc<Engine>) -> io::Result<Arc<Relay>> {
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        let me = Arc::new(Relay { port: l.local_addr()?.port(), open: Mutex::default(), eng });
        let weak: Weak<Relay> = Arc::downgrade(&me);
        thread("relay", move || {
            for s in l.incoming().flatten() {
                let Some(me) = weak.upgrade() else { break };
                thread("relay", move || _ = me.serve(s));
            }
        });
        Ok(me)
    }

    fn table(&self) -> MutexGuard<'_, HashMap<String, Arc<Meter>>> {
        self.open.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Lets one more download through; returns the address to give it.
    pub fn admit(&self, m: &Arc<Meter>) -> String {
        let key: String = (0..24).map(|_| fastrand::alphanumeric()).collect();
        self.table().insert(key.clone(), m.clone());
        format!("http://demuse:{key}@127.0.0.1:{}", self.port)
    }

    pub fn dismiss(&self, m: &Arc<Meter>) {
        self.table().retain(|_, x| !Arc::ptr_eq(x, m));
    }

    fn serve(&self, mut s: TcpStream) -> io::Result<()> {
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 64 * 1024 || s.read(&mut b)? == 0 {
                return Ok(());
            }
            head.push(b[0]);
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let Some(meter) = password(&text).and_then(|k| self.table().get(&k).cloned()) else {
            return s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"demuse\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        let Some((to, first)) = target(&text) else {
            return s.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        let mut up = match connect(&to, &meter.cancel) {
            Some(u) => u,
            None => return s.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        };
        s.set_read_timeout(None)?;
        let _ = (s.set_nodelay(true), up.set_nodelay(true));
        match first {
            Some(h) => up.write_all(h.as_bytes())?,
            None => s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?,
        }
        let (mut from, mut to) = (s.try_clone()?, up.try_clone()?);
        thread("relay-up", move || {
            let _ = io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Both);
        });
        let (mut buf, limiter, mut small) = (vec![0u8; 32 * 1024], self.eng.limiter(), false);
        let mut whole = false;
        while let Ok(n) = up.read(&mut buf[..limiter.step()]) {
            if n == 0 {
                whole = true;
                break;
            }
            meter.received.fetch_add(n as u64, Ordering::Relaxed);
            if limiter.snail() != small {
                small = !small;
                net::hold(&up, small);
            }
            // What piled up before the crawl goes on at once.
            if !small || net::waiting_in(&up) < 64 * 1024 {
                limiter.pay(n, &meter.cancel);
            }
            if meter.cancel.load(Ordering::Relaxed) || s.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        // What yt-dlp hasn't read yet may be lost if its side is closed as well;
        // it does that itself once it has everything.
        let _ = (s.shutdown(if whole { Shutdown::Write } else { Shutdown::Both }), up.shutdown(Shutdown::Both));
        Ok(())
    }
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    crate::engine::spawn(name, f);
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (k, v) = line.split_once(':')?;
    k.eq_ignore_ascii_case(name).then(|| v.trim())
}

fn password(head: &str) -> Option<String> {
    let v = head.lines().find_map(|l| field(l, "proxy-authorization"))?;
    let b = base64::engine::general_purpose::STANDARD.decode(v.strip_prefix("Basic ")?).ok()?;
    Some(String::from_utf8(b).ok()?.split_once(':')?.1.to_string())
}

/// Where a request goes, and for plain HTTP what to say there.
fn target(head: &str) -> Option<(String, Option<String>)> {
    let (line, rest) = head.split_once("\r\n")?;
    let mut words = line.split(' ');
    let (method, to) = (words.next()?, words.next()?);
    if method == "CONNECT" {
        return Some((to.into(), None));
    }
    let (host, path) = match to.strip_prefix("http://")?.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (to.strip_prefix("http://")?, "/".into()),
    };
    let keep = |l: &&str| !l.is_empty() && !l.to_ascii_lowercase().starts_with("proxy-") && field(l, "connection").is_none();
    let lines: String = rest.split("\r\n").filter(keep).map(|l| format!("{l}\r\n")).collect();
    let at = if host.rsplit(']').next()?.contains(':') { host.into() } else { format!("{host}:80") };
    // Closing after each answer keeps the next request from slipping by unread.
    Some((at, Some(format!("{method} {path} HTTP/1.1\r\n{lines}Connection: close\r\n\r\n"))))
}

fn connect(to: &str, cancel: &AtomicBool) -> Option<TcpStream> {
    let (host, port) = to.rsplit_once(':')?;
    let p = net::Patience { cancel, connect: Duration::from_secs(8), stall: Duration::from_secs(15) };
    let s = net::reach(host, port.parse().ok()?, p).ok()?;
    // From here on, waiting is up to the two ends.
    s.set_read_timeout(None).and_then(|_| s.set_write_timeout(None)).ok()?;
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_passed_on_properly() {
        let (to, first) = target("GET http://a.b/c?d HTTP/1.1\r\nHost: a.b\r\nProxy-Authorization: Basic eDp5\r\nConnection: keep-alive\r\n\r\n").unwrap();
        assert_eq!((to.as_str(), first.unwrap().as_str()), ("a.b:80", "GET /c?d HTTP/1.1\r\nHost: a.b\r\nConnection: close\r\n\r\n"));
        assert_eq!(target("CONNECT a.b:443 HTTP/1.1\r\n\r\n"), Some(("a.b:443".into(), None)));
        assert_eq!(target("GET http://a.b:81 HTTP/1.1\r\n\r\n").unwrap().0, "a.b:81");
        assert_eq!(password("CONNECT x\r\nproxy-authorization: Basic ZGVtdXNlOnB3\r\n\r\n").as_deref(), Some("pw"));
        assert_eq!(password("CONNECT x\r\n\r\n"), None);
    }
}
