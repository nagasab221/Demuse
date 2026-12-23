//! A small blocking HTTP/1.1 client, directly or through a proxy tunnel.
//!
//! Free proxies hang, crawl and lie, so every wait here is short and checks
//! whether it should give up: sockets time out after `POLL`, and the loop
//! around them watches the cancel flag and how long nothing has arrived.
//! Everything from MEGA travels over TLS, so a proxy can't alter it.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use base64::Engine as _;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(250);
const AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NetError {
    Cancelled,
    /// The user's own proxy is in the way, and how.
    Own(&'static str),
    /// Couldn't get through: refused, reset, timed out, bad proxy, bad TLS.
    Failed(String),
    /// Someone in between posed as the server, with a forged certificate.
    Forged,
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            NetError::Cancelled => write!(f, "cancelled"),
            NetError::Failed(s) => write!(f, "{s}"),
            NetError::Own(s) => write!(f, "{s}"),
            NetError::Forged => write!(f, "forged certificate"),
        }
    }
}

type Res<T> = Result<T, NetError>;

fn fail<T>(s: impl ToString) -> Res<T> {
    Err(NetError::Failed(s.to_string()))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Scheme {
    /// Opens a tunnel for us.
    Http,
    Socks5,
    /// Only fetches plain `http://` pages. Good enough for MEGA's storage,
    /// whose files are encrypted anyway, but it could change what it passes on.
    Plain,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ProxyAddr {
    pub scheme: Scheme,
    pub addr: SocketAddr,
}

impl std::fmt::Display for ProxyAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.scheme {
            Scheme::Http => write!(f, "{}", self.addr),
            Scheme::Socks5 => write!(f, "socks5://{}", self.addr),
            Scheme::Plain => write!(f, "plain://{}", self.addr),
        }
    }
}

impl ProxyAddr {
    /// How to ask it for a tunnel; plain ones may be able to after all.
    pub fn tunnel(self) -> ProxyAddr {
        ProxyAddr { scheme: if self.scheme == Scheme::Plain { Scheme::Http } else { self.scheme }, ..self }
    }

    /// `1.2.3.4:80`, `http://1.2.3.4:80` or `socks5://1.2.3.4:1080`.
    pub fn parse(s: &str, default: Scheme) -> Option<ProxyAddr> {
        let s = s.trim().trim_end_matches('/');
        let (scheme, rest) = match s.split_once("://") {
            Some(("http" | "https", r)) => (Scheme::Http, r),
            Some(("socks5" | "socks5h", r)) => (Scheme::Socks5, r),
            Some(("plain", r)) => (Scheme::Plain, r),
            Some(_) => return None,
            None => (default, s),
        };
        let addr: SocketAddr = rest.parse().ok()?;
        // Lists sometimes carry junk like 0.0.0.0 or private addresses.
        if let std::net::IpAddr::V4(ip) = addr.ip() {
            if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_private() || ip.is_link_local() {
                return None;
            }
        }
        (addr.port() != 0).then_some(ProxyAddr { scheme, addr })
    }
}

/// A proxy of the user's own, which everything goes through.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Own {
    pub socks: bool,
    pub host: String,
    pub port: u16,
    pub login: Option<(String, String)>,
}

static OWN: RwLock<(Option<Own>, u32)> = RwLock::new((None, 0));

/// Changes the user's own proxy. Idle connections from before aren't used again.
pub fn set_own(to: Option<Own>) {
    let mut o = OWN.write().unwrap_or_else(|p| p.into_inner());
    if o.0 != to {
        *o = (to, o.1 + 1);
    }
}

fn own_now() -> (Option<Own>, u32) {
    OWN.read().unwrap_or_else(|p| p.into_inner()).clone()
}

pub fn own() -> Option<Own> {
    own_now().0
}

impl Own {
    /// `host:port`, whatever is written before and after it.
    pub fn read(at: &str) -> Option<(String, u16)> {
        let at = at.trim().trim_end_matches('/');
        let at = at.split_once("://").map_or(at, |x| x.1);
        let (host, port) = at.rsplit_once(':')?;
        let host = host.trim_matches(['[', ']']);
        let good = !host.is_empty() && host.len() < 254 && !host.contains(|c: char| c.is_whitespace() || "/@\"".contains(c));
        Some((host.to_string(), port.parse().ok().filter(|p| *p > 0)?)).filter(|_| good)
    }

    /// The way that other programs want it.
    pub fn link(&self) -> String {
        let safe = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
        let login = self.login.as_ref().map(|(u, p)| format!("{}:{}@", safe(u), safe(p))).unwrap_or_default();
        format!("{}://{login}{}", if self.socks { "socks5h" } else { "http" }, joined(&self.host, self.port))
    }

    /// A connection to a server through this proxy.
    fn reach(&self, host: &str, port: u16, p: Patience) -> Res<TcpStream> {
        const SILENT: NetError = NetError::Own("Your proxy doesn't answer");
        let mut addrs: Vec<SocketAddr> = (self.host.as_str(), self.port).to_socket_addrs().map_err(|_| NetError::Own("Can't find your proxy"))?.collect();
        addrs.sort_by_key(|a| a.is_ipv6());
        let mut tcp = Err(SILENT);
        for a in addrs.iter().take(3) {
            tcp = match dial(*a, p) {
                Err(NetError::Failed(_)) => continue,
                x => x,
            };
            break;
        }
        let mut s = Stream::Plain(tcp?);
        let there = |e| if let NetError::Failed(_) = e { SILENT } else { e };
        if self.socks { socks_tunnel(&mut s, host, port, self.login.as_ref(), p) } else { http_tunnel(&mut s, host, port, self.login.as_ref(), p) }.map_err(there)?;
        match s {
            Stream::Plain(s) => Ok(s),
            Stream::Tls(_) => unreachable!(),
        }
    }

    /// Whether it works, and how long it takes to get to a site.
    pub fn test(&self, p: Patience) -> Res<Duration> {
        let t = Instant::now();
        handshake(self.reach("www.wikipedia.org", 443, p)?, "www.wikipedia.org", p)?;
        Ok(t.elapsed())
    }
}

/// Why a free proxy didn't lead somewhere.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Miss {
    /// It's gone, or won't do it.
    Proxy,
    /// It did what it could, but nobody answers there.
    Site,
    Unclear,
}

const UNREACHABLE: &str = "Your proxy can't reach the site";

/// A connection by way of a free proxy.
pub fn tunnel(a: ProxyAddr, host: &str, port: u16, p: Patience) -> Result<TcpStream, Miss> {
    let mut s = Stream::Plain(dial(a.addr, p).map_err(|_| Miss::Proxy)?);
    let led = match a.scheme {
        Scheme::Http => http_tunnel(&mut s, host, port, None, p),
        Scheme::Socks5 => socks_tunnel(&mut s, host, port, None, p),
        Scheme::Plain => return Err(Miss::Proxy),
    };
    match (led, s) {
        (Ok(()), Stream::Plain(s)) => Ok(s),
        (Err(NetError::Own(e)), _) if e == UNREACHABLE => Err(Miss::Site),
        (Err(NetError::Own(_)), _) => Err(Miss::Proxy),
        _ => Err(Miss::Unclear),
    }
}

/// `host:port`, with brackets where they're needed.
fn joined(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// Whether a name is about this computer or its own network, which no proxy
/// would find.
fn near(host: &str) -> bool {
    match host.trim_matches(['[', ']']).parse() {
        Ok(std::net::IpAddr::V4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
        Ok(std::net::IpAddr::V6(a)) => a.is_loopback() || a.segments()[0] & 0xfe00 == 0xfc00 || a.segments()[0] & 0xffc0 == 0xfe80,
        Err(_) => host == "localhost" || host.ends_with(".local") || !host.contains('.'),
    }
}

/// The user's own proxy, if a server is to be reached through it.
pub fn own_for(host: &str) -> Option<Own> {
    own().filter(|_| !near(host))
}

/// A connection to a server, by way of the user's own proxy if there is one.
pub fn reach(host: &str, port: u16, p: Patience) -> Res<TcpStream> {
    match own_for(host) {
        Some(o) => o.reach(host.trim_matches(['[', ']']), port, p),
        None => direct(host, port, p),
    }
}

fn direct(host: &str, port: u16, p: Patience) -> Res<TcpStream> {
    let mut addrs: Vec<SocketAddr> = (host.trim_matches(['[', ']']), port).to_socket_addrs().map_err(|e| NetError::Failed(format!("can't find {host}: {e}")))?.collect();
    // IPv4 first: broken IPv6 is common and costs a full timeout.
    addrs.sort_by_key(|a| a.is_ipv6());
    let mut last = NetError::Failed("no address".into());
    for a in addrs.iter().take(3) {
        match dial(*a, p) {
            Err(NetError::Failed(e)) => last = NetError::Failed(e),
            x => return x,
        }
    }
    Err(last)
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn parse(s: &str) -> Option<Url> {
        let (tls, rest) = match s.split_once("://")? {
            ("https", r) => (true, r),
            ("http", r) => (false, r),
            _ => return None,
        };
        let (auth, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (host, port) = match auth.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().ok()?),
            None => (auth, if tls { 443 } else { 80 }),
        };
        Some(Url { tls, host: host.into(), port, path: path.into() })
    }
}

/// When to give up: `cancel` at any moment, or `stall` without progress.
#[derive(Clone, Copy)]
pub struct Patience<'a> {
    pub cancel: &'a AtomicBool,
    pub connect: Duration,
    pub stall: Duration,
}

impl Patience<'_> {
    fn check(&self, since: Instant) -> Res<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(NetError::Cancelled);
        }
        if since.elapsed() > self.stall {
            return fail("no answer");
        }
        Ok(())
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

fn waiting(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("ring supports TLS 1.2 and 1.3")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    })
    .clone()
}

/// The start of a response; the body is still to be read.
#[derive(Debug, Clone)]
pub struct Head {
    pub status: u16,
    pub length: Option<u64>,
    pub(crate) chunked: bool,
    /// MEGA's `X-MEGA-Time-Left`: seconds until its transfer limit resets.
    pub time_left: Option<u64>,
    /// Every field, with its name in lower case.
    pub fields: Vec<(String, String)>,
}

impl Head {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// How much waits for us at most on a connection while everything crawls: with
/// more, a server would see nothing move for minutes and hang up.
const SIP: libc::c_int = 32 * 1024;
static SIPPING: AtomicBool = AtomicBool::new(false);

/// For very slow downloads: small steps on every connection, new or open.
pub fn sip(on: bool) {
    SIPPING.store(on, Ordering::Relaxed);
}

/// Sets how much the system takes in before anyone asks for it.
pub fn hold(s: &TcpStream, small: bool) {
    let n = if small { SIP } else { 4 << 20 };
    unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, (&raw const n).cast(), size_of::<libc::c_int>() as u32) };
}

/// How much has arrived that nobody has read yet.
pub fn waiting_in(s: &TcpStream) -> usize {
    let mut n: libc::c_int = 0;
    unsafe { libc::ioctl(s.as_raw_fd(), libc::FIONREAD, &mut n) };
    n.max(0) as usize
}

pub struct Conn {
    stream: Stream,
    host: String,
    port: u16,
    tls: bool,
    /// The host as requests name it, and what goes before their path.
    authority: String,
    prefix: String,
    buf: Vec<u8>,
    pos: usize,
    /// Body bytes still to come, when the length is known.
    left: u64,
    /// Inside a body that comes in chunks.
    chunk: bool,
    closing: bool,
    /// It takes in little at a time, see [`sip`].
    small: bool,
    /// Which of the user's own proxies it began with.
    era: u32,
}

impl Conn {
    pub fn open(url: &Url, via: Option<ProxyAddr>, p: Patience) -> Res<Conn> {
        let wanted = url;
        let plain = via.is_some_and(|v| v.scheme == Scheme::Plain);
        let url = &if plain && url.tls { Url { tls: false, port: 80, ..url.clone() } } else { url.clone() };
        let tcp = match via {
            // The user's own way, whichever that is.
            None => return Self::open_own(url, p),
            Some(px) => {
                let mut s = Stream::Plain(dial(px.addr, p)?);
                let led = match px.scheme {
                    Scheme::Http => http_tunnel(&mut s, &url.host, url.port, None, p),
                    Scheme::Socks5 => socks_tunnel(&mut s, &url.host, url.port, None, p),
                    Scheme::Plain => Ok(()),
                };
                // These aren't the user's own; what they can't do is found out.
                led.map_err(|e| if let NetError::Own(s) = e { NetError::Failed(s.into()) } else { e })?;
                match s {
                    Stream::Plain(s) => s,
                    Stream::Tls(_) => unreachable!(),
                }
            }
        };
        Self::over(tcp, wanted, url, plain, 0, p)
    }

    /// The same without a free proxy, but by way of the user's own if there is
    /// one.
    pub fn open_own(url: &Url, p: Patience) -> Res<Conn> {
        let era = own_now().1;
        Self::over(reach(&url.host, url.port, p)?, url, url, false, era, p)
    }

    fn over(tcp: TcpStream, wanted: &Url, url: &Url, plain: bool, era: u32, p: Patience) -> Res<Conn> {
        let stream = if url.tls { handshake(tcp, &url.host, p)? } else { Stream::Plain(tcp) };
        let authority = if url.port == if url.tls { 443 } else { 80 } { url.host.clone() } else { format!("{}:{}", url.host, url.port) };
        Ok(Conn {
            stream,
            host: wanted.host.clone(),
            port: wanted.port,
            tls: wanted.tls,
            prefix: if plain { format!("http://{authority}") } else { String::new() },
            authority,
            buf: Vec::new(),
            pos: 0,
            left: 0,
            chunk: false,
            closing: false,
            small: SIPPING.load(Ordering::Relaxed),
            era,
        })
    }

    /// Keeps up with [`sip`]. True if what has piled up from before it was on
    /// should be read without waiting, so that the server sees some movement.
    pub fn backlog(&mut self) -> bool {
        let tcp = match &self.stream {
            Stream::Plain(s) => s,
            Stream::Tls(s) => &s.sock,
        };
        let on = SIPPING.load(Ordering::Relaxed);
        if on != self.small {
            self.small = on;
            hold(tcp, on);
            // The system no longer sizes this one by itself, so once there's no
            // hurry to save it, a new one does better.
            self.closing |= !on;
        }
        on && waiting_in(tcp) > 2 * SIP as usize
    }

    /// Whether the user's own proxy is still the one from when it began.
    pub fn current(&self) -> bool {
        self.era == own_now().1
    }

    /// Whether another request for `url` can go down this connection.
    pub fn fits(&self, url: &Url) -> bool {
        !self.closing && self.left == 0 && self.host == url.host && self.port == url.port && self.tls == url.tls
    }

    pub fn request(&mut self, method: &str, path: &str, body: Option<&[u8]>, p: Patience) -> Res<Head> {
        self.request_with(method, path, "", body, p)
    }

    /// The same with further fields, each ending in a line break.
    pub fn request_with(&mut self, method: &str, path: &str, more: &str, body: Option<&[u8]>, p: Patience) -> Res<Head> {
        let (prefix, host) = (&self.prefix, &self.authority);
        let mut req = format!(
            "{method} {prefix}{path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {AGENT}\r\nAccept: */*\r\nConnection: keep-alive\r\n{more}"
        );
        if let Some(b) = body {
            req += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len());
        }
        req += "\r\n";
        let mut bytes = req.into_bytes();
        bytes.extend_from_slice(body.unwrap_or_default());
        send(&mut self.stream, &bytes, p)?;

        self.chunk = false;
        loop {
            let head = self.head(p)?;
            // "Go on" and early hints come before the real answer.
            if !(100..200).contains(&head.status) {
                return Ok(head);
            }
        }
    }

    fn head(&mut self, p: Patience) -> Res<Head> {
        self.compact();
        let start = Instant::now();
        let end = loop {
            if let Some(i) = head_end(&self.buf) {
                break i;
            }
            if self.buf.len() > 64 * 1024 {
                return fail("oversized response");
            }
            self.fill(start, p)?;
        };
        let text = String::from_utf8_lossy(&self.buf[..end]).into_owned();
        self.pos = end;
        let mut lines = text.lines();
        let status = lines
            .next()
            .filter(|l| l.starts_with("HTTP/1."))
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|c| c.parse().ok());
        let Some(status) = status else { return fail("not an HTTP answer") };
        if text.starts_with("HTTP/1.0") {
            self.closing = true;
        }
        let mut head = Head { status, length: None, chunked: false, time_left: None, fields: vec![] };
        for l in lines {
            let Some((k, v)) = l.split_once(':') else { continue };
            let v = v.trim();
            let k = k.trim().to_ascii_lowercase();
            match k.as_str() {
                "content-length" => head.length = v.parse().ok(),
                "transfer-encoding" => head.chunked = v.eq_ignore_ascii_case("chunked"),
                "connection" | "proxy-connection" if v.eq_ignore_ascii_case("close") => self.closing = true,
                "x-mega-time-left" => head.time_left = v.parse().ok(),
                _ => {}
            }
            head.fields.push((k, v.into()));
        }
        if head.chunked {
            head.length = None;
        }
        self.left = head.length.unwrap_or(0);
        if head.length.is_none() {
            self.closing = true;
        }
        Ok(head)
    }

    /// Reads up to `out.len()` bytes of a body whose length is known.
    pub fn read_body(&mut self, out: &mut [u8], p: Patience) -> Res<usize> {
        let want = (out.len() as u64).min(self.left) as usize;
        if want == 0 {
            return Ok(0);
        }
        let start = Instant::now();
        loop {
            if self.pos < self.buf.len() {
                let n = want.min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                self.left -= n as u64;
                return Ok(n);
            }
            match self.stream.read_some(&mut out[..want]) {
                Ok(0) => return fail("connection closed early"),
                Ok(n) => {
                    self.left -= n as u64;
                    return Ok(n);
                }
                Err(e) if waiting(&e) => p.check(start)?,
                Err(e) => return fail(e),
            }
        }
    }

    /// Reads some of a body, whichever way its end is marked; 0 once it's over.
    pub fn read_on(&mut self, head: &Head, out: &mut [u8], p: Patience) -> Res<usize> {
        if head.length.is_some() {
            return self.read_body(out, p);
        }
        if head.chunked {
            if self.left == 0 {
                if self.chunk {
                    self.line(p)?;
                }
                let line = self.line(p)?;
                self.left = u64::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| NetError::Failed("bad chunk".into()))?;
                self.chunk = true;
                self.compact();
            }
            return self.read_body(out, p);
        }
        // The body runs until the connection closes.
        let start = Instant::now();
        loop {
            if self.pos < self.buf.len() {
                let n = out.len().min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            match self.stream.read_some(out) {
                Ok(n) => return Ok(n),
                Err(e) if waiting(&e) => p.check(start)?,
                // Many servers don't say goodbye properly.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                Err(e) => return fail(e),
            }
        }
    }

    /// Reads a whole small body, whichever way its end is marked.
    pub fn read_all(&mut self, head: &Head, limit: usize, p: Patience) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        if head.chunked {
            loop {
                let line = self.line(p)?;
                let n = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
                    .map_err(|_| NetError::Failed("bad chunk".into()))?;
                if n == 0 {
                    break;
                }
                if out.len() + n > limit {
                    return fail("response too large");
                }
                let start = Instant::now();
                while self.buf.len() - self.pos < n + 2 {
                    self.fill(start, p)?;
                }
                out.extend_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n + 2;
                self.compact();
            }
            self.closing = true;
            return Ok(out);
        }
        if let Some(len) = head.length {
            if len as usize > limit {
                return fail("response too large");
            }
            out.resize(len as usize, 0);
            let mut at = 0;
            while at < out.len() {
                at += self.read_body(&mut out[at..], p)?;
            }
            return Ok(out);
        }
        // Neither: the body runs until the connection closes.
        let start = Instant::now();
        while out.len() <= limit {
            out.extend_from_slice(&self.buf[self.pos..]);
            self.pos = self.buf.len();
            self.compact();
            if self.fill(start, p).is_err() {
                return Ok(out);
            }
        }
        fail("response too large")
    }

    fn line(&mut self, p: Patience) -> Res<String> {
        let start = Instant::now();
        loop {
            if let Some(i) = find(&self.buf[self.pos..], b"\r\n") {
                let s = String::from_utf8_lossy(&self.buf[self.pos..self.pos + i]).into_owned();
                self.pos += i + 2;
                return Ok(s);
            }
            self.fill(start, p)?;
        }
    }

    fn compact(&mut self) {
        self.buf.drain(..self.pos);
        self.pos = 0;
    }

    fn fill(&mut self, start: Instant, p: Patience) -> Res<()> {
        let mut tmp = [0u8; 16 * 1024];
        loop {
            match self.stream.read_some(&mut tmp) {
                Ok(0) => return fail("connection closed"),
                Ok(n) => {
                    self.buf.extend_from_slice(&tmp[..n]);
                    return Ok(());
                }
                Err(e) if waiting(&e) => p.check(start)?,
                Err(e) => return fail(e),
            }
        }
    }
}

/// Where a response's header ends. Some of MEGA's storage servers end lines,
/// or even the header, with a bare line feed, so either kind will do.
fn head_end(buf: &[u8]) -> Option<usize> {
    (0..buf.len()).filter(|i| buf[*i] == b'\n').find_map(|i| match &buf[i + 1..] {
        [b'\n', ..] => Some(i + 2),
        [b'\r', b'\n', ..] => Some(i + 3),
        _ => None,
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn dial(addr: SocketAddr, p: Patience) -> Res<TcpStream> {
    if p.cancel.load(Ordering::Relaxed) {
        return Err(NetError::Cancelled);
    }
    let s = TcpStream::connect_timeout(&addr, p.connect).map_err(|e| NetError::Failed(e.to_string()))?;
    if SIPPING.load(Ordering::Relaxed) {
        hold(&s, true);
    }
    let set = || -> io::Result<()> {
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(POLL))?;
        s.set_write_timeout(Some(POLL))
    };
    set().map_err(|e| NetError::Failed(e.to_string()))?;
    Ok(s)
}

fn send(s: &mut Stream, mut data: &[u8], p: Patience) -> Res<()> {
    let start = Instant::now();
    while !data.is_empty() {
        match s.write_some(data) {
            Ok(0) => return fail("connection closed"),
            Ok(n) => data = &data[n..],
            Err(e) if waiting(&e) => p.check(start)?,
            Err(e) => return fail(e),
        }
    }
    loop {
        match s.flush() {
            Ok(()) => return Ok(()),
            Err(e) if waiting(&e) => p.check(start)?,
            Err(e) => return fail(e),
        }
    }
}

fn recv_exact(s: &mut Stream, out: &mut [u8], p: Patience) -> Res<()> {
    let start = Instant::now();
    let mut at = 0;
    while at < out.len() {
        match s.read_some(&mut out[at..]) {
            Ok(0) => return fail("proxy closed the connection"),
            Ok(n) => at += n,
            Err(e) if waiting(&e) => p.check(start)?,
            Err(e) => return fail(e),
        }
    }
    Ok(())
}

fn http_tunnel(s: &mut Stream, host: &str, port: u16, login: Option<&(String, String)>, p: Patience) -> Res<()> {
    let at = joined(host, port);
    let login = login.map(|(u, w)| format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{w}")))).unwrap_or_default();
    send(s, format!("CONNECT {at} HTTP/1.1\r\nHost: {at}\r\n{login}\r\n").as_bytes(), p)?;
    // One byte at a time, so nothing that follows the header is swallowed.
    let mut head = Vec::new();
    while head_end(&head).is_none() {
        if head.len() > 8192 {
            return fail("bad proxy answer");
        }
        let mut b = [0];
        recv_exact(s, &mut b, p)?;
        head.push(b[0]);
    }
    let line = String::from_utf8_lossy(&head);
    let line = line.lines().next().unwrap_or("");
    match line.split(' ').nth(1).filter(|_| line.starts_with("HTTP/1.")) {
        Some("200") => Ok(()),
        Some("407") => Err(NetError::Own("Your proxy wants another name and password")),
        Some("403" | "405") => Err(NetError::Own("Your proxy doesn't allow this")),
        // It's there, but the site isn't.
        Some("502" | "503" | "504") => Err(NetError::Own(UNREACHABLE)),
        _ => fail("proxy refused the tunnel"),
    }
}

fn socks_tunnel(s: &mut Stream, host: &str, port: u16, login: Option<&(String, String)>, p: Patience) -> Res<()> {
    const LOGIN: NetError = NetError::Own("Your proxy wants another name and password");
    let login = login.filter(|(u, w)| u.len() < 256 && w.len() < 256);
    send(s, if login.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] }, p)?;
    let mut r = [0; 2];
    recv_exact(s, &mut r, p)?;
    match (r, login) {
        ([5, 0], _) => {}
        ([5, 2], Some((u, w))) => {
            let mut b = vec![1, u.len() as u8];
            b.extend_from_slice(u.as_bytes());
            b.push(w.len() as u8);
            b.extend_from_slice(w.as_bytes());
            send(s, &b, p)?;
            recv_exact(s, &mut r, p)?;
            if r[1] != 0 {
                return Err(LOGIN);
            }
        }
        ([5, _], _) => return Err(LOGIN),
        _ => return fail("bad proxy answer"),
    }
    let mut req = vec![5, 1, 0, 3, host.len() as u8];
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    send(s, &req, p)?;
    let mut h = [0; 4];
    recv_exact(s, &mut h, p)?;
    match h {
        [5, 0, ..] => {}
        [5, 2, ..] => return Err(NetError::Own("Your proxy doesn't allow this")),
        [5, 3..=6, ..] => return Err(NetError::Own(UNREACHABLE)),
        _ => return fail("proxy refused the tunnel"),
    }
    let n = match h[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut l = [0];
            recv_exact(s, &mut l, p)?;
            l[0] as usize
        }
        _ => return fail("bad proxy answer"),
    };
    recv_exact(s, &mut vec![0; n + 2], p)
}

fn forged(e: &io::Error) -> bool {
    matches!(e.get_ref().and_then(|e| e.downcast_ref()), Some(rustls::Error::InvalidCertificate(_)))
}

fn handshake(mut tcp: TcpStream, host: &str, p: Patience) -> Res<Stream> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| NetError::Failed(e.to_string()))?;
    let mut c = rustls::ClientConnection::new(tls_config(), name).map_err(|e| NetError::Failed(e.to_string()))?;
    let start = Instant::now();
    while c.is_handshaking() {
        match c.complete_io(&mut tcp) {
            Ok(_) => {}
            Err(e) if waiting(&e) => p.check(start)?,
            Err(e) if forged(&e) => return Err(NetError::Forged),
            Err(e) => return fail(e),
        }
    }
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(c, tcp))))
}

/// What to say when it isn't.
pub fn offline() -> &'static str {
    if own().is_some() { "Your proxy doesn't answer" } else { "No internet connection" }
}

/// Whether the internet is there at all, asked at most every few seconds.
pub fn online() -> bool {
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, up)) = last.filter(|(t, _)| t.elapsed() < Duration::from_secs(4)) {
        return up;
    }
    if let Some(o) = own() {
        let up = (o.host.as_str(), o.port).to_socket_addrs().is_ok_and(|mut a| a.any(|a| TcpStream::connect_timeout(&a, Duration::from_millis(2500)).is_ok()));
        *last = Some((Instant::now(), up));
        return up;
    }
    let up = [[1, 1, 1, 1], [8, 8, 8, 8], [9, 9, 9, 9]].iter().any(|a| TcpStream::connect_timeout(&(*a, 443).into(), Duration::from_millis(2500)).is_ok());
    *last = Some((Instant::now(), up));
    up
}

/// One request on a fresh connection, body and all.
pub fn fetch(method: &str, url: &Url, body: Option<&[u8]>, limit: usize, p: Patience) -> Res<(Head, Vec<u8>)> {
    let mut c = Conn::open(url, None, p)?;
    let head = c.request(method, &url.path, body, p)?;
    let data = c.read_all(&head, limit, p)?;
    Ok((head, data))
}

/// The same for a small file, by way of the user's own proxy.
pub fn get(url: &Url, limit: usize, p: Patience) -> Res<(Head, Vec<u8>)> {
    let mut c = Conn::open_own(url, p)?;
    let head = c.request("GET", &url.path, None, p)?;
    let data = c.read_all(&head, limit, p)?;
    Ok((head, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_address_of_an_own_proxy() {
        for (s, want) in [("1.2.3.4:80", Some(("1.2.3.4", 80))), (" socks5://a.b:1080/ ", Some(("a.b", 1080))), ("[::1]:9", Some(("::1", 9))), ("a.b", None), (":80", None), ("a b:80", None), ("u:p@h:80", None), ("a:0", None), ("a:99999", None)] {
            assert_eq!(Own::read(s), want.map(|(h, p)| (h.to_string(), p)), "{s}");
        }
        let o = Own { socks: true, host: "::1".into(), port: 9, login: Some(("a@b".into(), "c:d".into())) };
        assert_eq!(o.link(), "socks5h://a%40b:c%3Ad@[::1]:9");
        assert!(near("192.168.1.4") && near("localhost") && near("[::1]") && near("nas") && near("nas.local") && !near("example.org") && !near("8.8.8.8"));
    }

    #[test]
    fn understands_sloppy_headers() {
        use std::io::{Read, Write};
        // As really sent by one of MEGA's servers.
        let sloppy = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nAccess-Control-Allow-Origin: *\nAccess-Control-Allow-Headers: xAccess-Control-Max-Age: 86400\nCache-Control: no-store\n\r\n";
        for head in [sloppy, "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n", "HTTP/1.1 200 OK\nContent-Length: 5\n\n"] {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = Url::parse(&format!("http://{}/x", l.local_addr().unwrap())).unwrap();
            std::thread::spawn(move || {
                let mut s = l.accept().unwrap().0;
                let _ = s.read(&mut [0; 1024]);
                s.write_all(head.as_bytes()).unwrap();
                s.write_all(b"\r\n\n\na").unwrap(); // the body may look like an ending too
                let _ = s.read(&mut [0; 1]);
            });
            let no = AtomicBool::new(false);
            let p = Patience { cancel: &no, connect: Duration::from_secs(2), stall: Duration::from_secs(2) };
            let (h, body) = fetch("GET", &url, None, 100, p).unwrap();
            assert_eq!((h.status, h.length, &body[..]), (200, Some(5), &b"\r\n\n\na"[..]), "{head:?}");
        }
    }

    #[test]
    fn urls_and_proxies() {
        let u = Url::parse("https://gfs1.example.co.nz/dl/abc").unwrap();
        assert_eq!((u.tls, u.port, u.path.as_str()), (true, 443, "/dl/abc"));
        let u = Url::parse("http://127.0.0.1:81").unwrap();
        assert_eq!((u.port, u.path.as_str()), (81, "/"));
        let p = ProxyAddr::parse("socks5://8.8.8.8:1080", Scheme::Http).unwrap();
        assert_eq!((p.scheme, p.to_string().as_str()), (Scheme::Socks5, "socks5://8.8.8.8:1080"));
        assert!(ProxyAddr::parse("8.8.8.8:80", Scheme::Http).is_some());
        let p = ProxyAddr::parse("plain://8.8.8.8:80", Scheme::Http).unwrap();
        assert_eq!((p.scheme, p.to_string().as_str()), (Scheme::Plain, "plain://8.8.8.8:80"));
        for bad in ["0.0.0.0:80", "192.168.1.1:80", "8.8.8.8", "socks4://8.8.8.8:80", "8.8.8.8:0"] {
            assert!(ProxyAddr::parse(bad, Scheme::Http).is_none(), "{bad}");
        }
    }
}
