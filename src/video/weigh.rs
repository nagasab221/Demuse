//! How large a recording will be. Streams come in hundreds of pieces, and
//! nobody says beforehand how large they are together. Going by those that are
//! there already is far off at first: many streams open with a still picture
//! that takes up less than half of what follows. So the pieces are asked
//! for their sizes: first some from all over the recording, which is right to
//! a few percent within moments, and then all the others.

use crate::net::{Conn, Patience, Url};
use crate::web::http::Address;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// How many are asked at first, and how many at a time.
const SOME: usize = 32;
const AT_ONCE: usize = 6;

/// What a playlist says about its pieces.
#[derive(Debug, PartialEq)]
struct Pieces {
    /// Where each is, and how many seconds it lasts.
    all: Vec<(Url, f64)>,
    /// What's known without asking.
    known: u64,
}

/// Reads a playlist; `None` if it's of a kind that can't be added up.
fn read(text: &str, at: &Address) -> Option<Pieces> {
    if !text.trim_start().starts_with("#EXTM3U") {
        return None;
    }
    let mut p = Pieces { all: vec![], known: 0 };
    let (mut secs, mut range, mut map) = (0.0, None, None);
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(v) = l.strip_prefix("#EXTINF:") {
            secs = v.split(',').next()?.trim().parse().ok()?;
        } else if let Some(v) = l.strip_prefix("#EXT-X-BYTERANGE:") {
            range = Some(v.split('@').next()?.trim().parse::<u64>().ok()?);
        } else if let Some(v) = l.strip_prefix("#EXT-X-MAP:") {
            // What an MP4 begins with is there once, however often it's named.
            let link = v.split("URI=\"").nth(1)?.split('"').next()?;
            if v.contains("BYTERANGE") {
                return None;
            }
            if map.as_deref() != Some(link) {
                p.all.push((at.join(link)?.url, 0.0));
                map = Some(link.to_string());
            }
        } else if l.starts_with("#EXT-X-STREAM-INF") || l.starts_with("#EXT-X-KEY") && !l.contains("METHOD=NONE") {
            return None;
        } else if !l.starts_with('#') {
            match range.take() {
                Some(n) => p.known += n,
                None => p.all.push((at.join(l)?.url, secs)),
            }
        }
    }
    (p.known > 0 || !p.all.is_empty()).then_some(p)
}

/// Asks how large the recording behind a playlist is. `tell` hears of it once
/// or twice, the second time with `true` for a size that's exact. Returns
/// whether it heard of any.
pub fn weigh(link: &str, over: &AtomicBool, tell: &(dyn Fn(u64, bool) + Sync)) -> bool {
    let p = Patience { cancel: over, connect: Duration::from_secs(10), stall: Duration::from_secs(20) };
    let found = Address::parse(link).and_then(|a| {
        let (h, b) = crate::net::get(&a.url, 32 << 20, p).ok()?;
        read(&String::from_utf8_lossy(&b), &a).filter(|_| h.status == 200)
    });
    let Some(Pieces { all, known }) = found else { return false };
    // Those from all over come first.
    let n = all.len();
    let mut order: Vec<usize> = (0..SOME.min(n)).map(|i| (2 * i + 1) * n / (2 * SOME.min(n))).collect();
    let first = order.len();
    let mut rest = vec![true; n];
    order.iter().for_each(|i| rest[*i] = false);
    order.extend((0..n).filter(|i| rest[*i]));

    let sizes = Mutex::new(vec![None::<u64>; n]);
    let (next, bad, told) = (AtomicUsize::new(0), AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        for _ in 0..AT_ONCE.min(n) {
            s.spawn(|| {
                let mut conn = None;
                while !over.load(Ordering::Relaxed) && !bad.load(Ordering::Relaxed) {
                    let Some(i) = order.get(next.fetch_add(1, Ordering::Relaxed)) else { return };
                    let Some(size) = ask(&mut conn, &all[*i].0, p) else {
                        bad.store(true, Ordering::Relaxed);
                        return;
                    };
                    let mut sizes = sizes.lock().unwrap_or_else(|p| p.into_inner());
                    sizes[*i] = Some(size);
                    if !told.load(Ordering::Relaxed) && first < n && order[..first].iter().all(|i| sizes[*i].is_some()) {
                        told.store(true, Ordering::Relaxed);
                        // Of the others, those there are by now are the first ones.
                        let spread = order[..first].iter().filter_map(|i| Some((all[*i].1, sizes[*i]?)));
                        tell(known + guess(&all, spread), false);
                    }
                }
            });
        }
    });
    let sizes = sizes.into_inner().unwrap_or_else(|p| p.into_inner());
    if let Some(sum) = sizes.iter().copied().sum::<Option<u64>>() {
        tell(known + sum, true);
        return true;
    }
    told.into_inner()
}

/// What all weigh, going by some of them: how long each lasts, and its size.
fn guess(all: &[(Url, f64)], some: impl Iterator<Item = (f64, u64)>) -> u64 {
    let (mut bytes, mut secs) = (0, 0.0);
    for (s, n) in some {
        bytes += n;
        secs += s;
    }
    let whole: f64 = all.iter().map(|p| p.1).sum();
    if secs > 0.0 { (bytes as f64 * whole / secs) as u64 } else { bytes }
}

/// The size of one piece, without fetching it.
fn ask(conn: &mut Option<Conn>, url: &Url, p: Patience) -> Option<u64> {
    for wait in [0, 1, 3] {
        for _ in 0..wait * 10 {
            if p.cancel.load(Ordering::Relaxed) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut c = match conn.take().filter(|c| c.fits(url) && c.current()) {
            Some(c) => c,
            None => match Conn::open_own(url, p) {
                Ok(c) => c,
                Err(_) => continue,
            },
        };
        if let Ok(h) = c.request("HEAD", &url.path, None, p) {
            if h.status == 200 {
                *conn = Some(c);
                return h.length;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_playlists() {
        let at = Address::parse("https://a.b/x/list.m3u8?k=1").unwrap();
        let r = |t: &str| read(&format!("#EXTM3U\n{t}"), &at);
        let p = r("#EXTINF:10.0,\n0.ts\n#EXT-X-DISCONTINUITY\n#EXTINF:2.5,x\nhttps://c.d/1.ts?q\n").unwrap();
        let all: Vec<_> = p.all.iter().map(|(u, s)| (u.host.as_str(), u.path.as_str(), *s)).collect();
        assert_eq!((all, p.known), (vec![("a.b", "/x/0.ts", 10.0), ("c.d", "/1.ts?q", 2.5)], 0));
        // The start of an MP4 counts, but only once.
        let p = r("#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\n1.mp4\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\n2.mp4").unwrap();
        assert_eq!(p.all.iter().map(|(u, _)| u.path.as_str()).collect::<Vec<_>>(), ["/x/init.mp4", "/x/1.mp4", "/x/2.mp4"]);
        let p = r("#EXTINF:2,\n#EXT-X-BYTERANGE:500@0\nall.ts\n#EXTINF:2,\n#EXT-X-BYTERANGE:700\nall.ts").unwrap();
        assert_eq!((p.all.len(), p.known), (0, 1200));
        assert!(r("#EXT-X-STREAM-INF:BANDWIDTH=1\n1080p.m3u8").is_none(), "a list of lists");
        assert!(r("#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2,\n1.ts").is_none() && r("").is_none() && read("<html>", &at).is_none());
    }

    #[test]
    fn a_quiet_opening_doesnt_mislead() {
        // As in a real one: the first tenth is a still picture.
        let u = Url::parse("http://a.b/").unwrap();
        let all: Vec<(Url, f64)> = (0..400).map(|_| (u.clone(), 10.0)).collect();
        let size = |i: usize| if i < 40 { 2_500_000 } else { 6_000_000 + (i as u64 * 37 % 11) * 50_000 };
        let sum: u64 = (0..400).map(size).sum();
        let asked = (0..400).filter(|i| i % 12 == 6).map(|i| (10.0, size(i)));
        assert!(guess(&all, asked).abs_diff(sum) < sum / 25);
    }
}
