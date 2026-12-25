//! What's kept on disk between sessions: settings, the queue, each file's
//! progress, and proxies that worked.

use crate::convert::{Format, Kind};
use crate::sys::{self, Place};
use crate::mega::crypto::{b64, to_b64, FileKey};
use crate::order::{Order, Sort, SortBy};
use crate::video::extra::{Sponsors, Voice};
use crate::video::ytdlp::{Quality, Subs};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use crate::net::Own;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// The user's own connection until MEGA's limit hits, then proxies.
    Auto,
    Always,
    Off,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub dest: PathBuf,
    pub max_files: usize,
    pub conns_per_file: usize,
    pub proxy_conns: usize,
    /// How free proxies are used, unless there's one of the user's own.
    pub proxy_mode: ProxyMode,
    /// Whether torrents use them as well.
    pub proxy_torrents: bool,
    /// The choice that's come back to after turning them off.
    pub proxy_alone: bool,
    pub completed_folder: bool,
    /// Bytes per second, 0 for none.
    pub limit: u64,
    pub custom_limit: u64,
    /// Everything crawls, but stays connected.
    pub snail: bool,
    pub paused: bool,
    pub theme: String,
    pub skin: String,
    /// Closing the window leaves Demuse running in the system tray.
    pub tray: bool,
    /// Starting by itself at login shows only the tray icon.
    pub start_hidden: bool,
    /// How the download list is ordered, and the list of a link's files.
    pub order: Order,
    pub pick_order: Order,
    /// The order of the list of downloads.
    pub sort: Sort,
    /// How high the details below the list are, and whether they show.
    pub pane: u32,
    pub pane_open: bool,
    /// Where videos go, and how many download at a time.
    pub video_dest: PathBuf,
    pub max_videos: usize,
    pub videos_paused: bool,
    /// What was last chosen for a video.
    pub video_quality: Quality,
    pub video_subs: Option<Subs>,
    /// The same for only the sound, and for what else can be chosen.
    pub video_sound: Quality,
    pub video_voice: Option<Voice>,
    pub video_sponsors: Sponsors,
    pub video_cover: bool,
    /// A playlist's videos get a folder of their own and are numbered.
    pub video_folder: bool,
    /// Prefer H.264 in MP4, which plays everywhere.
    pub video_common: bool,
    /// Sites that ask for a login may have the browser's.
    #[serde(alias = "video_login")]
    pub login: bool,
    /// Which browser; empty for the usual one.
    pub browser: String,
    /// Where ordinary downloads go, how many run at a time, and how.
    pub file_dest: PathBuf,
    /// Where the last model went.
    pub hub_dest: Option<PathBuf>,
    /// The folders that were chosen last, for all kinds of downloads.
    pub recent: Vec<PathBuf>,
    pub max_downloads: usize,
    pub conns_per_download: usize,
    pub downloads_paused: bool,
    /// The same for torrents.
    pub torrent_dest: PathBuf,
    pub max_torrents: usize,
    pub torrents_paused: bool,
    /// What happens to a torrent once it's finished.
    pub share: Share,
    /// How much is given back before sharing stops, in percent.
    pub share_ratio: u32,
    /// Bytes per second for torrents' uploads, 0 for no limit.
    pub upload_limit: u64,
    /// Others connect here; 0 until one was chosen.
    pub torrent_port: u16,
    pub torrent_upnp: bool,
    pub torrent_dht: bool,
    pub torrent_pex: bool,
    pub torrent_lan: bool,
    pub torrent_utp: bool,
    pub encrypt: Encrypt,
    pub torrent_conns: usize,
    /// Asks the well-known public trackers as well.
    pub torrent_public: bool,
    /// Trackers that every public torrent gets on top.
    pub torrent_trackers: String,
    /// Torrent files that turn up in this folder are opened, or added without
    /// asking.
    pub watch_folder: Option<PathBuf>,
    pub watch_quiet: bool,
    /// Deletes the torrent file once its download has finished.
    pub torrent_tidy: bool,
    /// Whether to be the system's torrent program was asked.
    pub torrent_asked: bool,
    /// Finished archives are extracted, and deleted once that worked.
    pub extract: bool,
    /// The user's own proxy, for everything.
    pub own_proxy: OwnProxy,
    /// What runs once everything has finished, if that was chosen.
    pub after_command: String,
    /// Finished downloads leave the list after so many days, 0 for never,
    /// except for these.
    pub tidy_days: u32,
    pub kept: BTreeSet<String>,
    /// What was last chosen for each kind of file.
    pub convert: Formats,
    /// How large everything in the window is, in percent.
    pub zoom: u32,
    /// Looks for new versions by itself.
    pub updates: bool,
}

/// The formats that files are converted into.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Formats {
    pub video: Format,
    pub sound: Format,
    pub picture: Format,
}

impl Formats {
    pub fn of(&self, k: Kind) -> Format {
        match k {
            Kind::Video => self.video,
            Kind::Sound => self.sound,
            Kind::Picture => self.picture,
        }
    }

    pub fn set(&mut self, k: Kind, to: Format) {
        *match k {
            Kind::Video => &mut self.video,
            Kind::Sound => &mut self.sound,
            Kind::Picture => &mut self.picture,
        } = to;
    }
}

impl Settings {
    /// How free proxies are used. With a proxy of the user's own, not at all.
    pub fn smart(&self) -> ProxyMode {
        if self.own_proxy.on { ProxyMode::Off } else { self.proxy_mode }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnProxy {
    pub on: bool,
    pub socks: bool,
    /// `host:port`
    pub at: String,
    pub name: String,
    pub password: String,
    pub torrents: bool,
}

impl Default for OwnProxy {
    fn default() -> Self {
        OwnProxy { on: false, socks: true, at: String::new(), name: String::new(), password: String::new(), torrents: true }
    }
}

impl OwnProxy {
    /// One with a wrong address leads nowhere, rather than around it. Without
    /// any, it isn't set up yet.
    pub fn own(&self) -> Option<Own> {
        let (host, port) = Own::read(&self.at).unwrap_or_default();
        let login = (!self.name.is_empty()).then(|| (self.name.clone(), self.password.clone()));
        (self.on && !self.at.trim().is_empty()).then_some(Own { socks: self.socks, host, port, login })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Share {
    /// Uploads only while it downloads.
    Never,
    /// Until as much was given as the ratio says.
    Ratio,
    Forever,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encrypt {
    Off,
    Prefer,
    Require,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            dest: sys::place(Place::Downloads),
            max_files: 3,
            conns_per_file: 6,
            proxy_conns: 48,
            proxy_mode: ProxyMode::Auto,
            proxy_torrents: true,
            proxy_alone: false,
            completed_folder: true,
            limit: 0,
            custom_limit: 750 * 1024,
            snail: false,
            paused: false,
            theme: "dark".into(),
            skin: "blue".into(),
            tray: true,
            start_hidden: true,
            order: Order::default(),
            pick_order: Order { by: SortBy::Name, desc: false, group: true },
            sort: Sort::default(),
            pane: 206,
            pane_open: true,
            video_dest: sys::place(Place::Videos),
            max_videos: 2,
            videos_paused: false,
            video_quality: Quality::Lines(1080),
            video_sound: Quality::M4a,
            video_voice: None,
            video_sponsors: Sponsors::Keep,
            video_cover: true,
            video_subs: None,
            video_folder: true,
            video_common: true,
            login: false,
            browser: String::new(),
            file_dest: sys::place(Place::Downloads),
            hub_dest: None,
            recent: vec![],
            max_downloads: 3,
            conns_per_download: 8,
            downloads_paused: false,
            torrent_dest: sys::place(Place::Downloads),
            max_torrents: 3,
            torrents_paused: false,
            share: Share::Never,
            share_ratio: 100,
            upload_limit: 0,
            torrent_port: 0,
            torrent_upnp: true,
            torrent_dht: true,
            torrent_pex: true,
            torrent_lan: true,
            torrent_utp: true,
            encrypt: Encrypt::Prefer,
            torrent_conns: 150,
            torrent_public: true,
            torrent_trackers: String::new(),
            watch_folder: None,
            watch_quiet: false,
            torrent_tidy: false,
            torrent_asked: false,
            extract: false,
            own_proxy: OwnProxy::default(),
            after_command: String::new(),
            tidy_days: 0,
            kept: BTreeSet::new(),
            convert: Formats { video: Format::Mp4, sound: Format::Mp3, picture: Format::Jpg },
            zoom: 100,
            updates: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Active,
    Paused,
    Checking,
    Done,
    Failed,
}

/// One download: what was added from one link.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Op {
    pub id: u64,
    pub title: String,
    /// The folder link it came from; `None` for a single-file link.
    #[serde(default)]
    pub share: Option<String>,
}

/// Puts files saved before Demuse kept downloads apart into one for each link.
/// Returns whether there were any.
pub fn sort_out(entries: &mut [Entry], ops: &mut Vec<Op>, dest: &Path) -> bool {
    let known: HashSet<u64> = ops.iter().map(|o| o.id).collect();
    let mut next = entries.iter().map(|e| e.op).chain(known.iter().copied()).max().unwrap_or(0) + 1;
    let mut new: HashMap<String, (u64, PathBuf)> = HashMap::new();
    let mut any = false;
    for e in entries.iter_mut().filter(|e| !known.contains(&e.op)) {
        any = true;
        let folder = e.part.parent().unwrap_or(Path::new(""));
        match e.folder.as_ref().and_then(|f| new.get_mut(f)) {
            Some((id, common)) => {
                e.op = *id;
                while !folder.starts_with(&*common) && common.pop() {}
            }
            None => {
                e.op = next;
                next += 1;
                ops.push(Op { id: e.op, title: e.name.clone(), share: e.folder.clone() });
                if let Some(f) = &e.folder {
                    new.insert(f.clone(), (e.op, folder.into()));
                }
            }
        }
    }
    // A link's files are all in a folder named like it.
    for (id, common) in new.into_values() {
        let top = common.strip_prefix(dest).ok().and_then(|p| p.iter().next()).or(common.file_name());
        if let (Some(t), Some(o)) = (top, ops.iter_mut().find(|o| o.id == id)) {
            o.title = t.to_string_lossy().into_owned();
        }
    }
    any
}

/// One queued file, as saved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    /// The download it's part of.
    #[serde(default)]
    pub op: u64,
    pub name: String,
    pub size: u64,
    pub handle: String,
    pub folder: Option<String>,
    #[serde(serialize_with = "key_out", deserialize_with = "key_in")]
    pub key: FileKey,
    /// Where it's downloaded to, and where it goes once checked.
    pub part: PathBuf,
    pub target: PathBuf,
    pub status: Status,
    #[serde(default)]
    pub error: Option<String>,
    /// Last known progress, for showing files that aren't open.
    #[serde(default)]
    pub done: u64,
    /// Goes before every file that isn't.
    #[serde(default)]
    pub high: bool,
    /// When it was last changed, in Unix time; 0 if MEGA doesn't know, `None`
    /// if it hasn't been asked.
    #[serde(default)]
    pub time: Option<u64>,
    /// It was an archive; `target` is the folder that came out of it.
    #[serde(default)]
    pub extracted: bool,
    /// When it was added and when it finished, in Unix time; 0 if unknown.
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub finished: u64,
    /// How long it was being downloaded, in milliseconds; 0 if unknown.
    #[serde(default)]
    pub took: u64,
}

fn key_out<S: Serializer>(k: &FileKey, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&to_b64(&k.to_bytes()))
}

fn key_in<'de, D: Deserializer<'de>>(d: D) -> Result<FileKey, D::Error> {
    let s = String::deserialize(d)?;
    b64(&s).and_then(|b| FileKey::from_bytes(&b)).ok_or_else(|| serde::de::Error::custom("bad key"))
}

#[derive(Clone, Debug)]
pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    pub fn open(dir: PathBuf) -> io::Result<Store> {
        fs::create_dir_all(dir.join("progress"))?;
        // The queue holds decryption keys; keep it to this user.
        sys::lock_up(&dir);
        Ok(Store { dir })
    }

    pub fn default_dir() -> PathBuf {
        if let Some(d) = std::env::var_os("DEMUSE_DATA") {
            return d.into();
        }
        sys::data().join("demuse")
    }

    /// Replaces a file in one step, so a crash leaves the old or the new one.
    pub fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let path = self.dir.join(name);
        let tmp = path.with_extension("tmp");
        // Some of it is nobody else's business.
        let mut f = sys::private(fs::OpenOptions::new().write(true).create(true).truncate(true)).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        sys::rename(&tmp, &path)
    }

    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.dir.join(name)).ok()
    }

    /// The settings. What can't be read of them goes back to its default, and
    /// the rest stays.
    pub fn settings(&self) -> Settings {
        let Some(data) = self.read("settings.json") else { return Settings::default() };
        if let Ok(s) = serde_json::from_slice(&data) {
            return s;
        }
        let _ = fs::copy(self.dir.join("settings.json"), self.dir.join("settings.json.broken"));
        let Ok(serde_json::Value::Object(saved)) = serde_json::from_slice(&data) else { return Settings::default() };
        let good = saved.into_iter().filter(|(k, v)| {
            serde_json::from_value::<Settings>(serde_json::Value::Object([(k.clone(), v.clone())].into_iter().collect())).is_ok()
        }).collect();
        serde_json::from_value(serde_json::Value::Object(good)).unwrap_or_default()
    }

    /// Parses a saved file; one that can't be read is set aside, not lost.
    pub fn load<T: serde::de::DeserializeOwned>(&self, name: &str) -> Option<T> {
        let data = self.read(name)?;
        match serde_json::from_slice(&data) {
            Ok(v) => Some(v),
            Err(_) => {
                let _ = fs::rename(self.dir.join(name), self.dir.join(format!("{name}.broken")));
                None
            }
        }
    }

    pub fn save_progress(&self, id: u64, bits: &[u8]) -> io::Result<()> {
        self.write(&format!("progress/{id}.bits"), bits)
    }

    pub fn progress(&self, id: u64) -> Option<Vec<u8>> {
        self.read(&format!("progress/{id}.bits"))
    }

    /// Removes progress left behind by files no longer in the list.
    pub fn tidy(&self, ids: &[u64]) {
        for f in fs::read_dir(self.dir.join("progress")).into_iter().flatten().flatten() {
            let path = f.path();
            let id = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok());
            if !id.is_some_and(|i| ids.contains(&i)) {
                let _ = fs::remove_file(path);
            }
        }
    }

    pub fn drop_progress(&self, id: u64) {
        let _ = fs::remove_file(self.dir.join(format!("progress/{id}.bits")));
    }
}

/// A name that's safe on any file system, NTFS drives included.
pub fn safe_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches('.').to_string();
    // Windows takes these for devices, whatever comes after a dot.
    let first = s.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    if cfg!(windows) && (matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL") || first.len() == 4 && (first.starts_with("COM") || first.starts_with("LPT")) && first.ends_with(|c: char| c.is_ascii_digit())) {
        s.insert(0, '_');
    }
    if s.is_empty() || s == "." || s == ".." {
        return "unnamed".into();
    }
    // Leave room within 255 bytes for ".part" and " (2)", keeping the extension.
    const MAX: usize = 235;
    if s.len() > MAX {
        let ext = Path::new(&s).extension().and_then(|e| e.to_str()).filter(|e| e.len() < 12).map(|e| format!(".{e}")).unwrap_or_default();
        let mut n = MAX - ext.len();
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
        s += &ext;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_bad_setting_doesnt_cost_the_others() {
        let dir = std::env::temp_dir().join(format!("demuse-set-{}", std::process::id()));
        let s = Store::open(dir.clone()).unwrap();
        // The second one is there twice, which is fine by JSON but not by us.
        s.write("settings.json", br#"{"zoom":1.5,"skin":"cherry","skin":"plum","own_proxy":{"on":true,"at":"a:1"},"max_files":3}"#).unwrap();
        let got = s.settings();
        assert!(got.zoom == 100 && got.skin == "plum" && got.own_proxy.on && got.own_proxy.at == "a:1" && got.max_files == 3);
        s.write("settings.json", b"{\"skin\":").unwrap();
        assert_eq!(s.settings().skin, Settings::default().skin);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_lists_get_a_download_for_each_link() {
        let e = |id, share: Option<&str>, part: &str| Entry {
            id, op: 0, name: format!("{id}.bin"), size: 1, handle: id.to_string(), folder: share.map(String::from),
            key: FileKey::from_bytes(&[0; 32]).unwrap(), part: part.into(), target: "/x".into(), status: Status::Done,
            error: None, done: 1, high: false, time: None, extracted: false, added: 0, finished: 0, took: 0,
        };
        let mut l = [e(1, Some("s"), "/d/One/Sub/1.part"), e(2, None, "/d/2.part"), e(3, Some("s"), "/d/One/Sub/3.part"), e(4, Some("t"), "/old/Two/a/4.part"), e(5, Some("t"), "/old/Two/b/5.part"), e(6, None, "/d/6.part")];
        let mut ops = vec![];
        assert!(sort_out(&mut l, &mut ops, Path::new("/d")));
        assert_eq!(l.each_ref().map(|e| e.op), [1, 2, 1, 3, 3, 4]);
        assert_eq!(ops.iter().map(|o| o.title.as_str()).collect::<Vec<_>>(), ["One", "2.bin", "Two", "6.bin"]);
        let before = ops.clone();
        assert!(!sort_out(&mut l, &mut ops, Path::new("/d")) && ops == before, "only once");
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("a/b:c?.mp4"), "a_b_c_.mp4");
        assert_eq!(safe_name(".."), "unnamed");
        assert_eq!(safe_name("dots..."), "dots");
        let long = safe_name(&format!("{}.mp4", "é".repeat(200)));
        assert!(long.len() <= 235 && long.ends_with(".mp4"));
    }
}
