//! Talking to yt-dlp: what it's asked, and what its answers mean.

use super::extra::{self, Extra, Sponsors, Voice};
use crate::sys::{self, Proc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Playlists are cut off here; some never end.
pub const MOST: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Best,
    /// At most this many lines, counted along the shorter side.
    Lines(u32),
    M4a,
    Mp3,
    Opus,
    Flac,
    /// Only the subtitles.
    Subs,
}

impl Quality {
    pub fn audio(self) -> bool {
        self.sound().is_some()
    }

    /// The ending of its sound file, if it's one.
    pub fn sound(self) -> Option<&'static str> {
        Some(match self {
            Quality::M4a => "m4a",
            Quality::Mp3 => "mp3",
            Quality::Opus => "opus",
            Quality::Flac => "flac",
            _ => return None,
        })
    }

    pub fn name(self) -> String {
        match self {
            Quality::Best => "Best".into(),
            Quality::Lines(2160) => "4K".into(),
            Quality::Lines(4320) => "8K".into(),
            Quality::Lines(n) => format!("{n}p"),
            Quality::M4a => "M4A".into(),
            Quality::Mp3 => "MP3".into(),
            Quality::Opus => "Opus".into(),
            Quality::Flac => "FLAC".into(),
            Quality::Subs => "Subtitles".into(),
        }
    }
}

/// Subtitles to put into a video.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct Subs {
    pub code: String,
    pub name: String,
    /// Written by a machine.
    pub auto: bool,
}

/// One resolution a video comes in.
#[derive(Clone, PartialEq, Debug)]
pub struct Choice {
    /// What it's commonly called: 1080 for 1920×1080, but for 1920×800 too.
    pub lines: u32,
    /// The shorter side's real length, which is what yt-dlp goes by.
    pub short: u32,
    pub fps: u32,
    pub size: Option<u64>,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Item {
    pub url: String,
    /// Its number, if it shares its link with others.
    pub index: Option<usize>,
    pub title: String,
    pub by: String,
    pub site: String,
    pub secs: Option<u64>,
    pub thumb: Option<String>,
    /// Best first. Unknown for a playlist's videos.
    pub choices: Vec<Choice>,
    pub audio: Option<u64>,
    /// Real ones first, then those made by a machine.
    pub subs: Vec<Subs>,
    /// The languages it's spoken in, if there are several; the original first.
    pub voices: Vec<Voice>,
    /// Being broadcast right now, or not even yet.
    pub live: bool,
    /// Only opened with the user's login.
    pub login: bool,
    /// Only its title is known, not what it comes in.
    pub flat: bool,
    /// Its place in the playlist, from 1.
    pub place: usize,
    /// The recording of a live stream, which needs its sync fixed.
    pub vod: bool,
    /// The site and its number there: the same for every link to it.
    pub key: String,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Found {
    /// The playlist's name, if it is one.
    pub list: Option<String>,
    pub items: Vec<Item>,
    /// There were more than [`MOST`].
    pub cut: bool,
}

/// Why something didn't work, as far as it matters what to do about it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Trouble {
    Cancelled,
    Missing,
    /// The site wants a login.
    Login,
    /// The subtitles, not the video.
    Subs,
    /// What its sponsors are, not the video.
    Sponsors,
    /// Likely to work later.
    Passing(String),
    /// What was downloaded isn't all of it.
    Incomplete,
    Final(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Trouble::Cancelled => "Stopped",
            Trouble::Missing => "yt-dlp isn't installed",
            Trouble::Login => "The site only shows this to people who are logged in",
            Trouble::Subs => "The subtitles couldn't be downloaded",
            Trouble::Sponsors => "SponsorBlock doesn't answer",
            Trouble::Incomplete => "The site sent an incomplete file",
            Trouble::Passing(s) | Trouble::Final(s) => s,
        })
    }
}

/// Makes sense of what yt-dlp complained about.
pub fn judge(err: &str) -> Trouble {
    let Some(line) = err.lines().rev().find_map(|l| l.trim().strip_prefix("ERROR:")).map(str::trim) else {
        let last = err.lines().rev().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("WARNING"));
        return Trouble::Final(last.map_or("yt-dlp stopped without saying why".into(), |l| short(l)));
    };
    let low = line.to_lowercase();
    let has = |v: &[&str]| v.iter().any(|w| low.contains(w));
    if has(&["tunnel connection failed", "proxyerror", "unable to connect to proxy"]) && crate::net::own().is_some() {
        return Trouble::Passing("Your proxy doesn't let it through".into());
    }
    if has(&["sponsorblock", "cannot cut video"]) {
        return Trouble::Sponsors;
    }
    if has(&["subtitles"]) {
        return Trouble::Subs;
    }
    if has(&["no space left"]) {
        return Trouble::Final("The disk is full".into());
    }
    // Before the logins: these mention one too, but it wouldn't help.
    if has(&["private video", "video is private"]) && !has(&["sign in", "cookies"]) {
        return Trouble::Final("This video is private".into());
    }
    if has(&["--cookies", "login required", "log in", "logged-in", "logged in", "sign in", "authentication is required", "empty media response", "registered users", "subscriber", "subscribers", "confirm your age", "age-restricted"]) {
        return Trouble::Login;
    }
    if has(&["unsupported url", "no video could be found", "there is no video", "no video formats found", "no media found", "no videos found"]) {
        return Trouble::Final("There's no video at this link that Demuse can download".into());
    }
    if has(&["is not a valid url"]) {
        return Trouble::Final("That isn't a link".into());
    }
    if has(&["drm"]) {
        return Trouble::Final("This video is copy-protected and can't be downloaded".into());
    }
    if has(&["not available in your country", "geo restrict", "geo-restrict", "available from your location"]) {
        return Trouble::Final("This video isn't available in your country".into());
    }
    if has(&["live event will begin", "premieres in", "is not currently live"]) {
        return Trouble::Final("This broadcast hasn't started yet".into());
    }
    if has(&["http error 404", "http error 410"]) {
        return Trouble::Final("There's nothing at this link any more".into());
    }
    if has(&["fragment not found", "unable to continue"]) {
        return Trouble::Passing("The site doesn't hand out all of it".into());
    }
    if has(&["http error 429", "rate-limit", "rate limit", "too many requests"]) {
        return Trouble::Passing("The site asks to slow down".into());
    }
    if has(&["http error 403"]) {
        return Trouble::Passing("The site refused the download".into());
    }
    if has(&["timed out", "temporary failure", "getaddrinfo", "name or service", "name resolution", "connection", "unreachable", "tunnel", "incompleteread", "bytes read", "http error 5", "eof occurred", "unable to connect", "transporterror", "remote end closed", "bad gateway"]) {
        return Trouble::Passing(if crate::net::online() { "Can't reach the site" } else { crate::net::offline() }.into());
    }
    Trouble::Final(short(line))
}

/// Cuts what yt-dlp adds for its own users off a message.
fn short(line: &str) -> String {
    let mut s = line.trim_start_matches("ERROR:").trim();
    if let Some((_, r)) = s.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        s = r;
        // The video's id: "abc123: Video unavailable".
        if let Some((id, r)) = s.split_once(": ") {
            if !id.contains(' ') {
                s = r;
            }
        }
    }
    let end = ["; please report", ". please report", " (caused by", ". use --", ". see  http", " please report this"].iter().filter_map(|m| s.to_lowercase().find(m)).filter(|i| s.is_char_boundary(*i)).min();
    let s = s[..end.unwrap_or(s.len())].trim().trim_end_matches('.');
    if s.is_empty() { "yt-dlp stopped without saying why".into() } else { s.chars().take(200).collect() }
}

/// The programs this needs.
#[derive(Clone, Debug)]
pub struct Tools {
    pub ytdlp: PathBuf,
    pub ffprobe: PathBuf,
    pub ffmpeg: PathBuf,
    /// For tests: where logins come from instead of a real browser.
    pub profile: Option<PathBuf>,
    /// The browser that was chosen for them; empty for the usual one.
    pub browser: Arc<Mutex<String>>,
}

impl Default for Tools {
    fn default() -> Self {
        // Those that came with Demuse, or else whatever the system finds.
        let own = |n: &str| sys::own_tools().map(|d| d.join(format!("{n}{}", std::env::consts::EXE_SUFFIX))).filter(|p| p.is_file()).unwrap_or(n.into());
        Tools { ytdlp: own("yt-dlp"), ffprobe: own("ffprobe"), ffmpeg: own("ffmpeg"), profile: None, browser: Arc::default() }
    }
}

fn exists(program: &Path) -> bool {
    if program.components().count() > 1 {
        return program.is_file();
    }
    sys::program(&[&program.to_string_lossy()]).is_some()
}

impl Tools {
    /// What has to be installed before anything can be downloaded.
    pub fn missing(&self) -> Vec<&'static str> {
        [("yt-dlp", self.ytdlp.as_path()), ("ffmpeg", self.ffprobe.as_path())].into_iter().filter(|(_, p)| !exists(p)).map(|(n, _)| n).collect()
    }

    /// yt-dlp with what every call of it needs.
    pub fn command(&self, login: bool) -> Command {
        let mut c = Command::new(&self.ytdlp);
        // The user's own yt-dlp settings are for the terminal.
        c.args(["--ignore-config", "--color", "never", "--no-playlist", "--socket-timeout", "25"]);
        if let Some(d) = sys::own_tools() {
            // Windows' own way of writing would garble what isn't English.
            c.args(["--encoding", "utf-8", "--ffmpeg-location"]).arg(&d);
            // YouTube takes deno to understand, which is in there too.
            let path = std::env::var_os("PATH").unwrap_or_default();
            if let Ok(p) = std::env::join_paths(std::iter::once(d).chain(std::env::split_paths(&path))) {
                c.env("PATH", p);
            }
        }
        // Downloads have the relay, which goes that way as well.
        if let Some(o) = crate::net::own() {
            for k in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"] {
                c.env(k, o.link());
            }
        }
        if login {
            let key = self.browser.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let from = match &self.profile {
                Some(p) => format!("firefox:{}", p.display()),
                None => crate::login::chosen(&key).map_or("firefox".into(), |b| b.source),
            };
            c.args(["--cookies-from-browser", &from]);
        }
        c
    }
}

/// Has the yt-dlp that came with Demuse update itself once a day: sites change,
/// and an old one soon stops working. One that the system looks after is left
/// alone.
pub fn keep_fresh(t: Tools, data: PathBuf) {
    if sys::own_tools().is_none_or(|d| !t.ytdlp.starts_with(d)) {
        return;
    }
    std::thread::spawn(move || {
        let note = data.join("yt-dlp-checked");
        std::thread::sleep(Duration::from_secs(8));
        loop {
            let last = std::fs::metadata(&note).and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok());
            if last.is_none_or(|t| t > Duration::from_secs(20 * 3600)) {
                let mut c = t.command(false);
                c.arg("--update");
                // Without the internet it's tried again in an hour.
                if ask(&mut c, &AtomicBool::new(false)).is_some_and(|s| s.contains("up to date") || s.contains("Updated")) {
                    let _ = std::fs::write(&note, "");
                }
            }
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
}

/// Starts a program that ends with Demuse, together with what it starts.
pub fn launch(c: &mut Command) -> std::io::Result<Proc> {
    start(c.stdin(Stdio::null()))
}

/// The same, with whatever input it was given.
pub fn start(c: &mut Command) -> std::io::Result<Proc> {
    sys::spawn(c.stdout(Stdio::piped()).stderr(Stdio::piped()))
}

/// Waits for a program; once `cancel` is set, asks it to stop and then insists.
pub fn wait(c: &mut Proc, cancel: &AtomicBool, limit: Option<Duration>) -> std::io::Result<Option<std::process::ExitStatus>> {
    let began = Instant::now();
    let mut asked: Option<Instant> = None;
    loop {
        if let Some(s) = c.try_wait()? {
            // Whatever it started must be gone too.
            c.end();
            return Ok(asked.is_none().then_some(s));
        }
        match asked {
            None if cancel.load(Ordering::Relaxed) || limit.is_some_and(|l| began.elapsed() > l) => {
                c.stop();
                asked = Some(Instant::now());
            }
            Some(t) if t.elapsed() > Duration::from_secs(3) => c.end(),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Asks what's at a link.
pub fn probe(t: &Tools, url: &str, login: bool, cancel: &AtomicBool) -> Result<Found, Trouble> {
    look(t, url, login, cancel, true)
}

fn look(t: &Tools, url: &str, login: bool, cancel: &AtomicBool, again: bool) -> Result<Found, Trouble> {
    let mut c = t.command(login);
    c.args(["-J", "--flat-playlist", "-I", &format!("1:{}", MOST + 1), "--", url]);
    let mut child = launch(&mut c).map_err(|_| Trouble::Missing)?;
    let (mut out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        out.read_to_end(&mut b).map(|_| b)
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        err.read_to_end(&mut b).map(|_| b)
    });
    let status = wait(&mut child, cancel, Some(Duration::from_secs(120)));
    let text = |h: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| h.join().ok().and_then(|r| r.ok()).unwrap_or_default();
    let (out, err) = (text(out), text(err));
    if cancel.load(Ordering::Relaxed) {
        return Err(Trouble::Cancelled);
    }
    match status {
        Ok(Some(_)) => {}
        Ok(None) => return Err(Trouble::Passing("The site takes too long to answer".into())),
        Err(e) => return Err(Trouble::Final(e.to_string())),
    }
    let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    let mut f = match read(&v, url, login) {
        Some(f) if !f.items.is_empty() => f,
        Some(_) if !String::from_utf8_lossy(&err).contains("ERROR:") => return Err(Trouble::Final("There's no video at this link that Demuse can download".into())),
        _ => return Err(judge(&String::from_utf8_lossy(&err))),
    };
    // A link to a link, such as a post about a video elsewhere.
    if let ([one], true) = (&f.items[..], again) {
        if one.flat && one.url != url {
            return look(t, &one.url.clone(), login, cancel, false);
        }
    }
    if f.items.len() == 1 {
        f.list = None;
    }
    Ok(f)
}

fn text(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v[k].as_f64().filter(|n| *n > 0.0)
}

/// Reads yt-dlp's description of what's at `url`.
pub fn read(v: &Value, url: &str, login: bool) -> Option<Found> {
    if !v.is_object() {
        return None;
    }
    if v["_type"] != "playlist" {
        return Some(Found { list: None, items: vec![item(v, url, None, login)], cut: false });
    }
    let mut items = vec![];
    entries(v, url, login, &mut items);
    let cut = items.len() > MOST;
    items.truncate(MOST);
    items.iter_mut().enumerate().for_each(|(n, i)| i.place = n + 1);
    Some(Found { list: Some(text(v, "title").unwrap_or("Playlist".into())), items, cut })
}

fn entries(v: &Value, url: &str, login: bool, out: &mut Vec<Item>) {
    let from = text(v, "webpage_url").unwrap_or_else(|| url.into());
    for (i, e) in v["entries"].as_array().into_iter().flatten().enumerate() {
        let gone = e["title"].as_str().is_some_and(|t| matches!(t, "[Private video]" | "[Deleted video]"));
        if e.is_null() || gone {
            continue;
        }
        if e["entries"].is_array() {
            entries(e, &from, login, out);
        } else if e["_type"].as_str().is_some_and(|t| t.starts_with("url")) {
            if let Some(u) = text(e, "url") {
                let mut it = item(e, &u, None, login);
                it.flat = true;
                if it.site.is_empty() {
                    it.site = text(v, "extractor_key").map(|k| site(&k)).unwrap_or_default();
                }
                if it.by.is_empty() {
                    it.by = text(v, "channel").unwrap_or_default();
                }
                out.push(it);
            }
        } else {
            let mut it = item(e, &from, Some(i + 1), login);
            if it.title.is_empty() || v["entries"].as_array().is_some_and(|a| a.len() > 1 && a.iter().all(|x| x["title"] == e["title"])) {
                it.title = format!("{} {}", text(v, "title").unwrap_or("Video".into()), i + 1);
            }
            out.push(it);
        }
    }
}

fn site(key: &str) -> String {
    match key {
        "Youtube" | "YoutubeTab" => "YouTube".into(),
        k if k.starts_with("Twitch") => "Twitch".into(),
        k if k.starts_with("Kick") && !k.starts_with("KickStarter") && k != "Kicker" => "Kick".into(),
        "Generic" => String::new(),
        k => match k.find(|c: char| c == ':') {
            Some(n) => k[..n].into(),
            None => k.into(),
        },
    }
}

fn item(v: &Value, url: &str, index: Option<usize>, login: bool) -> Item {
    let key = text(v, "extractor_key").or(text(v, "ie_key")).unwrap_or_default();
    let secs = num(v, "duration");
    let (choices, audio) = choices(v, secs);
    Item {
        // Kick's links come with a note from yt-dlp to itself.
        url: if index.is_some() { url.into() } else { text(v, "webpage_url").unwrap_or_else(|| url.split("#__youtubedl_smuggle").next().unwrap_or(url).into()) },
        index,
        title: text(v, "title").or(text(v, "id")).unwrap_or_default(),
        by: text(v, "channel").or(text(v, "uploader")).unwrap_or_default(),
        site: site(&key),
        secs: secs.map(|s| s.round().max(1.0) as u64),
        thumb: thumb(v, &key),
        choices,
        audio,
        subs: subtitles(v),
        voices: extra::voices(v),
        live: v["is_live"] == true || matches!(v["live_status"].as_str(), Some("is_live" | "is_upcoming")),
        login,
        flat: false,
        place: 0,
        vod: matches!(key.as_str(), "TwitchVod" | "KickVOD"),
        // A page's own files have no number, only a name that many share.
        key: text(v, "id").filter(|_| key != "Generic" && !key.is_empty()).map(|id| format!("{key}:{id}")).unwrap_or_default(),
    }
}

/// A small picture will do.
fn thumb(v: &Value, key: &str) -> Option<String> {
    if key == "Youtube" {
        return Some(format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", v["id"].as_str()?));
    }
    let all = v["thumbnails"].as_array().into_iter().flatten().filter(|t| t["url"].is_string());
    let fit = all.clone().filter(|t| t["width"].as_u64().is_some_and(|w| w >= 300)).min_by_key(|t| t["width"].as_u64());
    fit.and_then(|t| text(t, "url")).or_else(|| text(v, "thumbnail")).or_else(|| all.last().and_then(|t| text(t, "url")))
}

/// What a resolution is commonly called.
fn lines(w: u32, h: u32) -> u32 {
    let (long, short) = (w.max(h), w.min(h));
    // Wide films have fewer lines, but go by their width.
    let n = if short == 0 { long } else { short.max((long as f64 * 9.0 / 16.0).round() as u32) };
    [144, 240, 360, 480, 720, 1080, 1440, 2160, 4320].into_iter().find(|s| n.abs_diff(*s) * 100 <= s * 4).unwrap_or(n)
}

fn choices(v: &Value, secs: Option<f64>) -> (Vec<Choice>, Option<u64>) {
    let none = |f: &Value, k: &str| f[k] == "none";
    let size = |f: &Value| num(f, "filesize").or(num(f, "filesize_approx")).or_else(|| Some(num(f, "tbr")? * secs? * 125.0)).map(|n| n as u64);
    let list: Vec<&Value> = v["formats"].as_array().into_iter().flatten().filter(|f| f["ext"] != "mhtml" && f["has_drm"] != true).collect();
    let direct = |f: &Value| f["protocol"].as_str().is_some_and(|p| p.starts_with("http") && !p.contains("dash"));
    let audio = list.iter().filter(|f| none(f, "vcodec") && !none(f, "acodec"))
        .max_by_key(|f| (f["language_preference"].as_i64().unwrap_or(-1), f["acodec"].as_str().is_some_and(|a| a.starts_with("mp4a")), direct(f), num(f, "tbr").unwrap_or(0.0) as u64))
        .and_then(|f| size(f));
    let mut best: BTreeMap<u32, (u32, (bool, u32, bool, bool, bool, u64), &Value)> = BTreeMap::new();
    for f in list.iter().filter(|f| !none(f, "vcodec")) {
        let (w, h) = (num(f, "width").unwrap_or(0.0) as u32, num(f, "height").unwrap_or(0.0) as u32);
        if w.max(h) == 0 {
            continue;
        }
        let short = if w == 0 || h == 0 { w.max(h) } else { w.min(h) };
        let fps = num(f, "fps").unwrap_or(0.0).round() as u32;
        // The order yt-dlp is asked to choose by.
        let codec = f["vcodec"].as_str().unwrap_or("");
        let rank = (none(f, "acodec"), fps, !f["dynamic_range"].as_str().is_some_and(|d| d != "SDR"), codec.starts_with("avc") || codec.starts_with("h264"), direct(f), num(f, "tbr").unwrap_or(0.0) as u64);
        let e = best.entry(lines(w, h)).or_insert((short, rank, f));
        if (short, rank) > (e.0, e.1) {
            *e = (short, rank, f);
        }
    }
    let v = best.into_iter().rev().map(|(lines, (short, rank, f))| {
        let sound = if rank.0 { audio.unwrap_or(0) } else { 0 };
        Choice { lines, short, fps: rank.1, size: size(f).map(|s| s + sound) }
    });
    (v.collect(), audio)
}

fn subtitles(v: &Value) -> Vec<Subs> {
    let mut out: Vec<Subs> = vec![];
    for (from, auto) in [("subtitles", false), ("automatic_captions", true)] {
        let mut some: Vec<Subs> = v[from].as_object().into_iter().flatten()
            .filter(|(code, f)| !matches!(code.as_str(), "live_chat" | "danmaku" | "rechat") && f.as_array().is_some_and(|a| !a.is_empty()))
            .map(|(code, f)| Subs { code: code.clone(), name: f[0]["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(code).into(), auto })
            .filter(|s| !out.iter().any(|o| o.code == s.code))
            .collect();
        // What was really said, rather than translated, comes first. The same
        // is on offer again for every language with real subtitles.
        let spoken = text(v, "language").map(|l| format!("{}-orig", l.split('-').next().unwrap_or(&l)));
        let has = spoken.as_ref().filter(|o| some.iter().any(|s| s.code == **o)).cloned();
        let twin = has.as_ref().map(|o| o.trim_end_matches("-orig").to_string());
        some.retain(|s| !s.code.ends_with("-orig") && Some(&s.code) != twin.as_ref() || Some(&s.code) == has.as_ref());
        some.iter_mut().for_each(|s| s.name = s.name.replace(" (Original)", ""));
        some.sort_by_key(|s| (Some(&s.code) != has.as_ref(), s.name.to_lowercase()));
        out.extend(some);
    }
    out
}

/// What's to be downloaded, for [`arguments`].
pub struct Order<'a> {
    pub url: &'a str,
    pub index: Option<usize>,
    pub quality: Quality,
    /// Prefer what plays on any device over what looks slightly better.
    pub common: bool,
    pub subs: Option<&'a Subs>,
    pub proxy: &'a str,
    pub work: &'a Path,
    /// Which attempt this is, from 0.
    pub attempt: u32,
    /// The recording of a live stream: wanted as it is, as [`super::vod`]
    /// takes care of the rest.
    pub vod: bool,
    pub extra: &'a Extra,
}

/// The file it makes is called `video.` and then whatever suits.
pub fn arguments(o: &Order) -> Vec<String> {
    let mut a: Vec<String> = [
        "--newline", "--progress", "--progress-delta", "0.3", "--no-simulate", "--no-warnings",
        "--progress-template", "download:@P %(info.format_id)s|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.fragment_index)s|%(progress.fragment_count)s",
        "--progress-template", "postprocess:@M %(progress.postprocessor)s|%(progress.status)s",
        "--print", "before_dl:@I %(.{format_id,filesize,filesize_approx,width,height,duration,language,protocol,url})j",
        "--print", "before_dl:@R %(requested_formats.:.{format_id,filesize,filesize_approx,width,height})j",
        "--print", "after_move:@D %(filepath)j",
        "--retries", "5", "--fragment-retries", "8", "-N", "4", "-o", "video.%(ext)s",
    ].map(String::from).into();
    let mut add = |v: &[&str]| a.extend(v.iter().map(|s| s.to_string()));
    add(&["-I", &o.index.unwrap_or(1).to_string(), "--proxy", o.proxy, "-P", &o.work.to_string_lossy()]);
    if let Some((from, to)) = o.extra.part {
        add(&["--download-sections", &format!("*{from}-{to}")]);
    }
    let sponsors = if o.extra.part.is_some() || o.vod { Sponsors::Keep } else { o.extra.sponsors };
    match sponsors {
        Sponsors::Keep => {}
        Sponsors::Mark => add(&["--sponsorblock-mark", &extra::KINDS.join(",")]),
        Sponsors::Cut => add(&["--sponsorblock-remove", &extra::KINDS.join(","), "--print", "after_move:@L %(duration)s"]),
    }
    if o.quality == Quality::Subs {
        add(&["--skip-download", "--convert-subs", "srt"]);
    } else if o.vod {
        add(&["--fixup", "never"]);
        if o.attempt < 3 {
            // Or missing pieces would go unnoticed.
            add(&["--abort-on-unavailable-fragments"]);
        }
    } else {
        add(&["--embed-metadata"]);
    }
    // The wanted language if there is one, or else the original.
    let speak = |all: &str| match &o.extra.voice {
        Some(v) => {
            let only = format!("[language^=\"{}\"]", v.code.replace(['"', '\\', ']'], ""));
            let first: Vec<String> = all.split('/').map(|w| format!("{w}{only}")).collect();
            format!("{}/{all}", first.join("/"))
        }
        None => all.to_string(),
    };
    match o.quality {
        Quality::Subs => {}
        q if o.vod && q.audio() => add(&["-f", "ba/b[height<=480]/b"]),
        Quality::M4a => add(&["-f", &speak("ba/b"), "-S", "lang,acodec:aac", "-x", "--audio-format", "m4a"]),
        Quality::Mp3 => add(&["-f", &speak("ba/b"), "-S", "lang", "-x", "--audio-format", "mp3", "--audio-quality", "0"]),
        Quality::Opus => add(&["-f", &speak("ba/b"), "-S", "lang,acodec:opus", "-x", "--audio-format", "opus"]),
        Quality::Flac => add(&["-f", &speak("ba/b"), "-S", "lang", "-x", "--audio-format", "flac"]),
        q => {
            // Separate picture and sound first: YouTube's joined files are
            // small, and at times cut short.
            add(&["-f", &speak("bv+ba/bv*+ba/b"), "--merge-output-format", if o.common { "mp4" } else { "mp4/mkv" }]);
            let res = if let Quality::Lines(n) = q { format!("res:{n}") } else { "res".into() };
            // From the second failure on, let another kind of stream have a go.
            let way = if o.attempt >= 2 { "proto:m3u8" } else { "proto" };
            add(&["-S", &if o.common { format!("{res},fps,+hdr,vcodec:h264,{way},lang,acodec:aac") } else { format!("{res},fps") }]);
        }
    }
    if let Some(s) = o.subs.filter(|_| !o.quality.audio()) {
        // A playlist's videos may name the same language in several ways.
        let codes = if s.code == "en" { "en,en-US,en-GB".into() } else { s.code.clone() };
        if o.quality != Quality::Subs {
            add(&["--embed-subs"]);
        }
        add(&["--write-subs", "--sub-format", "srt/vtt/best", "--sub-langs", &codes]);
        if s.auto {
            add(&["--write-auto-subs"]);
        }
    }
    add(&["--", o.url]);
    a
}

/// One line of what yt-dlp says while it downloads.
#[derive(PartialEq, Debug)]
pub enum Said {
    /// What it will download: format and size.
    Parts(Vec<(String, Option<u64>)>),
    About { lines: Option<u32>, secs: Option<f64>, language: Option<String> },
    /// How long it is once parts were cut out of it.
    Length(f64),
    /// `pieces`: how many of them are finished, and how many there are.
    Progress { format: String, done: u64, total: Option<u64>, pieces: Option<(u64, u64)>, finished: bool },
    /// Where the list of its pieces is, for one that comes in pieces.
    Stream(String),
    /// It's putting the file together.
    Finishing,
    Done(PathBuf),
}

pub fn hear(line: &str) -> Vec<Said> {
    let Some((mark, rest)) = line.split_at_checked(3) else { return vec![] };
    let json = || serde_json::from_str::<Value>(rest).unwrap_or(Value::Null);
    let part = |v: &Value| Some((text(v, "format_id")?, num(v, "filesize").or(num(v, "filesize_approx")).map(|n| n as u64)));
    let dims = |v: &Value| Some(lines(num(v, "width").unwrap_or(0.0) as u32, num(v, "height")? as u32));
    match mark {
        "@I " => {
            let v = json();
            let stream = text(&v, "url").filter(|_| text(&v, "protocol").is_some_and(|p| p.starts_with("m3u8")));
            let about = Said::About { lines: dims(&v), secs: num(&v, "duration"), language: text(&v, "language") };
            [Said::Parts(part(&v).into_iter().collect()), about].into_iter().chain(stream.map(Said::Stream)).collect()
        }
        "@R " => {
            let v = json();
            let p: Vec<_> = v.as_array().into_iter().flatten().filter_map(part).collect();
            if p.is_empty() { vec![] } else { vec![Said::Parts(p)] }
        }
        "@P " => {
            let f: Vec<&str> = rest.trim().split('|').collect();
            let [format, status, done, total, guess, at, of] = f[..] else { return vec![] };
            // Subtitles have no format.
            if format == "NA" {
                return vec![];
            }
            let n = |s: &str| s.parse::<f64>().ok().filter(|n| *n >= 0.0);
            let done = n(done).unwrap_or(0.0);
            // With pieces, yt-dlp's guess jumps with each of them.
            let pieces = n(at).zip(n(of)).filter(|(_, o)| *o >= 1.0).map(|(a, o)| (a as u64, o as u64));
            let total = n(total).or(n(guess).filter(|_| pieces.is_none()));
            vec![Said::Progress { format: format.into(), done: done as u64, total: total.map(|t| t as u64), pieces, finished: status == "finished" }]
        }
        "@M " if rest.contains("started") && !rest.starts_with("MoveFiles") => vec![Said::Finishing],
        "@L " => rest.trim().parse().map(|n| vec![Said::Length(n)]).unwrap_or_default(),
        "@D " => serde_json::from_str::<String>(rest).map(|p| vec![Said::Done(p.into())]).unwrap_or_default(),
        _ => vec![],
    }
}

/// What a program that's quick to answer says; `None` if it can't.
pub fn ask(c: &mut Command, cancel: &AtomicBool) -> Option<String> {
    let mut child = launch(c).ok()?;
    let mut out = child.stdout.take().expect("piped");
    let got = std::thread::spawn(move || {
        let mut s = String::new();
        out.read_to_string(&mut s).map(|_| s)
    });
    let ended = wait(&mut child, cancel, Some(Duration::from_secs(60)));
    let got = got.join().ok()?.ok()?;
    ended.ok()?.map(|_| got)
}

/// Whether the file can be played until close to its end. Sites sometimes send
/// only the start of one, which yt-dlp takes for all of it.
pub fn whole(t: &Tools, file: &Path, secs: Option<f64>, audio: bool, cancel: &AtomicBool) -> bool {
    if std::fs::metadata(file).map_or(0, |m| m.len()) < 1024 {
        return false;
    }
    let Some(secs) = secs.filter(|s| *s >= 10.0) else { return true };
    // `None` if ffprobe can't say, which tells nothing about the file.
    let ask = |args: &[&str]| ask(Command::new(&t.ffprobe).args(["-v", "error", "-of", "csv=p=0"]).args(args).arg(file), cancel);
    // Some sites only have sound, whatever was asked for.
    let sound = audio || ask(&["-select_streams", "v:0", "-show_entries", "stream=index"]).is_some_and(|s| s.trim().is_empty());
    // Reading starts at a key frame, which may be long before that; what counts
    // is how far it gets.
    let from = format!("{:.1}%", (secs * 0.9).max(secs - 20.0));
    let Some(s) = ask(&["-select_streams", if sound { "a:0" } else { "v:0" }, "-show_entries", "packet=pts_time", "-read_intervals", &from]) else { return true };
    s.lines().filter_map(|l| l.trim_matches(',').parse::<f64>().ok()).fold(0.0, f64::max) > secs * 0.8
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_resolutions_like_people_do() {
        for ((w, h), n) in [((1920, 1080), 1080), ((1920, 804), 1080), ((1080, 1920), 1080), ((872, 480), 480), ((854, 470), 480), ((3840, 2160), 2160), ((1080, 1080), 1080), ((640, 480), 480), ((600, 600), 600), ((0, 720), 720)] {
            assert_eq!(lines(w, h), n, "{w}x{h}");
        }
    }

    #[test]
    fn reads_a_video() {
        let v = json!({"id": "abc", "title": " A title ", "extractor_key": "Youtube", "channel": "Me", "language": "en-US", "duration": 100, "webpage_url": "https://y/abc", "formats": [
            {"format_id": "sb0", "ext": "mhtml", "width": 9000, "height": 9000, "vcodec": "none", "acodec": "none"},
            {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "protocol": "https", "filesize": 1000, "tbr": 128, "language_preference": 10},
            {"format_id": "139-es", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "protocol": "https", "filesize": 7000, "tbr": 130, "language_preference": -1},
            {"format_id": "18", "ext": "mp4", "width": 640, "height": 360, "vcodec": "avc1", "acodec": "mp4a", "protocol": "https", "filesize": 5, "tbr": 500},
            {"format_id": "134", "ext": "mp4", "width": 640, "height": 360, "vcodec": "avc1", "acodec": "none", "protocol": "https", "filesize": 20000, "tbr": 90},
            {"format_id": "616", "ext": "mp4", "width": 1920, "height": 1080, "fps": 30, "vcodec": "vp09", "acodec": "none", "protocol": "m3u8_native", "tbr": 1319},
            {"format_id": "137", "ext": "mp4", "width": 1920, "height": 1080, "fps": 30, "vcodec": "avc1", "acodec": "none", "protocol": "https", "filesize": 90000, "tbr": 72}],
            "subtitles": {"live_chat": [{}], "en": [{"name": "English"}]},
            "automatic_captions": {"en": [{"name": "English"}], "ar": [{"name": "Arabic"}], "en-orig": [{"name": "English (Original)"}], "ar-orig": [{"name": "Arabic (Original)"}]}});
        let mut spoken = v.clone();
        spoken["subtitles"] = json!({});
        let s = &read(&spoken, "", false).unwrap().items[0].subs;
        assert_eq!(s.iter().map(|s| (s.code.as_str(), s.name.as_str())).collect::<Vec<_>>(), [("en-orig", "English"), ("ar", "Arabic")]);
        let f = read(&v, "https://y/abc", false).unwrap();
        let i = &f.items[0];
        assert_eq!((i.title.as_str(), i.by.as_str(), i.site.as_str(), i.secs, i.audio), ("A title", "Me", "YouTube", Some(100), Some(1000)));
        assert_eq!(i.choices, [Choice { lines: 1080, short: 1080, fps: 30, size: Some(91000) }, Choice { lines: 360, short: 360, fps: 0, size: Some(21000) }]);
        assert_eq!(i.subs.iter().map(|s| (s.code.as_str(), s.auto)).collect::<Vec<_>>(), [("en", false), ("en-orig", true), ("ar", true)]);
        assert!(f.list.is_none() && !i.live && i.thumb.as_deref() == Some("https://i.ytimg.com/vi/abc/mqdefault.jpg"));
    }

    #[test]
    fn reads_playlists_and_posts_with_several_videos() {
        let v = json!({"_type": "playlist", "title": "Course", "extractor_key": "YoutubeTab", "entries": [
            {"_type": "url", "url": "https://y/1", "title": "One", "ie_key": "Youtube", "id": "1", "duration": 60}, null,
            {"_type": "url", "url": "https://y/2", "title": "[Private video]"}, {"_type": "url", "url": "https://y/3", "title": "Three"}]});
        let f = read(&v, "https://y/list", false).unwrap();
        assert_eq!(f.list.as_deref(), Some("Course"));
        assert_eq!(f.items.iter().map(|i| (i.url.as_str(), i.index, i.flat, i.site.as_str())).collect::<Vec<_>>(), [("https://y/1", None, true, "YouTube"), ("https://y/3", None, true, "YouTube")]);
        let v = json!({"_type": "playlist", "title": "Post", "webpage_url": "https://i/p", "extractor_key": "Instagram", "entries": [
            {"title": "Video by x", "formats": []}, {"title": "Video by x", "formats": []}]});
        let f = read(&v, "https://i/p?x", true).unwrap();
        assert_eq!(f.items.iter().map(|i| (i.url.as_str(), i.index, i.title.as_str(), i.login)).collect::<Vec<_>>(), [("https://i/p", Some(1), "Post 1", true), ("https://i/p", Some(2), "Post 2", true)]);
        assert!(read(&Value::Null, "x", false).is_none());
    }

    #[test]
    fn understands_complaints() {
        let j = |s: &str| judge(s);
        assert_eq!(j("WARNING: x\nERROR: [Reddit] 6rrwyj: Account authentication is required. Use --cookies-from-browser or --cookies"), Trouble::Login);
        assert_eq!(j("ERROR: [Instagram] C5: Instagram sent an empty media response. Check if"), Trouble::Login);
        assert_eq!(j("ERROR: [youtube] a: Sign in to confirm you’re not a bot. Use --cookies"), Trouble::Login);
        assert_eq!(j("ERROR: Unable to download video subtitles for 'en': HTTP Error 429: Too Many Requests"), Trouble::Subs);
        assert!(matches!(j("ERROR: unable to download video data: HTTP Error 403: Forbidden"), Trouble::Passing(_)));
        assert!(matches!(j("ERROR: [youtube] a: Unable to download API page: [Errno -3] Temporary failure in name resolution (caused by X)"), Trouble::Passing(_)));
        assert_eq!(j("ERROR: [youtube] abc: Video unavailable. This video has been removed by the uploader"), Trouble::Final("Video unavailable. This video has been removed by the uploader".into()));
        assert_eq!(j("ERROR: [x] 1: Odd thing (caused by KeyError('é')); please report this issue on  https://github.com"), Trouble::Final("Odd thing".into()));
        assert!(matches!(j("ERROR: Unsupported URL: https://example.com/"), Trouble::Final(m) if m.contains("no video")));
        assert!(matches!(j(""), Trouble::Final(_)));
    }

    #[test]
    fn follows_the_progress() {
        assert_eq!(hear("@P 137|downloading|500|1000|NA|NA|NA\n"), [Said::Progress { format: "137".into(), done: 500, total: Some(1000), pieces: None, finished: false }]);
        assert_eq!(hear("@P 616|downloading|500|NA|9000|5|10"), [Said::Progress { format: "616".into(), done: 500, total: None, pieces: Some((5, 10)), finished: false }]);
        let at = |p: &str| hear(&format!(r#"@I {{"format_id": "1", "protocol": "{p}", "url": "https://a.b/c"}}"#));
        assert!(at("m3u8_native").contains(&Said::Stream("https://a.b/c".into())) && at("https").len() == 2);
        assert_eq!(hear("@P NA|finished|416|416|NA|NA|NA"), []);
        assert_eq!(hear("@R []"), []);
        assert_eq!(hear("@R [{\"format_id\": \"1\", \"filesize\": 5}, {\"format_id\": \"2\"}]"), [Said::Parts(vec![("1".into(), Some(5)), ("2".into(), None)])]);
        assert_eq!(hear("@M Merger|started"), [Said::Finishing]);
        assert_eq!(hear("@M MoveFiles|started"), []);
        assert_eq!(hear("@D \"/a b/video.mp4\""), [Said::Done("/a b/video.mp4".into())]);
        assert_eq!(hear("é"), []);
    }

    #[test]
    fn tells_whole_files_from_cut_ones() {
        let t = Tools::default();
        if !t.missing().is_empty() {
            return; // needs the real ffmpeg
        }
        let no = AtomicBool::new(false);
        let d = std::env::temp_dir().join(format!("demuse-whole-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // One key frame only, so that seeking always lands at the start.
        for (name, more) in [("v.mp4", &["-f", "lavfi", "-i", "testsrc=s=320x240:d=30", "-g", "9999", "-movflags", "+faststart"][..]), ("a.m4a", &["-f", "lavfi", "-i", "sine=d=30"][..]), ("a.mp3", &["-f", "lavfi", "-i", "sine=d=30"][..])] {
            let f = d.join(name);
            assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(more).arg(&f).status().unwrap().success());
            let audio = name.starts_with('a');
            assert!(whole(&t, &f, Some(30.0), audio, &no), "{name}");
            assert!(whole(&t, &f, Some(30.0), false, &no), "{name}, though a picture was expected");
            assert!(whole(&t, &f, None, audio, &no));
            let all = std::fs::read(&f).unwrap();
            std::fs::write(&f, &all[..all.len() * 2 / 5]).unwrap();
            assert!(!whole(&t, &f, Some(30.0), audio, &no), "{name}, cut");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn asks_for_what_was_chosen() {
        let ask = |quality: Quality, extra: Extra| arguments(&Order { url: "u", index: None, quality, common: true, subs: None, proxy: "p", work: Path::new("/w"), attempt: 0, vod: false, extra: &extra });
        let after = |a: &[String], k: &str| a.iter().position(|x| x == k).map(|i| a[i + 1].clone());
        let voice = Some(Voice { code: "es-419".into(), name: "Spanish".into() });
        let a = ask(Quality::Lines(720), Extra { voice, part: Some((5, 9)), sponsors: Sponsors::Cut, ..Extra::default() });
        assert_eq!(after(&a, "-f").unwrap(), r#"bv+ba[language^="es-419"]/bv*+ba[language^="es-419"]/b[language^="es-419"]/bv+ba/bv*+ba/b"#);
        assert_eq!(after(&a, "--download-sections").unwrap(), "*5-9");
        assert!(!a.contains(&"--sponsorblock-remove".to_string()), "their times are for the whole of it");
        let a = ask(Quality::Opus, Extra { sponsors: Sponsors::Mark, ..Extra::default() });
        assert_eq!((after(&a, "--audio-format").unwrap().as_str(), after(&a, "--sponsorblock-mark").unwrap().as_str()), ("opus", "sponsor,selfpromo,interaction"));
        assert!(ask(Quality::Subs, Extra::default()).contains(&"--skip-download".to_string()));
    }
}
