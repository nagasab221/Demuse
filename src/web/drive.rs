//! Google Drive: from the links people share to the files themselves.

use super::http::{Address, Session};
use super::{Entry, Trouble};
use crate::net::Patience;
use std::time::Duration;

/// A folder's files are listed up to here, and its folders this deep.
const MOST: usize = 5000;
const DEEP: usize = 12;

#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    /// Its id, and the key some older files need.
    File(String, Option<String>),
    Folder(String, Option<String>),
    /// A document made with Google's own apps, and what it's saved as.
    Doc { app: &'static str, id: String, ext: &'static str },
}

fn id(s: &str) -> Option<String> {
    (s.len() >= 10 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))).then(|| s.into())
}

/// Reads a link to Google Drive or Docs.
pub fn place(link: &str) -> Option<Place> {
    let a = Address::parse(link)?;
    let (path, query) = a.url.path.split_once('?').unwrap_or((&a.url.path, ""));
    let q = |k: &str| query.split('&').find_map(|p| p.strip_prefix(k)?.strip_prefix('=')).filter(|v| !v.is_empty()).map(String::from);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let after = |w: &str| parts.iter().position(|p| *p == w).and_then(|i| id(parts.get(i + 1)?));
    let key = q("resourcekey");
    match a.url.host.as_str() {
        "docs.google.com" => {
            let doc = |app, ext| Some(Place::Doc { app, id: after("d")?, ext });
            match parts.first().copied()? {
                "document" => doc("document", "docx"),
                "spreadsheets" => doc("spreadsheets", "xlsx"),
                "presentation" => doc("presentation", "pptx"),
                "drawings" => doc("drawings", "png"),
                "uc" => Some(Place::File(id(&q("id")?)?, key)),
                _ => None,
            }
        }
        "drive.google.com" | "drive.usercontent.google.com" => {
            if let Some(f) = after("folders").or_else(|| q("id").filter(|_| parts.last().is_some_and(|p| p.to_ascii_lowercase().ends_with("folderview"))).and_then(|i| id(&i))) {
                return Some(Place::Folder(f, key));
            }
            Some(Place::File(after("d").or_else(|| id(&q("id")?))?, key))
        }
        _ => None,
    }
}

impl Place {
    /// The link it's kept by.
    pub fn link(&self) -> String {
        let k = |k: &Option<String>| k.as_ref().map(|k| format!("?resourcekey={k}")).unwrap_or_default();
        match self {
            Place::File(id, key) => format!("https://drive.google.com/file/d/{id}/view{}", k(key)),
            Place::Folder(id, key) => format!("https://drive.google.com/drive/folders/{id}{}", k(key)),
            Place::Doc { app, id, .. } => format!("https://docs.google.com/{app}/d/{id}/edit"),
        }
    }

    /// Where the file itself is asked for.
    fn source(&self) -> String {
        match self {
            // "confirm" is the answer to "too large to scan for viruses".
            Place::File(id, key) => format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t{}", key.as_ref().map(|k| format!("&resourcekey={k}")).unwrap_or_default()),
            Place::Doc { app: "presentation", id, ext } => format!("https://docs.google.com/presentation/d/{id}/export/{ext}"),
            Place::Doc { app: "drawings", id, ext } => format!("https://docs.google.com/drawings/d/{id}/export/{ext}"),
            Place::Doc { app, id, ext } => format!("https://docs.google.com/{app}/d/{id}/export?format={ext}"),
            Place::Folder(..) => self.link(),
        }
    }
}

/// The address to download from. Google may put a page of its own in between.
///
/// Comes with the answer if it was asked for already.
pub fn source(s: &Session, at: &Place, p: Patience) -> Result<(String, Option<super::http::Reply>), Trouble> {
    let link = at.source();
    let mut r = s.open(&link, Some((0, 0)), p)?;
    if r.head.status == 416 {
        r = s.open(&link, None, p)?; // an empty file has no first byte
    }
    let html = r.head.get("content-type").is_some_and(|t| t.starts_with("text/html"));
    if !html && (200..300).contains(&r.head.status) {
        return Ok((link, Some(r)));
    }
    if r.at.url.host == "accounts.google.com" {
        return Err(Trouble::Login);
    }
    let status = r.head.status;
    let text = String::from_utf8_lossy(&r.conn.read_all(&r.head, 2 << 20, p).map_err(super::http::unreachable)?).into_owned();
    Ok((understand(status, &text)?, None))
}

/// Google allows only so many downloads of a file a day.
pub fn quota(text: &str) -> Option<Trouble> {
    let low = text.to_lowercase();
    ["quota exceeded", "too many users have viewed or downloaded", "download quota"].iter().any(|w| low.contains(w))
        .then(|| Trouble::Passing("Google's download limit for this file is used up for now, which can take a day".into(), Some(Duration::from_secs(3600))))
}

fn understand(status: u16, text: &str) -> Result<String, Trouble> {
    if let Some(l) = form(text) {
        return Ok(l);
    }
    let low = text.to_lowercase();
    let has = |v: &[&str]| v.iter().any(|w| low.contains(w));
    if let Some(t) = quota(text) {
        return Err(t);
    }
    if has(&["given you permission to download", "only the owner and editors can download"]) {
        return Err(Trouble::Final("Its owner doesn't allow downloading this file".into()));
    }
    match status {
        404 | 410 => Err(Trouble::Stale("This file isn't on Google Drive any more".into())),
        429 | 500..=599 => Err(Trouble::Passing("Google Drive asks to slow down".into(), None)),
        401 | 403 => Err(Trouble::Login),
        _ if has(&["you need access", "request access", "servicelogin", "sign in"]) => Err(Trouble::Login),
        _ => Err(Trouble::Final("Google Drive doesn't hand out this file".into())),
    }
}

/// The "download anyway" button.
fn form(text: &str) -> Option<String> {
    let f = &text[text.find("id=\"download-form\"")?..];
    let f = &f[..f.find("</form>").unwrap_or(f.len())];
    let attr = |t: &str, k: &str| {
        let from = t.find(&format!("{k}=\""))? + k.len() + 2;
        Some(plain(&t[from..from + t[from..].find('"')?]))
    };
    let action = attr(f, "action")?;
    // Nobody but Google gets the request.
    let host = Address::parse(&action)?.url.host;
    if !host.ends_with(".google.com") && !host.ends_with(".googleusercontent.com") {
        return None;
    }
    let fields: Vec<String> = f.split("<input").skip(1).filter_map(|i| {
        let i = &i[..i.find('>')?];
        Some(format!("{}={}", encode(&attr(i, "name")?), encode(&attr(i, "value")?)))
    }).collect();
    Some(format!("{action}?{}", fields.join("&")))
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Text out of HTML.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out += &rest[..i];
        rest = &rest[i..];
        let end = rest.find(';').filter(|n| *n < 12);
        let c = end.and_then(|n| match &rest[1..n] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            e => {
                let e = e.strip_prefix('#')?;
                char::from_u32(match e.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => e.parse().ok()?,
                })
            }
        });
        match (c, end) {
            (Some(c), Some(n)) => (out, rest) = (out + &c.to_string(), &rest[n + 1..]),
            _ => (out, rest) = (out + "&", &rest[1..]),
        }
    }
    out + rest
}

/// A folder's name and what's in it: names with their links.
fn contents(html: &str) -> (Option<String>, Vec<(String, String)>) {
    let between = |s: &str, a: &str, b: &str| {
        let from = s.find(a)? + a.len();
        Some(s[from..from + s[from..].find(b)?].to_string())
    };
    let title = between(html, "<title>", "</title>").map(|t| plain(&t));
    let all = html.split("class=\"flip-entry\"").skip(1).filter_map(|e| Some((plain(&between(e, "flip-entry-title\">", "</div>")?), plain(&between(e, "href=\"", "\"")?)))).collect();
    (title, all)
}

/// Everything in a folder and the folders in it, and its name.
pub fn list(s: &Session, id: &str, key: Option<&str>, p: Patience) -> Result<Listing, Trouble> {
    let mut out = Listing::default();
    let mut todo = vec![(id.to_string(), key.map(String::from), vec![])];
    let mut seen = std::collections::HashSet::from([id.to_string()]);
    while !todo.is_empty() && out.files.len() < MOST {
        // A few folders at once, as each takes a second or two.
        let now: Vec<_> = todo.drain(..todo.len().min(6)).collect();
        let pages: Vec<_> = std::thread::scope(|t| {
            let all: Vec<_> = now.iter().map(|(id, key, _)| t.spawn(|| page(s, id, key.as_deref(), p))).collect();
            all.into_iter().map(|h| h.join().unwrap_or(Err(Trouble::Final("Can't read this folder".into())))).collect()
        });
        for ((_, _, path), page) in now.into_iter().zip(pages) {
            let html = match page {
                Ok(h) => h,
                // One of the folders inside may be private, unlike the rest.
                Err(t) if t != Trouble::Cancelled && !path.is_empty() => {
                    out.missing += 1;
                    continue;
                }
                Err(t) => return Err(t),
            };
            let (title, all) = contents(&html);
            if path.is_empty() {
                out.name = title.filter(|n| !n.trim().is_empty()).unwrap_or("Google Drive".into());
            }
            for (title, href) in all {
                match place(&href) {
                    Some(Place::Folder(id, key)) if path.len() < DEEP && seen.insert(id.clone()) => todo.push((id, key, [&path[..], &[title]].concat())),
                    Some(Place::Folder(..)) | None => {}
                    Some(at) => {
                        let name = match at {
                            Place::Doc { ext, .. } if !title.to_lowercase().ends_with(&format!(".{ext}")) => format!("{title}.{ext}"),
                            _ => title,
                        };
                        out.files.push(Entry { link: at.link(), name, path: path.clone(), ..Default::default() });
                    }
                }
            }
        }
    }
    out.files.sort_by(|a, b| (&a.path, &a.name).cmp(&(&b.path, &b.name)));
    Ok(out)
}

/// What's in a shared folder, and in those inside it.
#[derive(Default)]
pub struct Listing {
    pub name: String,
    pub files: Vec<Entry>,
    /// Folders that couldn't be opened.
    pub missing: usize,
}

fn page(s: &Session, id: &str, key: Option<&str>, p: Patience) -> Result<String, Trouble> {
    let link = format!("https://drive.google.com/embeddedfolderview?id={id}{}", key.map(|k| format!("&resourcekey={k}")).unwrap_or_default());
    let mut tries = 0;
    loop {
        match s.page(&link, 32 << 20, p) {
            Ok((200, at, html)) if at.url.host != "accounts.google.com" && html.contains("flip-") => return Ok(html),
            Ok((200 | 401 | 403, ..)) => return Err(Trouble::Login),
            Ok((404, ..)) => return Err(Trouble::Final("There's no such folder on Google Drive".into())),
            Err(Trouble::Cancelled) => return Err(Trouble::Cancelled),
            _ if tries < 3 => tries += 1,
            Err(t) => return Err(t),
            Ok(_) => return Err(Trouble::Passing("Google Drive asks to slow down".into(), None)),
        }
        std::thread::sleep(Duration::from_millis(600 << tries));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_kind_of_link() {
        let f = "0B7EVK8r0v71pZjFTYXZWM3FlRnM";
        for l in ["https://drive.google.com/file/d/ID/view?usp=sharing", "https://drive.google.com/open?id=ID", "https://drive.google.com/uc?export=download&id=ID", "https://docs.google.com/uc?id=ID", "https://drive.google.com/file/u/1/d/ID/edit", "https://drive.usercontent.google.com/download?id=ID&export=download"] {
            assert_eq!(place(&l.replace("ID", f)), Some(Place::File(f.into(), None)), "{l}");
        }
        for l in ["https://drive.google.com/drive/folders/ID?usp=drive_link", "https://drive.google.com/drive/u/0/folders/ID", "https://drive.google.com/folderview?id=ID", "https://drive.google.com/embeddedfolderview?id=ID#list"] {
            assert_eq!(place(&l.replace("ID", f)), Some(Place::Folder(f.into(), None)), "{l}");
        }
        assert_eq!(place("https://docs.google.com/spreadsheets/d/1AbCdEfGhIjKl/edit#gid=0").unwrap().source(), "https://docs.google.com/spreadsheets/d/1AbCdEfGhIjKl/export?format=xlsx");
        let k = place("https://drive.google.com/file/d/1AbCdEfGhIjKl/view?resourcekey=0-x").unwrap();
        assert_eq!(place(&k.link()), Some(k));
        for l in ["https://docs.google.com/forms/d/1AbCdEfGhIjKl/viewform", "https://drive.google.com/drive/my-drive", "https://example.com/file/d/1AbCdEfGhIjKl"] {
            assert_eq!(place(l), None, "{l}");
        }
    }

    #[test]
    fn gets_past_googles_own_pages() {
        let page = r#"<form id="download-form" action="https://drive.usercontent.google.com/download" method="get"><input type="submit" id="uc-download-link" value="Download anyway"/><input type="hidden" name="id" value="0B7"><input type="hidden" name="confirm" value="t"><input type="hidden" name="uuid" value="7d&amp;5"></form>"#;
        assert_eq!(understand(200, page).unwrap(), "https://drive.usercontent.google.com/download?id=0B7&confirm=t&uuid=7d%265");
        assert!(form(&page.replace("drive.usercontent.google.com", "evil.com")).is_none());
        assert!(matches!(understand(200, "<title>Google Drive - Quota exceeded</title>"), Err(Trouble::Passing(_, Some(_)))));
        assert!(matches!(understand(200, "Sorry, the owner hasn't given you permission to download this file."), Err(Trouble::Final(_))));
        assert!(matches!(understand(404, ""), Err(Trouble::Stale(_))));
        assert_eq!(understand(403, "You need access"), Err(Trouble::Login));
    }

    #[test]
    fn reads_a_folder() {
        let e = |name: &str, href: &str| format!(r#"<div class="flip-entry" id="entry-1"><a href="{href}" target="_blank"><div class="flip-entry-visual"></div><div class="flip-entry-title">{name}</div></a></div>"#);
        let (t, all) = contents(&format!("<title>My &amp; yours</title>{}{}", e("a &quot;b&quot; &#39;c&#39;.pdf", "https://drive.google.com/file/d/1AbCdEfGhIjKl/view?usp=drive_web"), e("Sub", "https://drive.google.com/drive/folders/1AbCdEfGhIjKm")));
        assert_eq!(t.as_deref(), Some("My & yours"));
        assert_eq!(all[0].0, "a \"b\" 'c'.pdf");
        assert_eq!(all.len(), 2);
        assert_eq!(plain("a & b &nope; &#x41;"), "a & b &nope; A");
    }
}
