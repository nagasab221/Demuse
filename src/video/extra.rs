//! What can be done to a video besides choosing its resolution: another
//! language, only a part of it, its sponsors, a cover for its sound.

use super::ytdlp::{self, Tools};
use crate::net;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// A language a video is spoken in.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct Voice {
    pub code: String,
    pub name: String,
}

/// What happens to the parts that SponsorBlock's users have marked.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sponsors {
    #[default]
    Keep,
    /// They become chapters, to skip them by hand.
    Mark,
    Cut,
}

/// The parts that are meant by that.
pub const KINDS: [&str; 3] = ["sponsor", "selfpromo", "interaction"];

#[derive(Clone, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Extra {
    /// Another language than the original.
    pub voice: Option<Voice>,
    /// Only this part, in seconds.
    pub part: Option<(u64, u64)>,
    pub sponsors: Sponsors,
    /// Puts the picture into a sound file.
    pub cover: bool,
}

const NAMES: [(&str, &str); 62] = [
    ("af", "Afrikaans"), ("ar", "Arabic"), ("az", "Azerbaijani"), ("bg", "Bulgarian"), ("bn", "Bengali"), ("ca", "Catalan"), ("cs", "Czech"), ("da", "Danish"), ("de", "German"), ("el", "Greek"),
    ("en", "English"), ("es", "Spanish"), ("et", "Estonian"), ("eu", "Basque"), ("fa", "Persian"), ("fi", "Finnish"), ("fil", "Filipino"), ("fr", "French"), ("gl", "Galician"), ("gu", "Gujarati"),
    ("he", "Hebrew"), ("hi", "Hindi"), ("hr", "Croatian"), ("hu", "Hungarian"), ("hy", "Armenian"), ("id", "Indonesian"), ("is", "Icelandic"), ("it", "Italian"), ("iw", "Hebrew"), ("ja", "Japanese"),
    ("jv", "Javanese"), ("ka", "Georgian"), ("kk", "Kazakh"), ("km", "Khmer"), ("kn", "Kannada"), ("ko", "Korean"), ("ku", "Kurdish"), ("lt", "Lithuanian"), ("lv", "Latvian"), ("ml", "Malayalam"),
    ("mr", "Marathi"), ("ms", "Malay"), ("nl", "Dutch"), ("no", "Norwegian"), ("pa", "Punjabi"), ("pl", "Polish"), ("pt", "Portuguese"), ("ro", "Romanian"), ("ru", "Russian"), ("sk", "Slovak"),
    ("sl", "Slovenian"), ("sr", "Serbian"), ("sv", "Swedish"), ("sw", "Swahili"), ("ta", "Tamil"), ("te", "Telugu"), ("th", "Thai"), ("tr", "Turkish"), ("uk", "Ukrainian"), ("ur", "Urdu"), ("vi", "Vietnamese"), ("zh", "Chinese"),
];

/// "es-419" and "es" are both Spanish.
pub fn root(code: &str) -> &str {
    code.split(['-', '_']).next().unwrap_or(code)
}

pub fn language(code: &str) -> String {
    NAMES.iter().find(|n| n.0 == root(code)).map_or(code, |n| n.1).into()
}

/// The languages a video comes in, the original first. Empty if there's only
/// one.
pub fn voices(v: &Value) -> Vec<Voice> {
    let mut all: Vec<(i64, Voice)> = vec![];
    for f in v["formats"].as_array().into_iter().flatten().filter(|f| f["acodec"] != "none") {
        let Some(code) = f["language"].as_str().filter(|c| !c.is_empty()) else { continue };
        let rank = f["language_preference"].as_i64().unwrap_or(0);
        match all.iter_mut().find(|a| a.1.code == code) {
            Some(a) => a.0 = a.0.max(rank),
            None => all.push((rank, Voice { code: code.into(), name: language(code) })),
        }
    }
    if all.len() < 2 {
        return vec![];
    }
    // The same language from two countries needs telling apart.
    let twin: Vec<bool> = all.iter().map(|a| all.iter().filter(|b| b.1.name == a.1.name).count() > 1).collect();
    for (a, twin) in all.iter_mut().zip(twin) {
        if twin && a.1.code.contains('-') {
            a.1.name = format!("{} ({})", a.1.name, a.1.code.split_once('-').map_or("", |c| c.1));
        }
    }
    let first = all.iter().map(|a| a.0).max().unwrap_or(0);
    all.sort_by_key(|a| (a.0 != first, a.1.name.clone()));
    all.into_iter().map(|a| a.1).collect()
}

/// "2:10", "1:02:03" or "130" in seconds.
pub fn seconds(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || p.len() > 6 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    parts.iter().try_fold(0u64, |n, p| Some(n * 60 + p.parse::<u64>().ok()?))
}

/// What of a YouTube video is marked as sponsored, in seconds. Only the start
/// of a hash is sent, so the server can't tell which video it's about.
pub fn sponsored(id: &str) -> Option<Vec<(f64, f64)>> {
    let hash = Sha256::digest(id.as_bytes());
    let kinds = KINDS.map(|k| format!("%22{k}%22")).join(",");
    let url = format!("https://sponsor.ajay.app/api/skipSegments/{:02x}{:02x}?service=YouTube&categories=%5B{kinds}%5D", hash[0], hash[1]);
    let quit = AtomicBool::new(false);
    let p = net::Patience { cancel: &quit, connect: Duration::from_secs(8), stall: Duration::from_secs(12) };
    let (head, body) = net::get(&net::Url::parse(&url)?, 4 << 20, p).ok()?;
    match head.status {
        404 => Some(vec![]),
        200 => Some(pieces(&serde_json::from_slice(&body).ok()?, id)),
        _ => None,
    }
}

/// The marked parts in order, those that overlap as one.
fn pieces(v: &Value, id: &str) -> Vec<(f64, f64)> {
    let ours = v.as_array().into_iter().flatten().filter(|e| e["videoID"] == id);
    let mut all: Vec<(f64, f64)> = ours.flat_map(|e| e["segments"].as_array().into_iter().flatten())
        .filter(|s| s["actionType"].as_str().is_none_or(|a| a == "skip"))
        .filter_map(|s| Some((s["segment"][0].as_f64()?, s["segment"][1].as_f64()?))).filter(|s| s.1 > s.0).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = vec![];
    for s in all {
        match out.last_mut() {
            Some(l) if s.0 <= l.1 => l.1 = l.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

/// The largest picture a video has, for a cover.
pub fn picture(thumb: &str) -> Option<Vec<u8>> {
    let large = thumb.replace("/mqdefault.", "/maxresdefault.");
    (large != thumb).then(|| super::picture(&large)).flatten().or_else(|| super::picture(thumb))
}

/// Puts a picture into a sound file as its cover, cut to a square. `None`
/// leaves the file as it was.
pub fn cover(t: &Tools, file: &Path, picture: &[u8], cancel: &AtomicBool) -> Option<PathBuf> {
    let dir = file.parent()?;
    let end = file.extension()?.to_str()?.to_lowercase();
    let (raw, jpg, new) = (dir.join("cover.raw"), dir.join("cover.jpg"), dir.join(format!("covered.{end}")));
    std::fs::write(&raw, picture).ok()?;
    let run = |c: &mut Command| {
        let mut child = ytdlp::launch(c).ok()?;
        // Nothing of note is said; just don't let it wait for a reader.
        drop((child.stdout.take(), child.stderr.take()));
        ytdlp::wait(&mut child, cancel, Some(Duration::from_secs(120))).ok()??.success().then_some(())
    };
    let ffmpeg = || {
        let mut c = Command::new(&t.ffmpeg);
        c.args(["-hide_banner", "-nostats", "-v", "quiet", "-y"]);
        c
    };
    run(ffmpeg().arg("-i").arg(&raw).args(["-frames:v", "1", "-vf", "crop='min(iw,ih)':'min(iw,ih)',scale='min(800,iw)':-2", "-pix_fmt", "yuvj420p", "-q:v", "3"]).arg(&jpg))?;
    if end == "opus" || end == "ogg" {
        // Covers are a tag there, which ffmpeg passes on but doesn't make.
        let tags = dir.join("tags.txt");
        run(ffmpeg().arg("-i").arg(file).args(["-map_metadata", "0:s:a:0", "-f", "ffmetadata"]).arg(&tags))?;
        let mut text = std::fs::read_to_string(&tags).ok()?;
        text = text.split("\n[").next().unwrap_or("").trim_end().to_string();
        let tag = base64::engine::general_purpose::STANDARD.encode(block(&std::fs::read(&jpg).ok()?)).replace('=', "\\=");
        std::fs::write(&tags, format!("{text}\nMETADATA_BLOCK_PICTURE={tag}\n")).ok()?;
        run(ffmpeg().arg("-i").arg(file).arg("-i").arg(&tags).args(["-map", "0:a", "-c", "copy", "-map_metadata:s:a", "1"]).arg(&new))?;
    } else {
        let mut c = ffmpeg();
        c.arg("-i").arg(file).arg("-i").arg(&jpg).args(["-map", "0:a", "-map", "1:v", "-c", "copy", "-map_metadata", "0", "-disposition:v", "attached_pic", "-metadata:s:v", "comment=Cover (front)"]);
        if end == "mp3" {
            c.args(["-id3v2_version", "3"]);
        }
        run(c.arg(&new))?;
    }
    let (was, is) = (std::fs::metadata(file).ok()?.len(), std::fs::metadata(&new).ok()?.len());
    // It can only have grown, apart from how it's packed.
    (is > was / 10 * 9).then_some(new)
}

/// A picture the way FLAC and Ogg files hold one.
fn block(jpg: &[u8]) -> Vec<u8> {
    let mut b: Vec<u8> = vec![];
    let n = |v: u32| v.to_be_bytes();
    b.extend(n(3)); // the front cover
    b.extend(n(10));
    b.extend(b"image/jpeg");
    b.extend([0; 4 * 5]); // no description, sizes unknown
    b.extend(n(jpg.len() as u32));
    b.extend(jpg);
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_times() {
        for (t, s) in [("2:10", Some(130)), (" 45 ", Some(45)), ("1:02:03", Some(3723)), ("", None), ("1:", None), ("a", None), ("-5", None), ("1:2:3:4", None)] {
            assert_eq!(seconds(t), s, "{t}");
        }
    }

    #[test]
    fn lists_languages_with_the_original_first() {
        let f = |l: &str, p: i64| json!({"acodec": "opus", "language": l, "language_preference": p});
        let v = voices(&json!({"formats": [f("ar", -1), f("en-US", 10), f("en-GB", -1), f("en-US", 10), {"acodec": "none"}, f("xx", -1)]}));
        assert_eq!(v.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["English (US)", "Arabic", "English (GB)", "xx"]);
        assert!(voices(&json!({"formats": [f("en", 10), f("en", 1)]})).is_empty());
    }

    #[test]
    fn joins_marked_parts() {
        let s = |a: f64, b: f64, t: &str| json!({"segment": [a, b], "actionType": t});
        let v = json!([{"videoID": "other", "segments": [s(1.0, 2.0, "skip")]}, {"videoID": "x", "segments": [s(50.0, 60.0, "skip"), s(5.0, 9.0, "skip"), s(55.0, 70.0, "skip"), s(0.0, 99.0, "full")]}]);
        assert_eq!(pieces(&v, "x"), [(5.0, 9.0), (50.0, 70.0)]);
    }

    #[test]
    fn puts_covers_into_sound_files() {
        let dir = std::env::temp_dir().join(format!("demuse-cover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ff = |args: &[&str], out: &Path| assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i"]).args(args).arg(out).status().unwrap().success());
        ff(&["color=red:s=320x180", "-frames:v", "1"], &dir.join("p.png"));
        let pic = std::fs::read(dir.join("p.png")).unwrap();
        for (end, codec) in [("mp3", "libmp3lame"), ("m4a", "aac"), ("flac", "flac"), ("opus", "libopus")] {
            let f = dir.join(format!("s.{end}"));
            ff(&["sine=d=3", "-c:a", codec, "-metadata", "title=A; #title=x"], &f);
            let new = cover(&Tools::default(), &f, &pic, &AtomicBool::new(false)).expect(end);
            let said = Command::new("ffprobe").args(["-v", "error", "-of", "compact", "-show_entries", "stream=codec_type,width,height:stream_tags=title:format_tags=title"]).arg(new).output().unwrap();
            let said = String::from_utf8_lossy(&said.stdout).into_owned();
            assert!(said.contains("width=180|height=180") && said.contains("title=A; #title=x"), "{end}: {said}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
