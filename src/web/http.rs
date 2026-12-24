//! What a browser does around a request: redirects, cookies, names of files.

use super::Trouble;
use crate::net::{Conn, Head, NetError, Patience, Url};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Where a link leads, and the name and password it may carry.
#[derive(Clone, PartialEq, Debug)]
pub struct Address {
    pub url: Url,
    auth: Option<String>,
}

impl Address {
    pub fn parse(s: &str) -> Option<Address> {
        let s = s.trim();
        let (scheme, rest) = s.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let rest = rest.split('#').next()?;
        let n = rest.find(['/', '?']).unwrap_or(rest.len());
        let (host, path) = rest.split_at(n);
        let (user, host) = host.rsplit_once('@').map_or((None, host), |(u, h)| (Some(u), h));
        if host.is_empty() || !host.is_ascii() || host.contains(char::is_whitespace) {
            return None;
        }
        let path = if path.starts_with('/') { path.into() } else { format!("/{path}") };
        let url = Url::parse(&format!("{scheme}://{}{}", host.to_ascii_lowercase(), clean(&path)))?;
        let auth = user.map(|u| {
            use base64::Engine;
            let (a, b) = u.split_once(':').unwrap_or((u, ""));
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", decode(a), decode(b)))
        });
        Some(Address { url, auth })
    }

    /// Where a redirect from here goes, or a link in what's there.
    pub fn join(&self, to: &str) -> Option<Address> {
        let u = &self.url;
        let scheme = if u.tls { "https" } else { "http" };
        let host = origin(u);
        let to = to.trim();
        let dir = |p: &str| p.split('?').next().unwrap_or("").rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string());
        let next = match to {
            t if t.split('?').next().unwrap_or("").contains("://") => t.to_string(),
            t if t.starts_with("//") => format!("{scheme}:{t}"),
            t if t.starts_with('/') => format!("{host}{t}"),
            t if t.starts_with('?') => format!("{host}{}{t}", u.path.split('?').next().unwrap_or("/")),
            t => format!("{host}{}", flat(&format!("{}/{t}", dir(&u.path)))),
        };
        let mut a = Address::parse(&next)?;
        if a.url.host == u.host && a.auth.is_none() {
            a.auth = self.auth.clone();
        }
        Some(a)
    }

    pub fn text(&self) -> String {
        format!("{}{}", origin(&self.url), self.url.path)
    }
}

fn origin(u: &Url) -> String {
    let port = if u.port == if u.tls { 443 } else { 80 } { String::new() } else { format!(":{}", u.port) };
    format!("{}://{}{port}", if u.tls { "https" } else { "http" }, u.host)
}

/// Works off "." and ".." in a path.
fn flat(path: &str) -> String {
    let (p, q) = path.split_once('?').map_or((path, None), |(p, q)| (p, Some(q)));
    let mut out: Vec<&str> = vec![];
    for s in p.split('/').skip(1) {
        match s {
            "." => {}
            ".." => _ = out.pop(),
            s => out.push(s),
        }
    }
    format!("/{}{}", out.join("/"), q.map(|q| format!("?{q}")).unwrap_or_default())
}

/// Percent-encodes what may not stand in a request, and nothing else.
fn clean(path: &str) -> String {
    path.bytes().map(|b| if b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).unwrap_or_else(|e| e.into_bytes().iter().map(|b| *b as char).collect())
}

#[derive(Clone, PartialEq, Debug)]
struct Cookie {
    domain: String,
    /// Not for hosts under that domain.
    exact: bool,
    path: String,
    secure: bool,
    name: String,
    value: String,
}

impl Cookie {
    fn fits(&self, u: &Url) -> bool {
        let host = u.host == self.domain || !self.exact && u.host.strip_suffix(&self.domain).is_some_and(|h| h.ends_with('.'));
        let p = u.path.split('?').next().unwrap_or("/");
        let path = p == self.path || p.strip_prefix(&self.path).is_some_and(|r| self.path.ends_with('/') || r.starts_with('/'));
        host && path && (u.tls || !self.secure)
    }
}

#[derive(Clone, Default, Debug)]
pub struct Jar(Vec<Cookie>);

impl Jar {
    /// Reads the cookies.txt format.
    pub fn read(text: &str) -> Jar {
        Jar(text.lines().filter_map(|l| {
            let l = l.strip_prefix("#HttpOnly_").unwrap_or(l);
            if l.starts_with('#') {
                return None;
            }
            let f: Vec<&str> = l.split('\t').collect();
            let [domain, sub, path, secure, _, name, value] = f[..] else { return None };
            Some(Cookie { domain: domain.trim_start_matches('.').to_ascii_lowercase(), exact: sub != "TRUE", path: path.into(), secure: secure == "TRUE", name: name.into(), value: value.into() })
        }).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn line(&self, u: &Url) -> String {
        let all: Vec<String> = self.0.iter().filter(|c| c.fits(u) && !(c.name.clone() + &c.value).contains(['\r', '\n'])).map(|c| format!("{}={}", c.name, c.value)).collect();
        if all.is_empty() { String::new() } else { format!("Cookie: {}\r\n", all.join("; ")) }
    }

    fn set(&mut self, u: &Url, line: &str) {
        let mut parts = line.split(';').map(str::trim);
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else { return };
        let dir = u.path.split('?').next().unwrap_or("/").rsplit_once('/').map_or("", |(d, _)| d);
        let mut c = Cookie { domain: u.host.clone(), exact: true, path: if dir.is_empty() { "/".into() } else { dir.into() }, secure: false, name: name.trim().into(), value: value.trim().into() };
        let mut gone = false;
        for a in parts {
            let (k, v) = a.split_once('=').unwrap_or((a, ""));
            match k.trim().to_ascii_lowercase().as_str() {
                "domain" => {
                    let d = v.trim().trim_start_matches('.').to_ascii_lowercase();
                    // Nobody sets cookies for others, or for all of ".com".
                    if d != u.host && !(d.contains('.') && u.host.ends_with(&format!(".{d}"))) {
                        return;
                    }
                    (c.domain, c.exact) = (d, false);
                }
                "path" if v.starts_with('/') => c.path = v.into(),
                "secure" => c.secure = true,
                "max-age" => gone |= v.trim().parse::<i64>().is_ok_and(|n| n <= 0),
                _ => {}
            }
        }
        self.0.retain(|o| (&o.domain, &o.path, &o.name) != (&c.domain, &c.path, &c.name));
        if !gone {
            self.0.push(c);
        }
    }
}

/// Cookies live as long as this does.
#[derive(Default)]
pub struct Session {
    jar: Mutex<Jar>,
    /// What else a browser said when it asked for this, and what it calls
    /// itself.
    more: String,
    agent: String,
    /// Demuse says who it is, as passing for a browser didn't do.
    own: AtomicBool,
}

/// Whether a site wants proof that there's a person. Cloudflare asks those for
/// it that call themselves a browser but don't quite look like one.
fn doubted(h: &Head) -> bool {
    h.get("cf-mitigated").is_some_and(|v| v.eq_ignore_ascii_case("challenge"))
}

/// Connections that nobody needs right now. Opening one takes longer than
/// fetching a small file.
static IDLE: Mutex<Vec<(Instant, Conn)>> = Mutex::new(vec![]);

/// Puts a connection aside whose last answer was read to the end.
pub fn keep(conn: Conn) {
    let mut all = IDLE.lock().unwrap_or_else(|p| p.into_inner());
    all.retain(|c| c.0.elapsed() < Duration::from_secs(20));
    if all.len() < 12 {
        all.push((Instant::now(), conn));
    }
}

fn idle(url: &Url) -> Option<Conn> {
    let mut all = IDLE.lock().unwrap_or_else(|p| p.into_inner());
    let i = all.iter().rposition(|c| c.0.elapsed() < Duration::from_secs(20) && c.1.fits(url) && c.1.current())?;
    Some(all.swap_remove(i).1)
}

/// The start of an answer; its body is still to be read.
pub struct Reply {
    pub conn: Conn,
    pub head: Head,
    pub at: Address,
    /// A checksum that was named on the way, as `sha256:…`.
    pub sum: Option<String>,
}

impl Session {
    pub fn with(jar: Jar) -> Session {
        Session { jar: Mutex::new(jar), ..Default::default() }
    }

    /// Asks the way a browser did.
    pub fn like(p: &super::Pass) -> Session {
        let field = |k: &str, v: &str| if v.is_empty() || v.contains(|c: char| c.is_control()) { String::new() } else { format!("{k}: {v}\r\n") };
        Session { jar: Mutex::new(Jar::read(&p.cookies)), more: field("Referer", &p.referer), agent: field("User-Agent", &p.agent), ..Default::default() }
    }

    fn fields(&self, a: &Address, range: Option<(u64, u64)>) -> String {
        let mut s = self.jar.lock().unwrap_or_else(|p| p.into_inner()).line(&a.url);
        if let Some(b) = &a.auth {
            s += &format!("Authorization: Basic {b}\r\n");
        }
        if let Some((from, to)) = range {
            s += &format!("Range: bytes={from}-{to}\r\n");
        }
        s += &self.more;
        s += if self.own.load(Ordering::Relaxed) { concat!("User-Agent: Demuse/", env!("CARGO_PKG_VERSION"), "\r\n") } else { &self.agent };
        // Packed, a file would arrive changed.
        s + "Accept-Encoding: identity\r\nAccept-Language: en-US,en;q=0.7\r\n"
    }

    /// Asks for a part of a file whose place is known, on `conn` if that fits.
    pub fn part(&self, conn: &mut Option<Conn>, a: &Address, from: u64, to: u64, p: Patience) -> Result<Head, NetError> {
        loop {
            let fields = self.fields(a, Some((from, to)));
            let head = if let Some(c) = conn.as_mut().filter(|c| c.fits(&a.url) && c.current()) {
                c.request_with("GET", &a.url.path, &fields, None, p)?
            } else {
                let (c, head) = ask(a, &fields, p)?;
                *conn = Some(c);
                head
            };
            if !doubted(&head) || self.own.swap(true, Ordering::Relaxed) {
                return Ok(head);
            }
            *conn = None;
        }
    }

    /// Asks for `link` and follows wherever it leads.
    pub fn open(&self, link: &str, range: Option<(u64, u64)>, p: Patience) -> Result<Reply, Trouble> {
        let mut at = Address::parse(link).ok_or_else(|| Trouble::Final("That isn't a link".into()))?;
        let mut sum = None;
        for _ in 0..12 {
            let (conn, head) = ask(&at, &self.fields(&at, range), p).map_err(unreachable)?;
            {
                let mut jar = self.jar.lock().unwrap_or_else(|p| p.into_inner());
                head.fields.iter().filter(|(k, _)| k == "set-cookie").for_each(|(_, v)| jar.set(&at.url, v));
            }
            // Hugging Face says it before it passes one on to where files are.
            if let Some(s) = head.get("x-linked-etag").map(|e| e.trim_matches('"')).filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
                sum = Some(format!("sha256:{}", s.to_ascii_lowercase())).filter(|_| at.url.host == "huggingface.co");
            }
            if doubted(&head) && !self.own.swap(true, Ordering::Relaxed) {
                continue;
            }
            match (head.status, head.get("location")) {
                (301 | 302 | 303 | 307 | 308, Some(to)) => at = at.join(to).ok_or_else(|| Trouble::Final("This link leads somewhere Demuse can't follow".into()))?,
                _ => return Ok(Reply { conn, head, at, sum }),
            }
        }
        Err(Trouble::Final("This link only leads in circles".into()))
    }

    /// Reads a web page.
    pub fn page(&self, link: &str, limit: usize, p: Patience) -> Result<(u16, Address, String), Trouble> {
        let mut r = self.open(link, None, p)?;
        let b = r.conn.read_all(&r.head, limit, p).map_err(unreachable)?;
        Ok((r.head.status, r.at, String::from_utf8_lossy(&b).into_owned()))
    }
}

/// Sends a request on an idle connection or a new one.
fn ask(a: &Address, fields: &str, p: Patience) -> Result<(Conn, Head), NetError> {
    if let Some(mut c) = idle(&a.url) {
        // The other side may have hung up meanwhile.
        match c.request_with("GET", &a.url.path, fields, None, p) {
            Ok(h) => return Ok((c, h)),
            Err(NetError::Cancelled) => return Err(NetError::Cancelled),
            Err(_) => {}
        }
    }
    let mut c = Conn::open_own(&a.url, p)?;
    let h = c.request_with("GET", &a.url.path, fields, None, p)?;
    Ok((c, h))
}

pub fn unreachable(e: NetError) -> Trouble {
    match e {
        NetError::Cancelled => Trouble::Cancelled,
        NetError::Forged => Trouble::Passing("The site's certificate isn't valid".into(), None),
        NetError::Own(s) => Trouble::Passing(s.into(), None),
        NetError::Failed(s) if s.starts_with("can't find") => Trouble::Passing("Can't find this site".into(), None),
        NetError::Failed(_) => Trouble::Passing("Can't reach the site".into(), None),
    }
}

/// How long the server asks to be left alone.
pub fn retry_after(h: &Head) -> Option<Duration> {
    h.get("retry-after")?.parse::<u64>().ok().map(|s| Duration::from_secs(s.clamp(1, 3600)))
}

/// `bytes 0-99/1234` as its start, its end and the whole size.
pub fn content_range(h: &Head) -> Option<(u64, u64, Option<u64>)> {
    let r = h.get("content-range")?.trim();
    let (span, all) = r.strip_prefix("bytes").or(r.strip_prefix("Bytes"))?.trim_start_matches([' ', '=']).split_once('/')?;
    let (a, b) = span.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?, all.trim().parse().ok()))
}

/// The name a server gives to what it sends.
pub fn disposition(v: &str) -> Option<String> {
    let mut plain = None;
    // Split at semicolons outside of quotes.
    let (mut parts, mut quoted, mut escaped) = (vec![String::new()], false, false);
    for c in v.chars() {
        match c {
            _ if escaped => (escaped, _) = (false, parts.last_mut().expect("never empty").push(c)),
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => parts.push(String::new()),
            c => parts.last_mut().expect("never empty").push(c),
        }
    }
    for p in &parts {
        let Some((k, v)) = p.split_once('=') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let name = v.splitn(3, '\'').nth(2).map(decode).filter(|n| !n.trim().is_empty());
                if name.is_some() {
                    return name;
                }
            }
            "filename" => plain = Some(if v.contains('%') { decode(v.trim()) } else { v.trim().to_string() }),
            _ => {}
        }
    }
    plain.filter(|n| !n.is_empty())
}

/// A file's ending for what a server says it is.
fn ending(kind: &str) -> Option<&'static str> {
    Some(match kind.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "application/pdf" => "pdf",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/x-rar-compressed" | "application/vnd.rar" | "application/x-rar" => "rar",
        "application/x-7z-compressed" => "7z",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-xz" => "xz",
        "application/json" => "json",
        "application/vnd.android.package-archive" => "apk",
        "application/epub+zip" => "epub",
        "video/mp4" => "mp4",
        "video/x-matroska" => "mkv",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/ogg" => "ogg",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/csv" => "csv",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        _ => return None,
    })
}

fn has_ending(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(a, e)| !a.is_empty() && (1..=8).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()) && !e.chars().all(|c| c.is_ascii_digit()))
}

/// What to call a file: as the server says, or like its address.
pub fn name(head: &Head, asked: &str, at: &Address) -> String {
    let kind = head.get("content-type").unwrap_or("");
    if let Some(n) = head.get("content-disposition").and_then(disposition) {
        // Only the name, wherever they'd like it to go.
        let n = n.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        if !n.trim().is_empty() {
            return n;
        }
    }
    let last = |path: &str| Some(decode(path.split(['?', '#']).next()?.rsplit('/').next()?)).filter(|n| !n.is_empty());
    let asked = Address::parse(asked).and_then(|a| last(&a.url.path));
    let led = last(&at.url.path);
    let n = [&asked, &led].into_iter().flatten().find(|n| has_ending(n)).or(led.as_ref()).or(asked.as_ref()).cloned().unwrap_or_else(|| at.url.host.clone());
    match ending(kind).filter(|_| !has_ending(&n)) {
        Some(e) => format!("{n}.{e}"),
        None => n,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Address {
        Address::parse(s).unwrap()
    }

    #[test]
    fn follows_links_like_a_browser() {
        let at = a("https://User:p%40ss@Files.Example.com:8443/a/b c/d.zip?x=1#top");
        assert_eq!((at.url.host.as_str(), at.url.port, at.url.path.as_str()), ("files.example.com", 8443, "/a/b%20c/d.zip?x=1"));
        assert_eq!(at.auth.as_deref(), Some("VXNlcjpwQHNz"));
        for (to, end) in [
            ("/x", "https://files.example.com:8443/x"), ("//cdn.b/y?q", "https://cdn.b/y?q"), ("http://o.b", "http://o.b/"),
            ("../z?u=http://q", "https://files.example.com:8443/a/z?u=http://q"), ("e.zip", "https://files.example.com:8443/a/b%20c/e.zip"), ("?n", "https://files.example.com:8443/a/b%20c/d.zip?n"),
        ] {
            assert_eq!(at.join(to).unwrap().text(), end, "{to}");
        }
        assert!(at.join("/x").unwrap().auth.is_some() && at.join("https://o.b/").unwrap().auth.is_none(), "the password stays with its site");
        assert!(Address::parse("ftp://a.b/c").is_none() && Address::parse("https:///x").is_none() && Address::parse("words").is_none());
        assert_eq!(a("https://a.b?x=1").url.path, "/?x=1");
    }

    #[test]
    fn cookies_go_only_where_they_belong() {
        let mut j = Jar::read("# Netscape\n.example.com\tTRUE\t/\tTRUE\t1\tsid\t1\n#HttpOnly_www.example.com\tFALSE\t/d\tFALSE\t0\th\t2\nbroken line\n");
        let line = |j: &Jar, u: &str| j.line(&a(u).url);
        assert_eq!(line(&j, "https://www.example.com/d/x"), "Cookie: sid=1; h=2\r\n");
        assert_eq!(line(&j, "https://a.www.example.com/dx"), "Cookie: sid=1\r\n");
        assert_eq!(line(&j, "http://www.example.com/d"), "Cookie: h=2\r\n", "secure ones only over TLS");
        assert_eq!(line(&j, "https://notexample.com/"), "");
        assert_eq!(line(&j, "https://example.com.evil.net/"), "");
        let u = a("https://dl.site.org/a/b").url;
        j.set(&u, "t=9; Path=/; Domain=site.org; HttpOnly");
        j.set(&u, "bad=1; Domain=other.org");
        j.set(&u, "all=1; Domain=org");
        assert_eq!(line(&j, "https://www.site.org/"), "Cookie: t=9\r\n");
        j.set(&u, "t=; Path=/; Domain=site.org; Max-Age=0");
        assert_eq!(line(&j, "https://www.site.org/"), "");
    }

    #[test]
    fn names_files() {
        for (v, n) in [
            ("attachment; filename=\"a; b.zip\"", Some("a; b.zip")), ("attachment; filename=plain.bin; size=3", Some("plain.bin")),
            ("attachment; filename=\"x.pdf\"; filename*=UTF-8''%D8%A8.pdf", Some("ب.pdf")), ("inline", None), ("attachment; filename=\"a%20b.txt\"", Some("a b.txt")), ("attachment; filename=\"say \\\"hi\\\".txt\"", Some("say \"hi\".txt")),
        ] {
            assert_eq!(disposition(v).as_deref(), n, "{v}");
        }
        let h = |f: &[(&str, &str)]| Head { status: 200, length: None, chunked: false, time_left: None, fields: f.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        let n = |f: &[(&str, &str)], asked: &str, at: &str| name(&h(f), asked, &a(at));
        assert_eq!(n(&[], "https://a.b/get/file%20one.iso?x=y.z", "https://cdn/8f3a"), "file one.iso");
        assert_eq!(n(&[("content-type", "application/pdf")], "https://a.b/paper/12", "https://a.b/paper/12"), "12.pdf");
        assert_eq!(n(&[("content-type", "application/pdf")], "https://a.b/abs/2301.00001", "https://a.b/pdf/2301.00001"), "2301.00001.pdf");
        assert_eq!(n(&[("content-disposition", "attachment; filename=\"../../etc/passwd\"")], "https://a.b/", "https://a.b/"), "passwd");
        assert_eq!(n(&[], "https://a.b/", "https://a.b/"), "a.b");
    }
}
