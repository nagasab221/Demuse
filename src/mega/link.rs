//! Reading MEGA links out of whatever was pasted.

use super::crypto::{b64, FileKey};

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Link {
    File { handle: String, key: [u8; 32] },
    /// `sub` narrows a folder link to one folder (or file) inside it.
    Folder { handle: String, key: [u8; 16], sub: Option<String> },
}

/// All the links in `text`, in order, without repeats.
pub fn find_all(text: &str) -> Vec<Link> {
    let mut out = Vec::new();
    for part in text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | ',')) {
        if let Some(l) = parse(part) {
            if !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

pub fn parse(s: &str) -> Option<Link> {
    let rest = ["mega.nz/", "mega.co.nz/", "mega.io/", "mega:"]
        .iter()
        .find_map(|d| s.find(d).map(|i| &s[i + d.len()..]))?;
    if let Some(r) = rest.strip_prefix("file/") {
        let (h, k) = r.split_once('#')?;
        return file(h, k);
    }
    if let Some(r) = rest.strip_prefix("folder/") {
        let (h, k) = r.split_once('#')?;
        // …#key/folder/sub or …#key/file/sub
        let mut it = k.split('/');
        let key = it.next()?;
        let sub = it.next().and(it.next());
        return folder(h, key, sub);
    }
    // The old style: #!handle!key and #F!handle!key[!sub]
    let r = rest.strip_prefix('#').unwrap_or(rest);
    if let Some(r) = r.strip_prefix("F!") {
        let mut it = r.split(['!', '?']);
        return folder(it.next()?, it.next()?, it.next());
    }
    let (h, k) = r.strip_prefix('!')?.split_once('!')?;
    file(h, k)
}

fn word(s: &str) -> &str {
    let n = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).unwrap_or(s.len());
    &s[..n]
}

fn file(h: &str, k: &str) -> Option<Link> {
    let key: [u8; 32] = b64(word(k))?.try_into().ok()?;
    FileKey::from_bytes(&key)?;
    (word(h).len() == 8).then(|| Link::File { handle: word(h).into(), key })
}

fn folder(h: &str, k: &str, sub: Option<&str>) -> Option<Link> {
    let key: [u8; 16] = b64(word(k))?.try_into().ok()?;
    let sub = sub.map(word).filter(|s| s.len() == 8).map(String::from);
    (word(h).len() == 8).then(|| Link::Folder { handle: word(h).into(), key, sub })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mega::crypto::to_b64;

    #[test]
    fn every_style() {
        let (fk, dk) = (to_b64(&[7; 32]), to_b64(&[5; 16]));
        let f = Link::File { handle: "AbCd1234".into(), key: [7; 32] };
        let d = |s: Option<&str>| Link::Folder { handle: "AbCd1234".into(), key: [5; 16], sub: s.map(Into::into) };
        assert_eq!(parse(&format!("https://mega.nz/file/AbCd1234#{fk}")), Some(f.clone()));
        assert_eq!(parse(&format!("https://mega.nz/#!AbCd1234!{fk}")), Some(f.clone()));
        assert_eq!(parse(&format!("https://mega.nz/folder/AbCd1234#{dk}")), Some(d(None)));
        assert_eq!(parse(&format!("mega.nz/folder/AbCd1234#{dk}/folder/subfoldr")), Some(d(Some("subfoldr"))));
        assert_eq!(parse(&format!("https://mega.co.nz/#F!AbCd1234!{dk}!subfoldr")), Some(d(Some("subfoldr"))));
        assert_eq!(parse("https://mega.nz/folder/AbCd1234"), None);
        assert_eq!(parse("https://example.com/file/AbCd1234#x"), None);
        let text = format!("one https://mega.nz/file/AbCd1234#{fk}\nagain https://mega.nz/file/AbCd1234#{fk} <https://mega.nz/folder/AbCd1234#{dk}>");
        assert_eq!(find_all(&text), vec![f, d(None)]);
    }
}
