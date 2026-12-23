//! The way to libtorrent: see native/torrent.cpp. Everything goes through one
//! call, with bencoded dictionaries both ways.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::raw::c_char;

extern "C" {
    fn demuse_torrent_open(conf: *const c_char, n: usize, state: *const c_char, m: usize) -> *mut c_void;
    fn demuse_torrent_call(s: *mut c_void, data: *const c_char, n: usize, len: *mut usize) -> *mut c_char;
    fn demuse_torrent_free(p: *mut c_char);
    fn demuse_torrent_close(s: *mut c_void);
}

/// A bencoded value.
#[derive(Clone, PartialEq, Debug)]
pub enum Value {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Dict(Dict),
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Dict(BTreeMap<Vec<u8>, Value>);

impl From<i64> for Value {
    fn from(n: i64) -> Value {
        Value::Int(n)
    }
}
impl From<u64> for Value {
    fn from(n: u64) -> Value {
        Value::Int(n as i64)
    }
}
impl From<usize> for Value {
    fn from(n: usize) -> Value {
        Value::Int(n as i64)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Int(b as i64)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::Bytes(s.into())
    }
}
impl From<Vec<u8>> for Value {
    fn from(b: Vec<u8>) -> Value {
        Value::Bytes(b)
    }
}
impl From<Vec<Value>> for Value {
    fn from(l: Vec<Value>) -> Value {
        Value::List(l)
    }
}
impl From<Dict> for Value {
    fn from(d: Dict) -> Value {
        Value::Dict(d)
    }
}

impl Dict {
    pub fn with(mut self, k: &str, v: impl Into<Value>) -> Dict {
        self.0.insert(k.into(), v.into());
        self
    }

    pub fn get(&self, k: &str) -> Option<&Value> {
        self.0.get(k.as_bytes())
    }

    pub fn num(&self, k: &str) -> i64 {
        if let Some(Value::Int(n)) = self.get(k) { *n } else { 0 }
    }

    /// A count of bytes or other things.
    pub fn many(&self, k: &str) -> u64 {
        self.num(k).max(0) as u64
    }

    pub fn on(&self, k: &str) -> bool {
        self.num(k) != 0
    }

    pub fn bytes(&self, k: &str) -> Option<&[u8]> {
        if let Some(Value::Bytes(b)) = self.get(k) { Some(b) } else { None }
    }

    pub fn text(&self, k: &str) -> String {
        self.bytes(k).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default()
    }

    pub fn list(&self, k: &str) -> &[Value] {
        if let Some(Value::List(l)) = self.get(k) { l } else { &[] }
    }

    pub fn dicts(&self, k: &str) -> impl Iterator<Item = &Dict> {
        self.list(k).iter().filter_map(|v| if let Value::Dict(d) = v { Some(d) } else { None })
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Everything in `new`, and what else is in here.
    pub fn over(mut self, new: &Dict) -> Dict {
        self.0.extend(new.0.iter().map(|(k, v)| (k.clone(), v.clone())));
        self
    }

    /// What isn't the same in `old`.
    pub fn but(&self, old: &Dict) -> Dict {
        Dict(self.0.iter().filter(|(k, v)| old.0.get(*k) != Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![];
        write_dict(self, &mut out);
        out
    }

    pub fn decode(data: &[u8]) -> Option<Dict> {
        let mut at = 0;
        match read(data, &mut at, 0)? {
            Value::Dict(d) => Some(d),
            _ => None,
        }
    }
}

fn write_bytes(b: &[u8], out: &mut Vec<u8>) {
    out.extend(format!("{}:", b.len()).bytes());
    out.extend(b);
}

fn write_dict(d: &Dict, out: &mut Vec<u8>) {
    out.push(b'd');
    for (k, v) in &d.0 {
        write_bytes(k, out);
        write(v, out);
    }
    out.push(b'e');
}

fn write(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Int(n) => out.extend(format!("i{n}e").bytes()),
        Value::Bytes(b) => write_bytes(b, out),
        Value::List(l) => {
            out.push(b'l');
            l.iter().for_each(|v| write(v, out));
            out.push(b'e');
        }
        Value::Dict(d) => write_dict(d, out),
    }
}

fn read(data: &[u8], at: &mut usize, deep: usize) -> Option<Value> {
    if deep > 60 {
        return None;
    }
    let until = |at: &mut usize, end: u8| {
        let n = data.get(*at..)?.iter().take(21).position(|c| *c == end)?;
        let s = std::str::from_utf8(&data[*at..*at + n]).ok()?;
        *at += n + 1;
        Some(s)
    };
    match *data.get(*at)? {
        b'i' => {
            *at += 1;
            until(at, b'e')?.parse().ok().map(Value::Int)
        }
        b'l' => {
            *at += 1;
            let mut l = vec![];
            while *data.get(*at)? != b'e' {
                l.push(read(data, at, deep + 1)?);
            }
            *at += 1;
            Some(Value::List(l))
        }
        b'd' => {
            *at += 1;
            let mut d = Dict::default();
            while *data.get(*at)? != b'e' {
                let Value::Bytes(k) = read(data, at, deep + 1)? else { return None };
                let v = read(data, at, deep + 1)?;
                d.0.insert(k, v);
            }
            *at += 1;
            Some(Value::Dict(d))
        }
        b'0'..=b'9' => {
            let n: usize = until(at, b':')?.parse().ok()?;
            let b = data.get(*at..at.checked_add(n)?)?.to_vec();
            *at += n;
            Some(Value::Bytes(b))
        }
        _ => None,
    }
}

/// Asks libtorrent something.
fn ask(s: *mut c_void, what: &str, more: Dict) -> Result<Dict, String> {
    let q = more.with("do", what).encode();
    let mut len = 0;
    // The request is only read, and the answer is ours until it's freed.
    let p = unsafe { demuse_torrent_call(s, q.as_ptr().cast(), q.len(), &mut len) };
    if p.is_null() {
        return Err("The torrent engine is out of memory".into());
    }
    let d = Dict::decode(unsafe { std::slice::from_raw_parts(p.cast(), len) });
    unsafe { demuse_torrent_free(p) };
    let d = d.ok_or("The torrent engine said something odd")?;
    if d.get("failed").is_some() { Err(d.text("failed")) } else { Ok(d) }
}

/// Asks something that needs no session.
pub fn plain(what: &str, more: Dict) -> Result<Dict, String> {
    ask(std::ptr::null_mut(), what, more)
}

/// A running session. libtorrent does its work on threads of its own, and
/// takes calls from any.
pub struct Session(*mut c_void);

unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    pub fn open(settings: &Dict, state: &[u8]) -> Option<Session> {
        let c = settings.encode();
        let p = unsafe { demuse_torrent_open(c.as_ptr().cast(), c.len(), state.as_ptr().cast(), state.len()) };
        (!p.is_null()).then_some(Session(p))
    }

    pub fn ask(&self, what: &str, more: Dict) -> Result<Dict, String> {
        ask(self.0, what, more)
    }

    /// Tells something about one torrent.
    pub fn tell(&self, what: &str, id: u64) -> Result<Dict, String> {
        self.ask(what, Dict::default().with("id", id))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { demuse_torrent_close(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionaries_survive_the_trip() {
        let d = Dict::default().with("a", 5u64).with("bytes", vec![0u8, 255, b'e']).with("l", vec![Value::from("x"), Value::from(-3i64)]).with("d", Dict::default().with("in", true));
        assert_eq!(Dict::decode(&d.encode()), Some(d.clone()));
        assert_eq!((d.num("a"), d.on("nothing"), d.text("nothing")), (5, false, String::new()));
        for bad in ["", "d", "d1:a", "i5", "l", "d1:ai5e", "5:abc", "d99999999999999999999:ae", "di1ei2ee"] {
            assert_eq!(Dict::decode(bad.as_bytes()), None, "{bad}");
        }
        assert_eq!(Dict::decode(&b"l".repeat(100_000)), None, "deep nesting");
    }

    #[test]
    fn the_engine_answers() {
        assert!(plain("magnet", Dict::default().with("link", "magnet:?xt=nothing")).is_err());
        let m = plain("magnet", Dict::default().with("link", "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=udp%3A%2F%2Ft.example%3A1")).unwrap();
        assert_eq!((m.text("name"), m.text("v1"), m.list("trackers").len()), ("Sintel".into(), "08ada5a7a6183aae1e09d831df6748d566095a10".into(), 1));
        assert!(plain("status", Dict::default()).is_err(), "nothing runs");
    }
}
