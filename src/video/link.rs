//! Telling video links from MEGA links and from plain text.

/// Sites whose links count even without their "https://".
const KNOWN: [&str; 13] = ["youtube.com/", "youtu.be/", "instagram.com/", "reddit.com/", "redd.it/", "tiktok.com/", "twitter.com/", "x.com/", "vimeo.com/", "facebook.com/", "fb.watch/", "twitch.tv/", "kick.com/"];

/// These also count without it, but aren't about videos.
const DRIVE: [&str; 4] = ["drive.google.com/", "docs.google.com/", "huggingface.co/", "hf.co/"];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '|')).filter(|w| !w.is_empty())
}

/// Whether this is about MEGA, even if the link in it is incomplete.
pub fn mega(text: &str) -> bool {
    words(text).any(|w| ["mega.nz/", "mega.co.nz/", "mega.io/"].iter().any(|m| host(w).is_some_and(|h| h.starts_with(m))) || w.starts_with("mega:"))
}

/// The link from its host on, without "www." and the like.
fn host(w: &str) -> Option<&str> {
    let w = w.strip_prefix("https://").or(w.strip_prefix("http://")).unwrap_or(w);
    Some(["www.", "m.", "old.", "music."].iter().find_map(|p| w.strip_prefix(p)).unwrap_or(w)).filter(|h| h.contains('.'))
}

/// Without what a sentence puts around a link. Brackets that are opened in the
/// link belong to it.
fn trim(w: &str) -> &str {
    let mut w = w.trim_start_matches(['(', '[', '\'']);
    loop {
        let shorter = match w.chars().last() {
            Some(',' | ';' | '.' | '\'') => true,
            Some(')') => w.matches(')').count() > w.matches('(').count(),
            Some(']') => w.matches(']').count() > w.matches('[').count(),
            _ => false,
        };
        if !shorter {
            return w;
        }
        w = &w[..w.len() - 1];
    }
}

/// Whether a link is to a site that's all about videos, or posts with them.
pub fn known(l: &str) -> bool {
    host(l).is_some_and(|h| KNOWN.iter().any(|k| h.starts_with(k)))
}

/// Every web link in `text` that isn't MEGA's, in order, without repeats.
pub fn find_all(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for w in words(text).filter(|w| !mega(w)) {
        let w = trim(w);
        let whole = w.starts_with("https://") || w.starts_with("http://");
        let known = host(w).is_some_and(|h| KNOWN.iter().chain(&DRIVE).any(|k| h.starts_with(k)));
        if !(whole && w.split('/').nth(2).is_some_and(|h| h.contains('.')) || known) {
            continue;
        }
        let l = tidy(&if whole { w.to_string() } else { format!("https://{w}") });
        if !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// What's meant by a link, where that isn't what's there: a channel's front page only holds its tabs; what's meant are its videos.
fn tidy(l: &str) -> String {
    if let Some(l) = crate::web::hub::direct(l) {
        return l;
    }
    let stream = |site: &str| host(l)?.strip_prefix(site).map(|p| p.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').to_string());
    let channel = |p: &String| !p.is_empty() && !p.contains('/') && !matches!(p.as_str(), "directory" | "downloads" | "settings" | "browse" | "search" | "categories");
    if let Some(p) = stream("twitch.tv/").filter(channel) {
        return format!("https://www.twitch.tv/{p}/videos?filter=archives");
    }
    if let Some(p) = stream("kick.com/").filter(channel) {
        return format!("https://kick.com/{p}/videos");
    }
    let path = |h: &str| h.strip_prefix("youtube.com/").map(|p| p.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').to_string());
    let Some(p) = host(l).and_then(path) else { return l.into() };
    let front = match p.split('/').collect::<Vec<_>>()[..] {
        [a] => a.starts_with('@') && a.len() > 1,
        ["channel" | "c" | "user", name] => !name.is_empty(),
        _ => false,
    };
    if front { format!("https://www.youtube.com/{p}/videos") } else { l.into() }
}

fn query<'a>(l: &'a str, name: &str) -> Option<&'a str> {
    l.split_once('?')?.1.split(['&', '#']).find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).filter(|v| !v.is_empty())
}

/// The playlist that a link to one video was opened from. YouTube's endless
/// mixes don't count.
pub fn playlist(l: &str) -> Option<String> {
    let h = host(l)?;
    let one = h.starts_with("youtube.com/watch") && query(l, "v").is_some() || h.starts_with("youtu.be/");
    let id = query(l, "list").filter(|i| one && !i.starts_with("RD"))?;
    Some(format!("https://www.youtube.com/playlist?list={id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_streamer_means_their_recordings() {
        let one = |s: &str| find_all(s).pop().unwrap();
        assert_eq!(one("twitch.tv/xqc"), "https://www.twitch.tv/xqc/videos?filter=archives");
        assert_eq!(one("https://kick.com/xqc/"), "https://kick.com/xqc/videos");
        for l in ["https://www.twitch.tv/videos/123", "https://kick.com/xqc/videos/0-1", "https://www.twitch.tv/xqc/clip/Abc"] {
            assert_eq!(one(l), l);
        }
    }

    #[test]
    fn finds_video_links() {
        let one = |s: &str| find_all(s).pop();
        assert_eq!(one("https://www.youtube.com/watch?v=abc&t=3"), Some("https://www.youtube.com/watch?v=abc&t=3".into()));
        assert_eq!(one("youtu.be/abc"), Some("https://youtu.be/abc".into()));
        assert_eq!(one("see (https://vimeo.com/1)."), Some("https://vimeo.com/1".into()));
        assert_eq!(one("(see https://a.org/File_(1).zip)."), Some("https://a.org/File_(1).zip".into()));
        assert_eq!(one("drive.google.com/file/d/x/view"), Some("https://drive.google.com/file/d/x/view".into()));
        assert!(known("https://m.youtube.com/watch?v=a") && !known("https://drive.google.com/x") && !known("https://i.redd.it/a.jpg"));
        assert_eq!(one("https://mega.nz/file/AbCd1234#x"), None);
        assert_eq!(one("just words e.g. this"), None);
        assert_eq!(one("netflix.com/title"), None, "not without https");
        assert_eq!(one("https://nothing"), None);
        assert_eq!(find_all("https://a.b/1\nhttps://a.b/2 https://a.b/1").len(), 2);
        assert_eq!(one("https://youtube.com/@NASA?si=x"), Some("https://www.youtube.com/@NASA/videos".into()));
        assert_eq!(one("https://www.youtube.com/@NASA/streams"), Some("https://www.youtube.com/@NASA/streams".into()));
        assert_eq!(one("https://www.youtube.com/channel/UC1/"), Some("https://www.youtube.com/channel/UC1/videos".into()));
    }

    #[test]
    fn knows_mega() {
        assert!(mega("https://mega.nz/folder/x") && mega("mega.nz/#!a") && !mega("https://a.b/?u=mega.nz") && !mega("https://omega.nz/x"));
    }

    #[test]
    fn finds_the_playlist_around_a_video() {
        assert_eq!(playlist("https://www.youtube.com/watch?v=a&list=PL1&index=2").as_deref(), Some("https://www.youtube.com/playlist?list=PL1"));
        assert_eq!(playlist("https://youtu.be/a?list=PL1").as_deref(), Some("https://www.youtube.com/playlist?list=PL1"));
        assert_eq!(playlist("https://www.youtube.com/watch?v=a&list=RDa"), None);
        assert_eq!(playlist("https://www.youtube.com/playlist?list=PL1"), None);
    }
}
