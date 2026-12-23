//! Lets torrents use free proxies. libtorrent hands every connection it begins
//! to this small SOCKS server on this computer, which picks the way for it.
//! Finding peers, and peers that connect by themselves, don't come by here.

use crate::engine::store::ProxyMode;
use crate::engine::{spawn, Engine, Lead};
use crate::net::{self, Miss, Patience};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// The name that tells libtorrent to only bring its own connections here; see
/// scripts/torrent-engine.sh.
pub const NAME: &str = "demuse";
/// How long a peer waits for a proxy, at most. libtorrent has to wait longer.
const PATIENCE: Duration = Duration::from_secs(30);
/// This many proxies are tried for one peer.
const TRIES: usize = 3;
/// Out of this many connections one stays direct, if both are allowed.
const DIRECT: usize = 3;

pub struct Relay {
    pub port: u16,
    pub key: String,
    eng: Arc<Engine>,
    stop: AtomicBool,
    /// Connections there are, by free proxies and without.
    led: AtomicUsize,
    straight: AtomicUsize,
    /// Peers in the own network are as good as others; only for tests.
    near: bool,
}

/// Counts a connection as long as it lasts.
struct Count<'a>(&'a AtomicUsize);

impl<'a> Count<'a> {
    fn new(n: &'a AtomicUsize) -> Count<'a> {
        n.fetch_add(1, Ordering::Relaxed);
        Count(n)
    }
}

impl Drop for Count<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Relay {
    pub fn start(eng: Arc<Engine>, near: bool) -> io::Result<Arc<Relay>> {
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        let key = (0..24).map(|_| fastrand::alphanumeric()).collect();
        let me = Arc::new(Relay { port: l.local_addr()?.port(), key, eng, stop: AtomicBool::new(false), led: AtomicUsize::new(0), straight: AtomicUsize::new(0), near });
        let weak: Weak<Relay> = Arc::downgrade(&me);
        spawn("peers", move || {
            for s in l.incoming().flatten() {
                let Some(me) = weak.upgrade().filter(|m| !m.stop.load(Ordering::Relaxed)) else { break };
                spawn("peer", move || _ = me.serve(s));
            }
        });
        Ok(me)
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_millis(200));
    }

    /// Connections by free proxies, and others.
    pub fn count(&self) -> (usize, usize) {
        (self.led.load(Ordering::Relaxed), self.straight.load(Ordering::Relaxed))
    }

    fn serve(&self, mut s: TcpStream) -> io::Result<()> {
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        s.set_nodelay(true)?;
        let Some(to) = asked(&mut s, &self.key)? else { return Ok(()) };
        let way = self.way(to);
        let answer = |code: u8| [5, code, 0, 1, 0, 0, 0, 0, 0, 0];
        let Some((peer, lead)) = way else { return s.write_all(&answer(4)) };
        s.write_all(&answer(0))?;
        let _count = Count::new(if lead.is_some() { &self.led } else { &self.straight });
        self.pass(s, peer, lead)
    }

    /// A connection to a peer, however that's done best.
    fn way(&self, to: SocketAddr) -> Option<(TcpStream, Option<Lead>)> {
        let p = Patience { cancel: &self.stop, connect: Duration::from_secs(8), stall: Duration::from_secs(12) };
        let near = !self.near && match to.ip() {
            IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
            IpAddr::V6(a) => a.is_loopback() || a.segments()[0] & 0xfe00 == 0xfc00 || a.segments()[0] & 0xffc0 == 0xfe80,
        };
        let mode = self.eng.peer_mode();
        if mode == ProxyMode::Always && !near {
            // Free proxies don't know the way to newer addresses.
            if to.is_ipv6() {
                return None;
            }
            let r = self.led(to, p, PATIENCE);
            // The user may have changed their mind meanwhile.
            if r.is_some() || self.eng.peer_mode() == ProxyMode::Always {
                return r.map(|(s, l)| (s, Some(l)));
            }
        }
        let mode = self.eng.peer_mode();
        // Most peers are asleep. Whoever isn't may then come by a proxy, and
        // if that fails, there's a connection already.
        let straight = net::dial(to, p).ok()?;
        let (led, others) = self.count();
        if mode == ProxyMode::Auto && !near && to.is_ipv4() && led < (others + 1) * (DIRECT - 1) {
            if let Some((s, l)) = self.led(to, Patience { connect: Duration::from_secs(6), stall: Duration::from_secs(8), ..p }, Duration::from_secs(10)) {
                return Some((s, Some(l)));
            }
        }
        Some((straight, None))
    }

    fn led(&self, to: SocketAddr, p: Patience, most: Duration) -> Option<(TcpStream, Lead)> {
        let began = Instant::now();
        let mut tries = 0;
        while tries < TRIES && began.elapsed() < most && !self.stop.load(Ordering::Relaxed) {
            let Some(l) = self.eng.lead() else {
                if self.eng.peer_mode() != ProxyMode::Always {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };
            tries += 1;
            match net::tunnel(l.addr, &to.ip().to_string(), to.port(), p) {
                Ok(s) => return Some((s, l)),
                Err(Miss::Proxy) => l.broken(),
                Err(Miss::Unclear) => l.silent(),
                Err(Miss::Site) => return None,
            }
        }
        None
    }

    /// Passes everything on, both ways, until one end hangs up or this way
    /// isn't wanted any more.
    fn pass(&self, mut s: TcpStream, mut peer: TcpStream, lead: Option<Lead>) -> io::Result<()> {
        for x in [&s, &peer] {
            x.set_read_timeout(None)?;
            x.set_write_timeout(None)?;
        }
        let _ = peer.set_nodelay(true);
        let (mut from, mut to) = (s.try_clone()?, peer.try_clone()?);
        spawn("peer-up", move || {
            let _ = io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Both);
            let _ = from.shutdown(Shutdown::Both);
        });
        peer.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut buf = vec![0u8; 32 * 1024];
        let mut got = 0;
        loop {
            match peer.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(l) = &lead {
                        l.bytes.fetch_add(n as u64, Ordering::Relaxed);
                        // A greeting is 68 bytes long; less may be a complaint.
                        if got < 68 && got + n as u64 >= 68 || got >> 20 != (got + n as u64) >> 20 {
                            l.works();
                        }
                    }
                    got += n as u64;
                    if s.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
            let wanted = match (self.eng.peer_mode(), &lead) {
                (ProxyMode::Always, None) => self.near,
                (ProxyMode::Off, Some(_)) => false,
                _ => true,
            };
            if !wanted || self.stop.load(Ordering::Relaxed) {
                break;
            }
        }
        if let Some(l) = lead.filter(|_| got < 68) {
            l.silent();
        }
        let _ = (s.shutdown(Shutdown::Both), peer.shutdown(Shutdown::Both));
        Ok(())
    }
}

/// Where libtorrent wants to go; `None` if it's someone else asking, or for
/// something else.
fn asked(s: &mut TcpStream, key: &str) -> io::Result<Option<SocketAddr>> {
    let mut take = |n: usize| {
        let mut b = vec![0; n];
        s.read_exact(&mut b).map(|_| b)
    };
    let h = take(2)?;
    if h[0] != 5 || !take(h[1] as usize)?.contains(&2) {
        return Ok(None);
    }
    s.write_all(&[5, 2])?;
    let mut take = |n: usize| {
        let mut b = vec![0; n];
        s.read_exact(&mut b).map(|_| b)
    };
    let n = take(2)?[1] as usize;
    let name = take(n)?;
    let n = take(1)?[0] as usize;
    let good = take(n)? == key.as_bytes() && name == NAME.as_bytes();
    s.write_all(&[1, !good as u8])?;
    if !good {
        return Ok(None);
    }
    let mut take = |n: usize| {
        let mut b = vec![0; n];
        s.read_exact(&mut b).map(|_| b)
    };
    let h = take(4)?;
    let ip: Option<IpAddr> = match h[3] {
        1 => <[u8; 4]>::try_from(take(4)?).ok().map(IpAddr::from),
        4 => <[u8; 16]>::try_from(take(16)?).ok().map(IpAddr::from),
        _ => None,
    };
    let to = match ip {
        Some(ip) if h[..2] == [5, 1] => {
            let p = take(2)?;
            Some(SocketAddr::new(ip, u16::from_be_bytes([p[0], p[1]])))
        }
        _ => None,
    };
    if to.is_none() {
        s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])?;
    }
    Ok(to)
}
