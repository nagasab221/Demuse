//! Looks into a ZIP that's still on its server, and takes out single files.
//! Its table of contents is at the end, and every file in it is packed on its
//! own, so that little more than what's wanted has to be downloaded.

use super::get::Source;
use super::{http, Trouble};
use crate::net::Patience;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The largest table of contents that's read, and the most files in it.
const LARGEST: u64 = 64 << 20;
const MOST: usize = 200_000;

/// One file in a ZIP.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Member {
    /// With the folders it's in, `/` in between.
    pub path: String,
    pub size: u64,
    /// How much of the ZIP it takes, and where that begins.
    pub packed: u64,
    pub at: u64,
    pub method: u16,
    pub crc: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Contents {
    pub files: Vec<Member>,
    /// Files that need a password, or are packed in an unusual way.
    pub closed: usize,
}

/// Whether a file is likely to be a ZIP, by its name.
pub fn is_zip(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| ["zip", "cbz", "apk", "xapk", "jar", "ipa"].iter().any(|z| e.eq_ignore_ascii_case(z)))
}

fn odd() -> Trouble {
    Trouble::Final("Its table of contents can't be read".into())
}

fn n16(b: &[u8], at: usize) -> Option<u64> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as u64)
}

fn n32(b: &[u8], at: usize) -> Option<u64> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as u64)
}

fn n64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Reads a piece of the file at a link.
fn piece(src: &Source, conn: &mut Option<crate::net::Conn>, from: u64, len: u64, p: Patience) -> Result<Vec<u8>, Trouble> {
    let mut out = vec![0; len as usize];
    if len == 0 {
        return Ok(out);
    }
    let head = src.ask(conn, from, from + len - 1, p).map_err(http::unreachable)?;
    if head.status != 206 || http::content_range(&head).is_none_or(|r| r.0 != src.from + from) {
        *conn = None;
        return Err(if matches!(head.status, 429 | 500..=599) { Trouble::Passing("The site asks to slow down".into(), http::retry_after(&head)) } else { Trouble::Final("The site only hands out the whole ZIP".into()) });
    }
    let mut n = 0;
    while n < out.len() {
        match conn.as_mut().expect("open").read_on(&head, &mut out[n..], p).map_err(http::unreachable)? {
            0 => return Err(Trouble::Passing("The site stopped before the end".into(), None)),
            k => n += k,
        }
    }
    Ok(out)
}

/// What's in the ZIP at a link.
pub fn list(src: &Source, p: Patience) -> Result<Contents, Trouble> {
    let size = src.size.filter(|_| src.ranges).ok_or(Trouble::Final("The site only hands out the whole ZIP".into()))?;
    let mut conn = None;
    let tail_at = size.saturating_sub(65_557 + 20);
    let tail = piece(src, &mut conn, tail_at, size - tail_at, p)?;
    // The last thing in it says where the table is; a comment may follow.
    let end = (0..tail.len().saturating_sub(21)).rev().find(|i| tail[*i..].starts_with(b"PK\x05\x06") && n16(&tail, i + 20).is_some_and(|c| i + 22 + c as usize <= tail.len())).ok_or(Trouble::Final("This isn't a whole ZIP".into()))?;
    let get = |r: Option<u64>| r.ok_or_else(odd);
    let (mut disk, mut count, mut long, mut from) = (get(n16(&tail, end + 4))?, get(n16(&tail, end + 10))?, get(n32(&tail, end + 12))?, get(n32(&tail, end + 16))?);
    let mut behind = tail_at + end as u64;
    if end >= 20 && tail[end - 20..].starts_with(b"PK\x06\x07") {
        // Too large for the old fields.
        let at = get(n64(&tail, end - 12))?;
        let big = piece(src, &mut conn, at.min(size.saturating_sub(56)), 56, p)?;
        if !big.starts_with(b"PK\x06\x06") {
            return Err(odd());
        }
        (disk, count, long, from) = (get(n32(&big, 16))?, get(n64(&big, 32))?, get(n64(&big, 40))?, get(n64(&big, 48))?);
        behind = at;
    }
    if disk != 0 && disk != 0xffff {
        return Err(Trouble::Final("It's only one part of a ZIP that was split".into()));
    }
    if long > LARGEST || count > MOST as u64 {
        return Err(Trouble::Final("There are too many files in it to choose from".into()));
    }
    // Something may be in front, such as the program that unpacks it.
    let start = behind.checked_sub(long).ok_or_else(odd)?;
    let shift = start.checked_sub(from).ok_or_else(odd)?;
    let table = piece(src, &mut conn, start, long, p)?;
    conn.into_iter().for_each(http::keep);
    read(&table, shift, start).ok_or_else(odd)
}

/// Reads the table. `shift` is how much is in front of the ZIP, and `end`
/// where the files are over.
fn read(b: &[u8], shift: u64, end: u64) -> Option<Contents> {
    let (mut out, mut i) = (Contents::default(), 0);
    while b.get(i..i + 4) == Some(b"PK\x01\x02") {
        let (flags, method, crc) = (n16(b, i + 8)?, n16(b, i + 10)?, n32(b, i + 16)?);
        let (mut packed, mut size) = (n32(b, i + 20)?, n32(b, i + 24)?);
        let (name, extra, note) = (n16(b, i + 28)? as usize, n16(b, i + 30)? as usize, n16(b, i + 32)? as usize);
        let (by, mode, mut at) = (n16(b, i + 4)? >> 8, n32(b, i + 38)? >> 16, n32(b, i + 42)?);
        let raw = b.get(i + 46..i + 46 + name)?;
        let more = b.get(i + 46 + name..i + 46 + name + extra)?;
        i += 46 + name + extra + note;
        let mut path = None;
        let mut j = 0;
        while let (Some(id), Some(len)) = (n16(more, j), n16(more, j + 2)) {
            let field = more.get(j + 4..j + 4 + len as usize).unwrap_or(&[]);
            if id == 1 {
                let mut k = 0;
                for x in [&mut size, &mut packed, &mut at] {
                    if *x == 0xffff_ffff {
                        *x = n64(field, k)?;
                        k += 8;
                    }
                }
            } else if id == 0x7075 && field.len() > 5 {
                path = std::str::from_utf8(&field[5..]).ok().map(String::from);
            }
            j += 4 + len as usize;
        }
        let path = path.unwrap_or_else(|| match std::str::from_utf8(raw) {
            Ok(s) => s.into(),
            Err(_) if flags & 0x800 != 0 => String::from_utf8_lossy(raw).into_owned(),
            Err(_) => raw.iter().map(|c| old(*c)).collect(),
        });
        let folder = path.ends_with(['/', '\\']);
        let path = path.split(['/', '\\']).filter(|c| !c.is_empty() && *c != "." && *c != "..").collect::<Vec<_>>().join("/");
        let link = by == 3 && mode & 0o170000 == 0o120000;
        if folder || path.is_empty() || link {
            continue;
        }
        at = at.checked_add(shift)?;
        let fits = at.checked_add(packed).is_some_and(|e| e <= end);
        if flags & 1 != 0 || !matches!(method, 0 | 8) || method == 0 && packed != size || !fits {
            out.closed += 1;
            continue;
        }
        out.files.push(Member { path, size, packed, at, method: method as u16, crc: crc as u32 });
    }
    Some(out)
}

/// A letter as DOS had it.
fn old(c: u8) -> char {
    const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
    if c < 128 { c as char } else { HIGH.chars().nth(c as usize - 128).unwrap_or('_') }
}

/// The same link, but only for what this file takes up.
pub fn only(src: &Source, m: &Member, p: Patience) -> Result<Source, Trouble> {
    let mut conn = None;
    let head = piece(src, &mut conn, m.at, 30, p)?;
    conn.into_iter().for_each(http::keep);
    let (Some(name), Some(extra), true) = (n16(&head, 26), n16(&head, 28), head.starts_with(b"PK\x03\x04") && n16(&head, 8) == Some(m.method as u64)) else {
        return Err(Trouble::Changed("The ZIP at this link is a different one now".into()));
    };
    Ok(Source { from: src.from + m.at + 30 + name + extra, whole: src.size, size: Some(m.packed), sum: None, ..src.clone() })
}

/// Unpacks what was downloaded of a file, and checks it. False if cancelled.
pub fn unpack(from: &Path, to: &Path, m: &Member, cancel: &AtomicBool) -> io::Result<Option<bool>> {
    let f = BufReader::with_capacity(1 << 17, File::open(from)?);
    let mut r: Box<dyn Read> = if m.method == 0 { Box::new(f) } else { Box::new(flate2::bufread::DeflateDecoder::new(f)) };
    let mut w = BufWriter::with_capacity(1 << 17, File::create(to)?);
    let (mut crc, mut n, mut buf) = (flate2::Crc::new(), 0u64, vec![0u8; 1 << 17]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let k = match r.read(&mut buf) {
            Ok(k) => k,
            Err(e) if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => return Ok(Some(false)),
            Err(e) => return Err(e),
        };
        if k == 0 {
            break;
        }
        n += k as u64;
        // More than it said would be a trap.
        if n > m.size {
            return Ok(Some(false));
        }
        crc.update(&buf[..k]);
        w.write_all(&buf[..k])?;
    }
    w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    Ok(Some(n == m.size && crc.sum() == m.crc))
}
