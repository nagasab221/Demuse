//! Logins from the browser that's already logged in, for sites that want one.
//! yt-dlp knows how each browser keeps them; Demuse only says which to ask.

use crate::sys;
use crate::web::http::Jar;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

struct Kind {
    key: &'static str,
    name: &'static str,
    /// What yt-dlp calls its like.
    like: &'static str,
    /// Its folders, below the home folder, or on Windows its AppData.
    roots: &'static [&'static str],
}

/// Windows keeps them in one of two folders.
#[cfg(windows)]
const KINDS: [Kind; 11] = [
    Kind { key: "firefox", name: "Firefox", like: "firefox", roots: &["Roaming/Mozilla/Firefox"] },
    Kind { key: "librewolf", name: "LibreWolf", like: "firefox", roots: &["Roaming/librewolf"] },
    Kind { key: "zen", name: "Zen", like: "firefox", roots: &["Roaming/zen"] },
    Kind { key: "waterfox", name: "Waterfox", like: "firefox", roots: &["Roaming/Waterfox"] },
    Kind { key: "floorp", name: "Floorp", like: "firefox", roots: &["Roaming/Floorp"] },
    Kind { key: "chrome", name: "Chrome", like: "chrome", roots: &["Local/Google/Chrome/User Data"] },
    Kind { key: "brave", name: "Brave", like: "brave", roots: &["Local/BraveSoftware/Brave-Browser/User Data"] },
    Kind { key: "chromium", name: "Chromium", like: "chromium", roots: &["Local/Chromium/User Data"] },
    Kind { key: "edge", name: "Edge", like: "edge", roots: &["Local/Microsoft/Edge/User Data"] },
    Kind { key: "vivaldi", name: "Vivaldi", like: "vivaldi", roots: &["Local/Vivaldi/User Data"] },
    Kind { key: "opera", name: "Opera", like: "opera", roots: &["Roaming/Opera Software/Opera Stable"] },
];
#[cfg(not(windows))]
const KINDS: [Kind; 13] = [
    Kind { key: "firefox", name: "Firefox", like: "firefox", roots: &[".config/mozilla/firefox", ".mozilla/firefox", ".var/app/org.mozilla.firefox/config/mozilla/firefox", ".var/app/org.mozilla.firefox/.mozilla/firefox", "snap/firefox/common/.mozilla/firefox"] },
    Kind { key: "chrome", name: "Chrome", like: "chrome", roots: &[".config/google-chrome", ".var/app/com.google.Chrome/config/google-chrome"] },
    Kind { key: "brave", name: "Brave", like: "brave", roots: &[".config/BraveSoftware/Brave-Browser", ".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser", "snap/brave/current/.config/BraveSoftware/Brave-Browser"] },
    Kind { key: "chromium", name: "Chromium", like: "chromium", roots: &[".config/chromium", ".var/app/org.chromium.Chromium/config/chromium", ".var/app/io.github.ungoogled_software.ungoogled_chromium/config/chromium", "snap/chromium/common/chromium"] },
    Kind { key: "edge", name: "Edge", like: "edge", roots: &[".config/microsoft-edge", ".var/app/com.microsoft.Edge/config/microsoft-edge"] },
    Kind { key: "vivaldi", name: "Vivaldi", like: "vivaldi", roots: &[".config/vivaldi", ".var/app/com.vivaldi.Vivaldi/config/vivaldi"] },
    Kind { key: "opera", name: "Opera", like: "opera", roots: &[".config/opera", ".var/app/com.opera.Opera/config/opera"] },
    Kind { key: "librewolf", name: "LibreWolf", like: "firefox", roots: &[".config/librewolf/librewolf", ".librewolf", ".var/app/io.gitlab.librewolf-community/.librewolf"] },
    Kind { key: "zen", name: "Zen", like: "firefox", roots: &[".config/zen", ".zen", ".var/app/app.zen_browser.zen/.zen"] },
    Kind { key: "waterfox", name: "Waterfox", like: "firefox", roots: &[".waterfox", ".var/app/net.waterfox.waterfox/.waterfox"] },
    Kind { key: "floorp", name: "Floorp", like: "firefox", roots: &[".floorp", ".var/app/one.ablaze.floorp/.floorp"] },
    Kind { key: "chrome-beta", name: "Chrome Beta", like: "chrome", roots: &[".config/google-chrome-beta"] },
    Kind { key: "chrome-dev", name: "Chrome Dev", like: "chrome", roots: &[".config/google-chrome-unstable", ".var/app/com.google.ChromeDev/config/google-chrome-unstable"] },
];

/// A browser on this computer.
#[derive(Clone, PartialEq, Debug)]
pub struct Browser {
    pub key: &'static str,
    pub name: &'static str,
    /// What yt-dlp is told.
    pub source: String,
    used: SystemTime,
}

/// The browsers that have been used here, the usual one first.
pub fn browsers() -> Vec<Browser> {
    let base = if cfg!(windows) { sys::data().parent().map(PathBuf::from) } else { sys::home() };
    base.map(|b| find(&b, &sys::usual_browser())).unwrap_or_default()
}

fn find(home: &Path, usual: &str) -> Vec<Browser> {
    let mut all: Vec<Browser> = KINDS.iter().filter_map(|k| {
        let at = k.roots.iter().filter_map(|r| {
            let root = home.join(r);
            if k.like == "firefox" {
                let p = main_profile(&fs::read_to_string(root.join("profiles.ini")).ok()?, &root)?;
                let t = changed(&p.join("cookies.sqlite"))?;
                return Some((t, p));
            }
            // Opera keeps them right there, the others in a folder per profile.
            let dirs = fs::read_dir(&root).ok()?.flatten().map(|d| d.path()).chain([root.clone()]);
            Some((dirs.flat_map(|d| [d.join("Cookies"), d.join("Network/Cookies")]).filter_map(|f| changed(&f)).max()?, root))
        });
        let (used, at) = at.max_by_key(|(t, _)| *t)?;
        Some(Browser { key: k.key, name: k.name, source: format!("{}:{}", k.like, at.display()), used })
    }).collect();
    // On Windows the others lock theirs up, so that only Firefox and its like
    // can be asked.
    let shut = |b: &Browser| cfg!(windows) && !b.source.starts_with("firefox");
    all.sort_by_key(|b| (shut(b), !usual.contains(b.key), std::cmp::Reverse(b.used)));
    all
}

fn changed(f: &Path) -> Option<SystemTime> {
    fs::metadata(f).ok().filter(|m| m.is_file())?.modified().ok()
}

/// The browser to take logins from: the one that was chosen, or the usual one.
pub fn chosen(key: &str) -> Option<Browser> {
    let all = browsers();
    all.iter().find(|b| b.key == key).or(all.first()).cloned()
}

/// Its name, for sentences.
pub fn name(key: &str) -> String {
    chosen(key).map_or("your browser".into(), |b| b.name.into())
}

/// Reads profiles.ini. What an installed Firefox uses by itself comes before
/// the older marks.
fn main_profile(ini: &str, root: &Path) -> Option<PathBuf> {
    let (mut section, mut path) = ("", None);
    let (mut install, mut marked, mut any) = (None, None, None);
    for l in ini.lines().map(str::trim) {
        if l.starts_with('[') {
            (section, path) = (l, None);
        } else if let Some((k, v)) = l.split_once('=') {
            match k {
                "Default" if section.starts_with("[Install") => install = install.or(Some(v)),
                "Path" if section.starts_with("[Profile") => (path, any) = (Some(v), any.or(Some(v))),
                "Default" if v == "1" => marked = path,
                _ => {}
            }
        }
    }
    [install, marked, any].into_iter().flatten().map(|p| root.join(p)).find(|p| p.join("cookies.sqlite").is_file())
}

/// All cookies of a browser. They stay in memory, and only for a few minutes.
pub fn cookies(ytdlp: &Path, source: &str, cancel: &AtomicBool) -> Option<Jar> {
    static KEPT: Mutex<Option<(Instant, String, Jar)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((t, s, j)) = &*kept {
        if s == source && t.elapsed() < Duration::from_secs(300) {
            return Some(j.clone());
        }
    }
    let j = export(ytdlp, source, cancel).filter(|j| !j.is_empty())?;
    *kept = Some((Instant::now(), source.into(), j.clone()));
    Some(j)
}

fn export(ytdlp: &Path, source: &str, cancel: &AtomicBool) -> Option<Jar> {
    use std::io::Write;
    // This folder is in memory and nobody else's.
    let dir = sys::private_dir().unwrap_or_else(crate::engine::store::Store::default_dir);
    let file = dir.join(format!("demuse-{:016x}", fastrand::u64(..)));
    sys::private(fs::OpenOptions::new().write(true).create_new(true)).open(&file).and_then(|mut f| f.write_all(b"# Netscape HTTP Cookie File\n")).ok()?;
    let mut c = std::process::Command::new(ytdlp);
    // Without a link it writes them down and then complains.
    c.args(["--ignore-config", "--cookies-from-browser", source, "--cookies"]).arg(&file);
    crate::video::ytdlp::ask(&mut c, cancel);
    let text = fs::read_to_string(&file);
    let _ = fs::remove_file(&file);
    Some(Jar::read(&text.ok()?))
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn finds_the_browsers_in_use() {
        let d = std::env::temp_dir().join(format!("demuse-br-{}", std::process::id()));
        let put = |f: &str, text: &str| {
            let f = d.join(f);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, text).unwrap();
        };
        let ff = ".config/mozilla/firefox";
        put(&format!("{ff}/a.default/cookies.sqlite"), "");
        put(&format!("{ff}/b.default-release/cookies.sqlite"), "");
        let ini = "[Profile0]\nName=x\nIsRelative=1\nPath=a.default\nDefault=1\n";
        assert_eq!(main_profile(ini, &d.join(ff)), Some(d.join(ff).join("a.default")));
        put(&format!("{ff}/profiles.ini"), &format!("[Install4F]\nDefault=b.default-release\nLocked=1\n{ini}"));
        put(".config/BraveSoftware/Brave-Browser/Default/Cookies", "");
        put(".config/google-chrome/Profile 1/Network/Cookies", "");
        put(".config/chromium/Default/Preferences", "");
        let keys = |usual: &str| find(&d, usual).iter().map(|b| b.key).collect::<Vec<_>>();
        assert_eq!((keys("brave-browser.desktop")[0], keys("google-chrome.desktop")[0], keys("firefox.desktop").len()), ("brave", "chrome", 3), "Chromium was never used");
        let f = find(&d, "firefox.desktop");
        assert_eq!(f[0].source, format!("firefox:{}", d.join(ff).join("b.default-release").display()));
        fs::remove_dir_all(d).unwrap();
    }
}
