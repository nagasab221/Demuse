//! Turns videos, sound and pictures into other formats, with ffmpeg. What
//! fits into the new format as it is, is only repacked: that takes seconds and
//! loses nothing.

use crate::engine::{disk_error, place, spawn, Engine, Stage};
use crate::video::extra;
use crate::video::ytdlp::{self, Tools};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// The folder that something is made in, next to where it goes.
const TEMP: &str = ".demuse-convert-";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Video,
    Sound,
    Picture,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Video, Kind::Sound, Kind::Picture];

    pub fn formats(self) -> &'static [Format] {
        use Format::*;
        match self {
            Kind::Video => &[Mp4, Mkv, Webm, Mp3, M4a, Opus, Flac, Wav],
            Kind::Sound => &[Mp3, M4a, Opus, Flac, Wav],
            Kind::Picture => &[Jpg, Png, Webp, Avif],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Video => "Videos",
            Kind::Sound => "Sound",
            Kind::Picture => "Pictures",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Mp4,
    Mkv,
    Webm,
    Mp3,
    M4a,
    Opus,
    Flac,
    Wav,
    Jpg,
    Png,
    Webp,
    Avif,
}

impl Format {
    pub fn ending(self) -> &'static str {
        use Format::*;
        match self {
            Mp4 => "mp4",
            Mkv => "mkv",
            Webm => "webm",
            Mp3 => "mp3",
            M4a => "m4a",
            Opus => "opus",
            Flac => "flac",
            Wav => "wav",
            Jpg => "jpg",
            Png => "png",
            Webp => "webp",
            Avif => "avif",
        }
    }

    pub fn name(self) -> &'static str {
        use Format::*;
        match self {
            Mp4 => "MP4",
            Mkv => "MKV",
            Webm => "WebM",
            Mp3 => "MP3",
            M4a => "M4A",
            Opus => "Opus",
            Flac => "FLAC",
            Wav => "WAV",
            Jpg => "JPG",
            Png => "PNG",
            Webp => "WebP",
            Avif => "AVIF",
        }
    }

    fn kind(self) -> Kind {
        use Format::*;
        match self {
            Mp4 | Mkv | Webm => Kind::Video,
            Mp3 | M4a | Opus | Flac | Wav => Kind::Sound,
            _ => Kind::Picture,
        }
    }
}

/// What a file is, by its ending.
pub fn kind(file: &Path) -> Option<Kind> {
    let e = file.extension()?.to_str()?.to_ascii_lowercase();
    Some(match e.as_str() {
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ts" | "m2ts" | "mts" | "flv" | "wmv" | "mpg" | "mpeg" | "3gp" | "ogv" | "gif" => Kind::Video,
        "mp3" | "m4a" | "aac" | "opus" | "ogg" | "oga" | "flac" | "wav" | "wma" | "aiff" | "aif" | "ac3" | "m4b" => Kind::Sound,
        "jpg" | "jpeg" | "png" | "webp" | "avif" | "bmp" | "tif" | "tiff" | "heic" | "heif" | "jxl" | "tga" => Kind::Picture,
        _ => return None,
    })
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    /// On the list, but not asked for yet.
    Chosen,
    Waiting,
    /// In percent.
    Running(u32),
    Done(PathBuf, u64),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: u64,
    pub from: PathBuf,
    pub kind: Kind,
    pub size: u64,
    pub to: Option<Format>,
    pub state: State,
}

struct Run {
    cancel: AtomicBool,
    part: AtomicU32,
}

#[derive(Default)]
struct Inner {
    items: Vec<Item>,
    next: u64,
    run: Option<(u64, Arc<Run>)>,
}

pub struct Converter {
    inner: Mutex<Inner>,
    news: Condvar,
    stop: AtomicBool,
    tools: Tools,
    eng: Arc<Engine>,
}

impl Converter {
    pub fn start(tools: Tools, eng: Arc<Engine>) -> Arc<Converter> {
        let me = Arc::new(Converter { inner: Mutex::default(), news: Condvar::new(), stop: AtomicBool::new(false), tools, eng });
        let c = me.clone();
        spawn("convert", move || c.work());
        me
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Puts files on the list; returns how many could be.
    pub fn add(&self, files: &[PathBuf]) -> usize {
        let mut g = self.lock();
        let mut n = 0;
        for f in files {
            let (Some(kind), Ok(m)) = (kind(f), fs::metadata(f)) else { continue };
            n += 1;
            if !m.is_file() || g.items.iter().any(|i| i.from == *f && !matches!(i.state, State::Done(..) | State::Failed(_))) {
                continue;
            }
            g.next += 1;
            let id = g.next;
            g.items.push(Item { id, from: f.clone(), kind, size: m.len(), to: None, state: State::Chosen });
        }
        n
    }

    /// Begins with all that were chosen.
    pub fn go(&self, to: impl Fn(Kind) -> Format) {
        for i in self.lock().items.iter_mut().filter(|i| i.state == State::Chosen) {
            (i.to, i.state) = (Some(to(i.kind)), State::Waiting);
        }
        self.report();
        self.news.notify_all();
    }

    /// Takes one off the list, and stops it if it's running.
    pub fn remove(&self, id: u64) {
        let mut g = self.lock();
        g.items.retain(|i| i.id != id);
        if let Some((_, r)) = g.run.as_ref().filter(|r| r.0 == id) {
            r.cancel.store(true, Ordering::Relaxed);
        }
        drop(g);
        self.report();
    }

    /// Takes off what has ended.
    pub fn clear(&self) {
        self.lock().items.retain(|i| !matches!(i.state, State::Done(..) | State::Failed(_)));
        self.report();
    }

    pub fn view(&self) -> Vec<Item> {
        let g = self.lock();
        let mut v = g.items.clone();
        if let Some((id, r)) = &g.run {
            v.iter_mut().filter(|i| i.id == *id).for_each(|i| i.state = State::Running(r.part.load(Ordering::Relaxed)));
        }
        v
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some((_, r)) = &self.lock().run {
            r.cancel.store(true, Ordering::Relaxed);
        }
        self.news.notify_all();
        // What's half done is cleared away first.
        for _ in 0..100 {
            if self.lock().run.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Lets the engine know what "when everything has finished" waits for.
    fn report(&self) {
        let all = self.lock().items.iter().filter(|i| i.state != State::Chosen).map(|i| (i.id, if matches!(i.state, State::Waiting | State::Running(_)) { Stage::Coming } else { Stage::Ended })).collect();
        self.eng.set_outside(4, all);
    }

    fn work(&self) {
        loop {
            let (item, run) = {
                let mut g = self.lock();
                loop {
                    if self.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(i) = g.items.iter().find(|i| i.state == State::Waiting).cloned() {
                        let run = Arc::new(Run { cancel: AtomicBool::new(false), part: AtomicU32::new(0) });
                        g.run = Some((i.id, run.clone()));
                        break (i, run);
                    }
                    g = self.news.wait(g).unwrap_or_else(|p| p.into_inner());
                }
            };
            let end = convert(&self.tools, &item.from, item.to.unwrap_or(Format::Mp4), &run.cancel, &|n| run.part.store(n, Ordering::Relaxed));
            let mut g = self.lock();
            g.run = None;
            if let Some(i) = g.items.iter_mut().find(|i| i.id == item.id) {
                i.state = match end {
                    Ok(f) => {
                        let n = fs::metadata(&f).map_or(0, |m| m.len());
                        State::Done(f, n)
                    }
                    Err(e) => State::Failed(e),
                };
            }
            drop(g);
            self.report();
        }
    }
}

// ── One file ─────────────────────────────────────────────────────────────────

/// ffmpeg would take `a:b.mp4` for a link.
fn name(p: &Path) -> std::ffi::OsString {
    let mut s = std::ffi::OsString::from("file:");
    s.push(p);
    s
}

/// What's in a file, as ffprobe says.
#[derive(Default)]
struct About {
    secs: f64,
    /// Number, codec and pixel format of the picture.
    video: Option<(u64, String, String)>,
    sound: Option<(u64, String)>,
    /// Bits that matter in a sample, if more than 16.
    deep: bool,
    /// A picture that's a cover: its number.
    cover: Option<u64>,
    /// Subtitles: whether all are text.
    subs: Option<bool>,
}

fn about(t: &Tools, file: &Path, cancel: &AtomicBool) -> Option<About> {
    let mut c = Command::new(&t.ffprobe);
    c.args(["-v", "error", "-show_streams", "-show_format", "-of", "json"]).arg(name(file));
    let v: Value = serde_json::from_str(&ytdlp::ask(&mut c, cancel)?).ok()?;
    let mut a = About { secs: v["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0), ..Default::default() };
    for s in v["streams"].as_array()? {
        let (n, codec) = (s["index"].as_u64()?, s["codec_name"].as_str().unwrap_or("").to_string());
        match s["codec_type"].as_str().unwrap_or("") {
            "video" if s["disposition"]["attached_pic"] == 1 => a.cover = a.cover.or(Some(n)),
            "video" if a.video.is_none() => a.video = Some((n, codec, s["pix_fmt"].as_str().unwrap_or("").into())),
            "audio" if a.sound.is_none() => {
                a.deep = s["bits_per_raw_sample"].as_str().and_then(|b| b.parse::<u32>().ok()).or(s["bits_per_sample"].as_u64().map(|b| b as u32)).is_some_and(|b| b > 16);
                a.sound = Some((n, codec));
            }
            "subtitle" => a.subs = Some(a.subs.unwrap_or(true) && !["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle", "xsub"].contains(&codec.as_str())),
            _ => {}
        }
    }
    Some(a)
}

/// Whether the graphics card can do the hard part.
fn fast(t: &Tools) -> bool {
    static CAN: OnceLock<bool> = OnceLock::new();
    *CAN.get_or_init(|| tries(t, "h264_nvenc"))
}

fn tries(t: &Tools, encoder: &str) -> bool {
    let mut c = Command::new(&t.ffmpeg);
    c.args(["-v", "quiet", "-f", "lavfi", "-i", "color=s=320x240:d=0.2", "-c:v", encoder, "-f", "null", "-"]);
    let no = AtomicBool::new(false);
    ytdlp::launch(&mut c).is_ok_and(|mut child| {
        drop((child.stdout.take(), child.stderr.take()));
        matches!(ytdlp::wait(&mut child, &no, Some(Duration::from_secs(10))), Ok(Some(s)) if s.success())
    })
}

/// Whether the quick way to make AV1 is there. Smaller builds of ffmpeg only
/// have the slow one.
fn quick_av1(t: &Tools) -> bool {
    static CAN: OnceLock<bool> = OnceLock::new();
    *CAN.get_or_init(|| tries(t, "libsvtav1"))
}

/// What ffmpeg is told about one file.
fn arguments(a: &About, to: Format, card: bool, quick: bool) -> Result<Vec<String>, String> {
    use Format::*;
    let mut v: Vec<String> = vec![];
    let mut add = |x: &[&str]| v.extend(x.iter().map(|s| s.to_string()));
    let copied = |codec: &str| match to {
        Mp4 => ["h264", "hevc", "av1", "mpeg4", "aac", "mp3", "ac3", "eac3", "alac"].contains(&codec),
        Mkv => codec != "gif",
        Webm => ["vp8", "vp9", "av1", "opus", "vorbis"].contains(&codec),
        Mp3 => codec == "mp3",
        M4a => ["aac", "alac"].contains(&codec),
        Opus => codec == "opus",
        Flac => codec == "flac",
        _ => false,
    };
    if to.kind() == Kind::Picture {
        let (n, _, pix) = a.video.as_ref().ok_or("There's no picture in it")?;
        let clear = ["rgba", "bgra", "argb", "abgr", "yuva", "gbrap", "ya8", "ya16", "pal8"].iter().any(|k| pix.starts_with(k));
        if to == Jpg && clear {
            // JPG has nothing to see through.
            add(&["-filter_complex", &format!("[0:{n}]format=rgba,split[a][b];[a]drawbox=c=white:replace=1:t=fill[w];[w][b]overlay=format=auto,format=yuvj444p")]);
        } else {
            add(&["-map", &format!("0:{n}")]);
        }
        add(&["-frames:v", "1", "-map_metadata", "0"]);
        add(match to {
            Jpg if clear => &["-c:v", "mjpeg", "-q:v", "2"],
            Jpg => &["-c:v", "mjpeg", "-q:v", "2", "-pix_fmt", "yuvj444p"],
            Png => &["-c:v", "png"],
            Webp => &["-c:v", "libwebp", "-quality", "90"],
            _ => &["-c:v", "libaom-av1", "-still-picture", "1", "-crf", "20", "-cpu-used", "6"],
        });
        return Ok(v);
    }
    if to.kind() == Kind::Video {
        let (n, codec, _) = a.video.as_ref().ok_or("There's no picture in it")?;
        add(&["-map", &format!("0:{n}")]);
        if copied(codec) {
            add(&["-c:v", "copy"]);
            if codec == "hevc" && to == Mp4 {
                add(&["-tag:v", "hvc1"]);
            }
        } else {
            // Half a pixel can't be stored.
            add(&["-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p"]);
            add(match to {
                Webm if quick => &["-c:v", "libsvtav1", "-preset", "8", "-crf", "28"],
                Webm => &["-c:v", "libaom-av1", "-cpu-used", "8", "-row-mt", "1", "-tiles", "2x2", "-crf", "28", "-b:v", "0"],
                _ if card => &["-c:v", "h264_nvenc", "-preset", "p5", "-rc", "vbr", "-cq", "20", "-b:v", "0"],
                _ => &["-c:v", "libx264", "-preset", "medium", "-crf", "19"],
            });
        }
        if a.sound.is_some() {
            add(&["-map", "0:a"]);
        }
        match (to, a.subs) {
            (_, None) | (Mp4 | Webm, Some(false)) => {}
            (Mp4, _) => add(&["-map", "0:s", "-c:s", "mov_text"]),
            (Webm, _) => add(&["-map", "0:s", "-c:s", "webvtt"]),
            (_, Some(text)) => add(&["-map", "0:s", "-c:s", if text { "srt" } else { "copy" }]),
        }
        if to == Mp4 {
            add(&["-movflags", "+faststart"]);
        }
    } else {
        let (n, _) = a.sound.as_ref().ok_or("There's no sound in it")?;
        add(&["-map", &format!("0:{n}")]);
        if let (Some(c), Mp3 | M4a | Flac) = (a.cover, to) {
            add(&["-map", &format!("0:{c}"), "-c:v", "copy", "-disposition:v", "attached_pic"]);
        }
    }
    if let Some((_, codec)) = &a.sound {
        add(match to {
            _ if copied(codec) => &["-c:a", "copy"],
            Mp3 => &["-c:a", "libmp3lame", "-q:a", "0", "-id3v2_version", "3"],
            Opus | Webm => &["-c:a", "libopus", "-b:a", "160k"],
            Flac => &["-c:a", "flac"],
            Wav if a.deep => &["-c:a", "pcm_s24le"],
            Wav => &["-c:a", "pcm_s16le"],
            _ => &["-c:a", "aac", "-b:a", "256k"],
        });
    }
    // Ogg files keep what they're called with the sound, others don't.
    add(&["-map_metadata", "0"]);
    if to == Opus {
        add(&["-map_metadata:s:a:0", if a.sound.as_ref().is_some_and(|s| ["opus", "vorbis"].contains(&s.1.as_str())) { "0:s:a:0" } else { "0:g" }]);
    }
    Ok(v)
}

/// Makes a new file next to an old one, which stays as it is. `tell` hears
/// how far it is, in percent.
pub fn convert(t: &Tools, from: &Path, to: Format, cancel: &AtomicBool, tell: &dyn Fn(u32)) -> Result<PathBuf, String> {
    let dir = from.parent().unwrap_or(Path::new("."));
    let work = dir.join(format!("{TEMP}{}", fastrand::u32(..)));
    fs::create_dir(&work).map_err(|e| disk_error(&e, dir))?;
    let made = make(t, from, to, &work, cancel, tell).and_then(|f| {
        let name = from.file_stem().unwrap_or_default().to_string_lossy();
        place(&f, &dir.join(format!("{name}.{}", to.ending()))).map_err(|e| disk_error(&e, dir))
    });
    let _ = fs::remove_dir_all(&work);
    made
}

fn make(t: &Tools, from: &Path, to: Format, work: &Path, cancel: &AtomicBool, tell: &dyn Fn(u32)) -> Result<PathBuf, String> {
    fs::metadata(from).map_err(|_| "It isn't in its folder any more")?;
    let a = about(t, from, cancel).ok_or("ffprobe can't read it, or isn't installed")?;
    let hard = to == Format::Mp4 && a.video.as_ref().is_some_and(|v| !["h264", "hevc", "av1", "mpeg4"].contains(&v.1.as_str())) || to == Format::Mkv && a.video.as_ref().is_some_and(|v| v.1 == "gif");
    let mut out = work.join(format!("new.{}", to.ending()));
    let mut c = Command::new(&t.ffmpeg);
    c.args(["-hide_banner", "-nostats", "-v", "error", "-progress", "pipe:1", "-protocol_whitelist", "file,pipe", "-i"]).arg(name(from));
    c.args(arguments(&a, to, hard && fast(t), to != Format::Webm || quick_av1(t))?).args(["-max_muxing_queue_size", "4096"]).arg(name(&out));
    let mut child = ytdlp::launch(&mut c).map_err(|_| "ffmpeg isn't installed")?;
    // Whatever else is running goes first.
    child.humble();
    let (said, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let err = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = err.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let far = Arc::new(Mutex::new(0.0f64));
    let f = far.clone();
    let reader = std::thread::spawn(move || {
        for l in BufReader::new(said).lines().map_while(Result::ok) {
            if let Some(n) = l.strip_prefix("out_time_us=").and_then(|n| n.parse::<f64>().ok()) {
                *f.lock().unwrap() = n / 1e6;
            }
        }
    });
    let end = std::thread::scope(|s| {
        let h = s.spawn(|| ytdlp::wait(&mut child, cancel, None));
        while !h.is_finished() {
            if a.secs > 0.0 {
                tell((*far.lock().unwrap() / a.secs * 100.0).clamp(0.0, 99.0) as u32);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        h.join()
    });
    let (_, err) = (reader.join(), err.join().unwrap_or_default());
    match end {
        Ok(Ok(Some(s))) if s.success() && fs::metadata(&out).is_ok_and(|m| m.len() > 0) => {}
        _ if cancel.load(Ordering::Relaxed) => return Err("Stopped".into()),
        _ if err.contains("No space left") => return Err("The disk is full".into()),
        _ => {
            let last = err.lines().rev().find(|l| !l.trim().is_empty() && !l.starts_with("Conversion failed") && !l.contains("Error opening output")).unwrap_or("ffmpeg stopped without saying why");
            // Without what ffmpeg calls its own parts.
            let last = last.rsplit("] ").next().unwrap_or(last).trim();
            return Err(format!("ffmpeg can't convert it: {}", last.chars().take(160).collect::<String>()));
        }
    }
    let got = *far.lock().unwrap();
    if a.secs > 5.0 && to.kind() != Kind::Picture && got < a.secs * 0.95 {
        return Err("It's damaged: only part of it can be read".into());
    }
    if let (Format::Opus, Some(n)) = (to, a.cover) {
        // ffmpeg can't pass on covers to those.
        let jpg = work.join("old.jpg");
        let mut c = Command::new(&t.ffmpeg);
        c.args(["-v", "quiet", "-i"]).arg(name(from)).args(["-map", &format!("0:{n}"), "-frames:v", "1", "-q:v", "2"]).arg(name(&jpg));
        ytdlp::ask(&mut c, cancel);
        if let Some(f) = fs::read(&jpg).ok().and_then(|p| extra::cover(t, &out, &p, cancel)) {
            out = f;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffmpeg(args: &[&str], out: &Path) {
        assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(out).status().unwrap().success(), "{args:?}");
    }

    #[test]
    fn makes_every_format() {
        let d = std::env::temp_dir().join(format!("demuse-convert-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let (t, no) = (Tools::default(), AtomicBool::new(false));
        let go = |f: &Path, to: Format| convert(&t, f, to, &no, &|_| {});
        let see = |f: &Path| about(&t, f, &no).unwrap();
        let codecs = |f: &Path| { let a = see(f); (a.video.map(|v| v.1).unwrap_or_default(), a.sound.map(|v| v.1).unwrap_or_default()) };
        let is = |f: &Path, v: &str, s: &str| assert_eq!(codecs(f), (v.to_string(), s.to_string()), "{}", f.display());

        // An odd size, an awkward name, and subtitles.
        let odd = if cfg!(windows) { "-a; film" } else { "-a: film" };
        let (srt, film) = (d.join("s.srt"), d.join(format!("{odd}.mkv")));
        fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,000\nHello\n").unwrap();
        ffmpeg(&["-f", "lavfi", "-i", "testsrc=s=161x121:d=2", "-f", "lavfi", "-i", "sine=d=2", "-i", srt.to_str().unwrap(), "-c:v", "libvpx-vp9", "-c:a", "libopus", "-c:s", "srt", "-metadata", "title=Film"], &film);
        let mp4 = go(&film, Format::Mp4).unwrap();
        assert_eq!(mp4, d.join(format!("{odd}.mp4")));
        is(&mp4, "h264", "aac");
        assert!(see(&mp4).subs == Some(true) && (see(&mp4).secs - 2.0).abs() < 0.2);
        is(&go(&film, Format::Webm).unwrap(), "vp9", "opus");
        let back = go(&mp4, Format::Mkv).unwrap();
        is(&back, "h264", "aac");
        assert_eq!(back, d.join(format!("{odd} (2).mkv")), "nothing is replaced");
        is(&go(&mp4, Format::Webm).unwrap(), "av1", "opus");
        is(&go(&film, Format::Mp3).unwrap(), "", "mp3");

        let (jpg, song) = (d.join("c.jpg"), d.join("song.mp3"));
        ffmpeg(&["-f", "lavfi", "-i", "color=red:s=64x64", "-frames:v", "1"], &jpg);
        ffmpeg(&["-f", "lavfi", "-i", "sine=d=2", "-i", jpg.to_str().unwrap(), "-map", "0", "-map", "1", "-c:v", "copy", "-disposition:v", "attached_pic", "-metadata", "title=Song"], &song);
        for (to, codec) in [(Format::M4a, "aac"), (Format::Opus, "opus"), (Format::Flac, "flac"), (Format::Wav, "pcm_s16le")] {
            let f = go(&song, to).unwrap();
            is(&f, "", codec);
            assert_eq!(see(&f).cover.is_some(), to != Format::Wav, "{to:?}");
            let tags = Command::new("ffprobe").args(["-v", "error", "-show_entries", "format_tags=title:stream_tags=title", "-of", "csv=p=0"]).arg(&f).output().unwrap();
            assert!(String::from_utf8_lossy(&tags.stdout).contains("Song"), "{to:?}");
        }

        let png = d.join("p.png");
        ffmpeg(&["-f", "lavfi", "-i", "color=red@0.0:s=33x21,format=rgba", "-frames:v", "1"], &png);
        for (to, codec) in [(Format::Jpg, "mjpeg"), (Format::Webp, "webp"), (Format::Avif, "av1")] {
            is(&go(&png, to).unwrap(), codec, "");
        }
        let raw = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(d.join("p.jpg")).args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).output().unwrap().stdout;
        assert!(raw.len() == 33 * 21 * 3 && raw.iter().all(|b| *b > 250), "what was clear is white");

        fs::write(d.join("bad.mp4"), "not a film").unwrap();
        assert!(go(&d.join("bad.mp4"), Format::Mkv).is_err());
        assert!(go(&song, Format::Mp4).unwrap_err().contains("no picture"));
        assert!(!fs::read_dir(&d).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with(TEMP)));
        fs::remove_dir_all(d).unwrap();
    }
}
