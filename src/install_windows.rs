//! What Windows knows about Demuse: whether it starts at sign-in, and that it
//! can open torrents. The files themselves are up to the installer.

use crate::sys::{self, reg};
use std::io;
use std::path::{Path, PathBuf};

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Where the Task Manager notes what was switched off there.
const ALLOWED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
const CLASSES: &str = "Software\\Classes";
const APP: &str = "Software\\Demuse";
const FILE: &str = "Demuse.Torrent";
const LINK: &str = "Demuse.Magnet";

fn me() -> io::Result<String> {
    Ok(std::env::current_exe()?.display().to_string())
}

/// Whether Demuse starts at sign-in. Windows' own settings can change it too.
pub fn autostart() -> bool {
    let off = reg::bytes(reg::HKEY_CURRENT_USER, ALLOWED, "Demuse").is_some_and(|b| b.first().is_some_and(|b| b & 1 == 1));
    !off && reg::text(reg::HKEY_CURRENT_USER, RUN, "Demuse").is_some()
}

pub fn set_autostart(on: bool, hidden: bool) -> io::Result<()> {
    reg::remove(ALLOWED, "Demuse")?;
    if !on {
        return reg::remove(RUN, "Demuse");
    }
    reg::set(RUN, "Demuse", &format!("\"{}\"{}", me()?, if hidden { " --hidden" } else { "" }))
}

/// Whether the system opens torrents with Demuse.
pub fn torrents_open_here() -> bool {
    sys::handler(".torrent").as_deref() == Some(FILE) && sys::handler("magnet").as_deref() == Some(LINK)
}

/// Whether that was really chosen: it never happens by itself here.
pub fn torrents_chosen() -> bool {
    torrents_open_here()
}

/// Has the system open torrents with Demuse from now on. If another program
/// does so already, only the user can change it, in Windows' settings.
pub fn open_torrents_here() -> Result<(), String> {
    let set = || -> io::Result<()> {
        register()?;
        reg::set(&format!("{CLASSES}\\.torrent"), "", FILE)?;
        scheme("magnet")
    };
    set().map_err(|e| format!("Windows' settings can't be changed: {e}"))?;
    sys::associations_changed();
    if torrents_open_here() {
        return Ok(());
    }
    if sys::open_settings("ms-settings:defaultapps?registeredAppUser=Demuse") || sys::open_settings("ms-settings:defaultapps") {
        Err("Windows only lets you change this yourself. In the settings that have just opened, pick Demuse for .torrent and MAGNET.".into())
    } else {
        Err("Pick Demuse for .torrent and MAGNET in Windows' settings, under Default apps.".into())
    }
}

/// Has a kind of link opened with Demuse.
fn scheme(name: &str) -> io::Result<()> {
    let key = format!("{CLASSES}\\{name}");
    let me = me()?;
    reg::set(&key, "", "URL:Magnet link")?;
    reg::set(&key, "URL Protocol", "")?;
    reg::set(&format!("{key}\\DefaultIcon"), "", &format!("\"{me}\",0"))?;
    reg::set(&format!("{key}\\shell\\open\\command"), "", &format!("\"{me}\" \"%1\""))
}

/// Tells Windows that Demuse can open torrents, without making it do so.
pub fn register() -> io::Result<()> {
    let me = me()?;
    let icon = format!("\"{me}\",0");
    let file = format!("{CLASSES}\\{FILE}");
    reg::set(&file, "", "Torrent")?;
    reg::set(&format!("{file}\\DefaultIcon"), "", &icon)?;
    reg::set(&format!("{file}\\shell\\open\\command"), "", &format!("\"{me}\" \"%1\""))?;
    scheme(LINK)?;
    reg::set(&format!("{CLASSES}\\.torrent\\OpenWithProgids"), FILE, "")?;
    let can = format!("{APP}\\Capabilities");
    reg::set(&can, "ApplicationName", "Demuse")?;
    reg::set(&can, "ApplicationDescription", "Download files, torrents, videos and MEGA folders")?;
    reg::set(&can, "ApplicationIcon", &icon)?;
    reg::set(&format!("{can}\\FileAssociations"), ".torrent", FILE)?;
    reg::set(&format!("{can}\\UrlAssociations"), "magnet", LINK)?;
    reg::set("Software\\RegisteredApplications", "Demuse", &can)?;
    // For the extension.
    let helper = helper().ok_or(io::ErrorKind::NotFound)?;
    std::fs::write(&helper, crate::browser::manifest(&std::env::current_exe()?))?;
    reg::set(FIREFOX, "", &helper.display().to_string())?;
    sys::associations_changed();
    Ok(())
}

const FIREFOX: &str = "Software\\Mozilla\\NativeMessagingHosts\\demuse";

/// What tells Firefox where Demuse is.
fn helper() -> Option<std::path::PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("firefox.json"))
}

/// Takes all of that back.
pub fn unregister() -> io::Result<()> {
    let ours = |key: &str| reg::text(reg::HKEY_CURRENT_USER, key, "").is_some_and(|v| v == FILE || v.to_lowercase().contains("demuse.exe"));
    let _ = set_autostart(false, false);
    if ours(&format!("{CLASSES}\\.torrent")) {
        reg::remove(&format!("{CLASSES}\\.torrent"), "")?;
    }
    if ours(&format!("{CLASSES}\\magnet\\shell\\open\\command")) {
        reg::remove_key(&format!("{CLASSES}\\magnet"))?;
    }
    reg::remove(&format!("{CLASSES}\\.torrent\\OpenWithProgids"), FILE)?;
    for k in [format!("{CLASSES}\\{FILE}"), format!("{CLASSES}\\{LINK}"), APP.into()] {
        reg::remove_key(&k)?;
    }
    reg::remove("Software\\RegisteredApplications", "Demuse")?;
    reg::remove_key(FIREFOX)?;
    if let Some(h) = helper() {
        let _ = std::fs::remove_file(h);
    }
    sys::associations_changed();
    Ok(())
}

/// What the installer notes about itself.
const ENTRY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Demuse";

/// Where the program is, if the installer put it there.
pub fn place() -> Option<PathBuf> {
    let dir = PathBuf::from(reg::text(reg::HKEY_CURRENT_USER, ENTRY, "InstallLocation")?);
    Some(dir.join("demuse.exe")).filter(|f| f.is_file())
}

/// Takes the place of the one that's there. That one may be running: then it
/// can't be replaced or deleted, but it can be renamed. This is how an older
/// Demuse installs a newer one.
pub fn over(to: &Path) -> io::Result<()> {
    let dir = to.parent().ok_or(io::ErrorKind::NotFound)?;
    sweep(dir);
    let (new, old) = (dir.join("demuse-new.exe"), dir.join(format!("demuse-old-{}.exe", std::process::id())));
    std::fs::copy(std::env::current_exe()?, &new)?;
    sys::rename(to, &old)?;
    if let Err(e) = sys::rename(&new, to) {
        let _ = sys::rename(&old, to);
        return Err(e);
    }
    let _ = std::fs::remove_file(old);
    // What it tells Windows depends on where it is.
    sys::quiet(std::process::Command::new(to).arg("install")).status()?;
    reg::set(ENTRY, "DisplayVersion", env!("CARGO_PKG_VERSION"))
}

/// Deletes what updates left behind.
pub fn sweep(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().to_lowercase();
        if name == "demuse-new.exe" || name.starts_with("demuse-old-") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

pub fn install() -> io::Result<()> {
    register()
}

pub fn uninstall() -> io::Result<()> {
    unregister()
}
