//! What's kept on disk between sessions: settings, the queue, each file's
//! progress, and proxies that worked.

use crate::mega::crypto::{b64, to_b64, FileKey};
use crate::order::{Order, SortBy};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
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
    pub proxy_mode: ProxyMode,
    pub completed_folder: bool,
    /// Bytes per second, 0 for none.
    pub limit: u64,
    pub custom_limit: u64,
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
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
        Settings {
            dest: home.join("Downloads"),
            max_files: 3,
            conns_per_file: 6,
            proxy_conns: 48,
            proxy_mode: ProxyMode::Auto,
            completed_folder: true,
            limit: 0,
            custom_limit: 750 * 1024,
            paused: false,
            theme: "dark".into(),
            skin: "blue".into(),
            tray: true,
            start_hidden: true,
            order: Order::default(),
            pick_order: Order { by: SortBy::Name, desc: false, group: true },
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

/// One queued file, as saved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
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
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        Ok(Store { dir })
    }

    pub fn default_dir() -> PathBuf {
        if let Some(d) = std::env::var_os("DEMUSE_DATA") {
            return d.into();
        }
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
            .join("demuse")
    }

    /// Replaces a file in one step, so a crash leaves the old or the new one.
    pub fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let path = self.dir.join(name);
        let tmp = path.with_extension("tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(tmp, path)
    }

    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.dir.join(name)).ok()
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
    fn names_are_made_safe() {
        assert_eq!(safe_name("a/b:c?.mp4"), "a_b_c_.mp4");
        assert_eq!(safe_name(".."), "unnamed");
        assert_eq!(safe_name("dots..."), "dots");
        let long = safe_name(&format!("{}.mp4", "é".repeat(200)));
        assert!(long.len() <= 235 && long.ends_with(".mp4"));
    }
}
