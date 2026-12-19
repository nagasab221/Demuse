//! MEGA's JSON API: listing what a link holds and asking for download URLs.
//!
//! These calls always go over the user's own connection. They don't count
//! towards MEGA's transfer limit, and no key is ever part of them.

use super::crypto::{b64, decrypt_attrs, decrypt_cbc, decrypt_name, to_b64, unwrap_key, Attrs, FileKey};
use super::link::Link;
use crate::net::{self, NetError, Patience, Url};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

pub const API: &str = "https://g.api.mega.co.nz";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ApiError {
    Cancelled,
    /// Worth trying again later: no connection, MEGA busy.
    Temporary(String),
    /// Trying again won't help: deleted, blocked, wrong key.
    Permanent(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ApiError::Cancelled => write!(f, "Cancelled"),
            ApiError::Temporary(s) | ApiError::Permanent(s) => write!(f, "{s}"),
        }
    }
}

fn explain(code: i64) -> ApiError {
    use ApiError::*;
    match code {
        -3 | -4 | -6 | -18 => Temporary("MEGA is busy".into()),
        -2 | -14 => Permanent("The link or its key is wrong".into()),
        -9 => Permanent("This no longer exists on MEGA".into()),
        -11 => Permanent("MEGA denied access to this link".into()),
        -16 => Permanent("MEGA has blocked this link".into()),
        -17 | -24 => Temporary("MEGA's transfer limit is reached".into()),
        c => Permanent(format!("MEGA refused this (error {c})")),
    }
}

/// One file inside a link.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RemoteFile {
    pub handle: String,
    /// The folder link it belongs to; `None` for a single-file link.
    pub folder: Option<String>,
    pub name: String,
    /// Folders between the link's root and the file.
    pub path: Vec<String>,
    pub size: u64,
    pub key: FileKey,
    /// MEGA's fingerprint of the contents, when the uploader's app set one.
    pub print: Option<[u8; 16]>,
    /// Where its thumbnail is: the server's number and the thumbnail's id.
    pub thumb: Option<(u32, [u8; 8])>,
    /// When it was last changed, or uploaded if that isn't known, in Unix
    /// time; 0 if neither is.
    pub time: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Listing {
    /// The folder's name, or the file's for a single-file link.
    pub title: String,
    pub is_folder: bool,
    pub files: Vec<RemoteFile>,
}

#[derive(Clone, Debug)]
pub struct Api {
    base: String,
}

impl Default for Api {
    fn default() -> Self {
        Api::at(API)
    }
}

impl Api {
    /// `base` is only ever something else in tests.
    pub fn at(base: &str) -> Api {
        Api { base: base.trim_end_matches('/').into() }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn call(&self, folder: Option<&str>, cmd: Value, limit: usize, cancel: &AtomicBool) -> Result<Value, ApiError> {
        static ID: AtomicU32 = AtomicU32::new(1);
        let mut url = format!("{}/cs?id={}", self.base, ID.fetch_add(1, Ordering::Relaxed));
        if let Some(f) = folder {
            url += &format!("&n={f}");
        }
        let url = Url::parse(&url).ok_or_else(|| ApiError::Permanent("bad API address".into()))?;
        let body = json!([cmd]).to_string();
        let p = Patience { cancel, connect: Duration::from_secs(8), stall: Duration::from_secs(25) };
        let mut last = ApiError::Temporary("MEGA is busy".into());
        for attempt in 0..4u32 {
            if attempt > 0 {
                // 0.5, 1, 2 s, in slices so cancelling stays quick.
                for _ in 0..(5 << (attempt - 1)) {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ApiError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let (head, data) = match net::fetch("POST", &url, Some(body.as_bytes()), limit, p) {
                Ok(x) => x,
                Err(NetError::Cancelled) => return Err(ApiError::Cancelled),
                Err(e) => {
                    last = ApiError::Temporary(format!("Can't reach MEGA ({e})"));
                    continue;
                }
            };
            if head.status != 200 {
                last = ApiError::Temporary(format!("MEGA answered with error {}", head.status));
                continue;
            }
            let v: Value = serde_json::from_slice(&data)
                .map_err(|_| ApiError::Temporary("MEGA sent an unreadable answer".into()))?;
            // Errors come as -9, [-9] or [{"e":-9}].
            let v = match v {
                Value::Array(mut a) if !a.is_empty() => a.swap_remove(0),
                v => v,
            };
            let code = v.as_i64().or_else(|| v.get("e").and_then(Value::as_i64)).filter(|c| *c < 0);
            match code.map(explain) {
                None => return Ok(v),
                Some(ApiError::Temporary(e)) => last = ApiError::Temporary(e),
                Some(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// What a link holds.
    pub fn list(&self, link: &Link, cancel: &AtomicBool) -> Result<Listing, ApiError> {
        match link {
            Link::File { handle, key } => {
                let key = FileKey::from_bytes(key).expect("32-byte key");
                let v = self.call(None, json!({"a": "g", "p": handle, "ssl": 2}), 1 << 20, cancel)?;
                let attrs = v["at"].as_str().and_then(b64).and_then(|a| decrypt_attrs(&a, &key.aes));
                let (Some(size), Some(Attrs { name, print, time })) = (v["s"].as_u64(), attrs) else { return Err(explain(-14)) };
                let f = RemoteFile { handle: handle.clone(), folder: None, name: name.clone(), path: vec![], size, key, print, thumb: None, time: time.unwrap_or(0) };
                Ok(Listing { title: name, is_folder: false, files: vec![f] })
            }
            Link::Folder { handle, key, sub } => {
                let v = self.call(Some(handle), json!({"a": "f", "c": 1, "r": 1, "ca": 1}), 256 << 20, cancel)?;
                let nodes = v["f"].as_array().ok_or_else(|| explain(-9))?;
                build_listing(nodes, handle, key, sub.as_deref())
            }
        }
    }

    /// The dates of files in a folder link, found by their handles and keys.
    pub fn dates(&self, folder: &str, files: &HashMap<String, FileKey>, cancel: &AtomicBool) -> Result<HashMap<String, u64>, ApiError> {
        let v = self.call(Some(folder), json!({"a": "f", "c": 1, "r": 1, "ca": 1}), 256 << 20, cancel)?;
        Ok(v["f"].as_array().into_iter().flatten().filter_map(|n| {
            let h = n["h"].as_str()?;
            let attrs = n["a"].as_str().and_then(b64).zip(files.get(h)).and_then(|(a, k)| decrypt_attrs(&a, &k.aes));
            files.contains_key(h).then_some(())?;
            Some((h.to_string(), attrs.and_then(|a| a.time).or(n["ts"].as_u64())?))
        }).collect())
    }

    /// A fresh download URL; it works from any IP address for a few hours.
    pub fn download_url(&self, handle: &str, folder: Option<&str>, cancel: &AtomicBool) -> Result<String, ApiError> {
        let cmd = match folder {
            Some(_) => json!({"a": "g", "g": 1, "n": handle, "ssl": 2}),
            None => json!({"a": "g", "g": 1, "p": handle, "ssl": 2}),
        };
        let v = self.call(folder, cmd, 1 << 20, cancel)?;
        match v["g"].as_str() {
            Some(u) => Ok(u.to_string()),
            None => Err(ApiError::Temporary("MEGA gave no download address".into())),
        }
    }

    /// Hashes of the thumbnails of `files`, which must share a server and a
    /// folder link. They come over plain HTTP, as some thumbnail servers only
    /// know outdated TLS; they're encrypted with the files' keys all the same.
    pub fn thumbs(&self, files: &[&RemoteFile], cancel: &AtomicBool) -> Result<Vec<Option<u64>>, ApiError> {
        let ids: Vec<[u8; 8]> = files.iter().filter_map(|f| Some(f.thumb?.1)).collect();
        let Some(first) = ids.first() else { return Ok(vec![None; files.len()]) };
        let v = self.call(files[0].folder.as_deref(), json!({"a": "ufa", "fah": to_b64(first), "ssl": 0, "r": 1}), 1 << 20, cancel)?;
        let data = self.grab("POST", v["p"].as_str().unwrap_or(""), Some(&ids.concat()), 16 << 20, cancel)?;
        // Each comes as its id, its length and its encrypted bytes.
        let (mut found, mut rest) = (HashMap::new(), &data[..]);
        while let Some((head, more)) = rest.split_at_checked(12) {
            let len = u32::from_le_bytes(head[8..].try_into().expect("4 bytes")) as usize;
            let Some((pic, more)) = more.split_at_checked(len) else { break };
            found.insert(&head[..8], pic);
            rest = more;
        }
        Ok(files.iter().map(|f| {
            let pic = found.get(&f.thumb?.1[..]).filter(|p| !p.is_empty())?;
            Some(hash(&decrypt_cbc(pic, &f.key.aes)))
        }).collect())
    }

    /// A hash of 16 KB from the middle of a file, or of all of a small one.
    /// `None` when the slice is blank, which says nothing about the rest.
    pub fn slice(&self, f: &RemoteFile, cancel: &AtomicBool) -> Result<Option<u64>, ApiError> {
        const LEN: u64 = 16 * 1024;
        let from = if f.size <= LEN { 0 } else { (f.size - LEN) / 2 / 16 * 16 };
        let len = LEN.min(f.size - from);
        let url = self.download_url(&f.handle, f.folder.as_deref(), cancel)?;
        let mut data = self.grab("GET", &format!("{url}/{from}-{}", from + len - 1), None, LEN as usize, cancel)?;
        if data.len() as u64 != len {
            return Err(ApiError::Temporary("MEGA sent too little".into()));
        }
        f.key.apply(from, &mut data);
        Ok((f.size <= LEN || data.iter().any(|b| *b != data[0])).then(|| hash(&data)))
    }

    fn grab(&self, method: &str, url: &str, body: Option<&[u8]>, limit: usize, cancel: &AtomicBool) -> Result<Vec<u8>, ApiError> {
        let url = Url::parse(url).ok_or_else(|| ApiError::Temporary("MEGA gave no address".into()))?;
        let p = Patience { cancel, connect: Duration::from_secs(6), stall: Duration::from_secs(10) };
        match net::fetch(method, &url, body, limit, p) {
            Ok((head, data)) if head.status == 200 => Ok(data),
            Ok((head, _)) => Err(ApiError::Temporary(format!("MEGA answered with error {}", head.status))),
            Err(NetError::Cancelled) => Err(ApiError::Cancelled),
            Err(e) => Err(ApiError::Temporary(format!("Can't reach MEGA ({e})"))),
        }
    }
}

fn hash(data: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    data.hash(&mut h);
    h.finish()
}

/// Finds the thumbnail in a node's attributes: "881:0*id/881:1*id", where 0
/// is the thumbnail and 1 the larger preview.
fn thumb_at(fa: &str) -> Option<(u32, [u8; 8])> {
    fa.split('/').find_map(|a| {
        let (server, rest) = a.split_once(':')?;
        Some((server.parse().ok()?, b64(rest.strip_prefix("0*")?)?.try_into().ok()?))
    })
}

fn node_key(k: &str, folder_key: &[u8; 16], root: &str) -> Option<Vec<u8>> {
    // "owner:key/owner:key"; the one for this share is listed under its root.
    let pairs = || k.split('/').filter_map(|p| p.split_once(':'));
    let (_, key) = pairs().find(|(o, _)| *o == root).or_else(|| pairs().next())?;
    Some(unwrap_key(&b64(key)?, folder_key))
}

fn build_listing(nodes: &[Value], share: &str, key: &[u8; 16], sub: Option<&str>) -> Result<Listing, ApiError> {
    // The share's root is the first node; its own handle differs from the link's.
    let root = nodes.first().and_then(|n| n["h"].as_str()).ok_or_else(|| explain(-9))?.to_string();
    let mut folders: HashMap<&str, (String, &str)> = HashMap::new();
    for n in nodes.iter().filter(|n| n["t"] == 1) {
        let (Some(h), Some(parent)) = (n["h"].as_str(), n["p"].as_str()) else { continue };
        let name = node_key(n["k"].as_str().unwrap_or(""), key, &root)
            .and_then(|k| <[u8; 16]>::try_from(k).ok())
            .and_then(|k| decrypt_name(&b64(n["a"].as_str()?)?, &k));
        folders.insert(h, (name.unwrap_or_else(|| "Unnamed folder".into()), parent));
    }
    let top = match sub {
        Some(s) if folders.contains_key(s) => s,
        _ => root.as_str(),
    };
    let one_file = sub.filter(|s| !folders.contains_key(s));
    let title = folders.get(top).map(|f| f.0.clone()).unwrap_or_else(|| "MEGA folder".into());

    let (mut files, mut unreadable) = (Vec::new(), 0);
    'node: for n in nodes.iter().filter(|n| n["t"] == 0) {
        let (Some(h), Some(size)) = (n["h"].as_str(), n["s"].as_u64()) else { continue };
        if one_file.is_some_and(|f| f != h) {
            continue;
        }
        let mut path = Vec::new();
        let mut at = n["p"].as_str().unwrap_or("");
        while at != top {
            let Some((name, parent)) = folders.get(at) else {
                continue 'node; // outside the chosen subfolder
            };
            path.push(name.clone());
            at = parent;
            if path.len() > 64 {
                continue 'node;
            }
        }
        path.reverse();
        let fk = node_key(n["k"].as_str().unwrap_or(""), key, &root).and_then(|k| FileKey::from_bytes(&k));
        let named = fk.and_then(|k| Some((k, decrypt_attrs(&b64(n["a"].as_str()?)?, &k.aes)?)));
        let Some((key, Attrs { name, print, time })) = named else {
            unreadable += 1;
            continue;
        };
        files.push(RemoteFile { handle: h.into(), folder: Some(share.into()), name, path, size, key, print, thumb: n["fa"].as_str().and_then(thumb_at), time: time.or(n["ts"].as_u64()).unwrap_or(0) });
    }
    if files.is_empty() {
        return Err(if unreadable > 0 { explain(-14) } else { ApiError::Permanent("This folder is empty".into()) });
    }
    files.sort_by(|a, b| (&a.path, &a.name).cmp(&(&b.path, &b.name)));
    Ok(Listing { title, is_folder: true, files })
}
