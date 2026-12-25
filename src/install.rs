//! Adding Demuse to the app menu, for this user only.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const ICON: &str = include_str!("../assets/demuse.svg");
/// A desktop that's already running only looks in icon folders that were there
/// when it started, and some lack the one for SVGs.
const PNGS: [(u32, &[u8]); 3] = [(32, include_bytes!("../assets/demuse-32.png")), (48, include_bytes!("../assets/demuse-48.png")), (128, include_bytes!("../assets/demuse-128.png"))];

fn home(p: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(p)
}

fn files() -> [PathBuf; 3] {
    [home(".local/bin/demuse"), home(".local/share/applications/demuse.desktop"), home(".local/share/icons/hicolor/scalable/apps/demuse.svg")]
}

fn png(size: u32) -> PathBuf {
    home(&format!(".local/share/icons/hicolor/{size}x{size}/apps/demuse.png"))
}

fn autostart_file() -> PathBuf {
    let dir = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_else(|| home(".config"));
    dir.join("autostart/demuse.desktop")
}

/// Whether Demuse starts at login. The desktop's own settings can change it too.
pub fn autostart() -> bool {
    fs::read_to_string(autostart_file()).is_ok_and(|t| !t.lines().any(|l| l.trim() == "Hidden=true"))
}

pub fn set_autostart(on: bool, hidden: bool) -> io::Result<()> {
    let f = autostart_file();
    if !on {
        return gone(&f);
    }
    let [bin, ..] = files();
    let bin = if bin.exists() { bin } else { std::env::current_exe()? };
    fs::create_dir_all(f.parent().expect("has a folder"))?;
    fs::write(
        f,
        format!(
            "[Desktop Entry]\nType=Application\nName=Demuse\nComment=Download files, torrents, videos and MEGA folders\nExec=\"{}\"{}\nIcon=demuse\nTerminal=false\n",
            bin.display(),
            if hidden { " --hidden" } else { "" }
        ),
    )
}

/// What a torrent program opens: magnet links and torrent files.
const TORRENTS: [&str; 2] = ["x-scheme-handler/magnet", "application/x-bittorrent"];

/// Whether the system opens torrents with Demuse. Takes a moment.
pub fn torrents_open_here() -> bool {
    TORRENTS.iter().all(|t| {
        let o = std::process::Command::new("xdg-mime").args(["query", "default", t]).output();
        o.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "demuse.desktop")
    })
}

/// Whether that was really chosen. A system without any other program for
/// torrents takes Demuse without having been asked.
pub fn torrents_chosen() -> bool {
    let dir = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_else(|| home(".config"));
    let all = fs::read_to_string(dir.join("mimeapps.list")).unwrap_or_default();
    let mut chosen = all.lines().map(str::trim).skip_while(|l| *l != "[Default Applications]").skip(1).take_while(|l| !l.starts_with('['));
    chosen.any(|l| l.strip_prefix(TORRENTS[0]).and_then(|l| l.trim_start().strip_prefix('=')).is_some_and(|l| l.trim().starts_with("demuse.desktop")))
}

/// Has the system open torrents with Demuse from now on.
pub fn open_torrents_here() -> Result<(), String> {
    let [_, entry, _] = files();
    if !entry.exists() {
        return Err("Demuse has to be in the app menu for this. Run “demuse install” first.".into());
    }
    let o = std::process::Command::new("xdg-mime").args(["default", "demuse.desktop"]).args(TORRENTS).output().map_err(|e| format!("The system's settings can't be changed: {e}"))?;
    if o.status.success() && torrents_open_here() { Ok(()) } else { Err("The system didn't take the change. Its own settings have default programs too.".into()) }
}

/// Deletes a file that may not be there.
fn gone(f: &Path) -> io::Result<()> {
    match fs::remove_file(f) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Where the program is once it's installed.
pub fn place() -> Option<PathBuf> {
    let [bin, ..] = files();
    bin.is_file().then_some(bin)
}

/// Takes the place of the one that's there, which may be running. This is how
/// an older Demuse installs a newer one.
pub fn over(_: &Path) -> io::Result<()> {
    install()
}

pub fn install() -> io::Result<()> {
    let [bin, entry, icon] = files();
    for f in [&bin, &entry, &icon] {
        fs::create_dir_all(f.parent().expect("has a folder"))?;
    }
    let me = std::env::current_exe()?;
    if me != bin {
        // Through a new file, so a running Demuse can be replaced.
        let tmp = bin.with_extension("new");
        fs::copy(me, &tmp)?;
        fs::rename(tmp, &bin)?;
    }
    fs::write(icon, ICON)?;
    for (size, data) in PNGS {
        let f = png(size);
        fs::create_dir_all(f.parent().expect("has a folder"))?;
        fs::write(f, data)?;
    }
    fs::write(
        entry,
        format!(
            "[Desktop Entry]\nType=Application\nName=Demuse\nGenericName=Download Manager\nComment=Download files, torrents, videos and MEGA folders\nExec=\"{}\" %u\nIcon=demuse\nTerminal=false\nCategories=Network;FileTransfer;\nMimeType={};\nStartupWMClass=demuse\n",
            bin.display(),
            TORRENTS.join(";")
        ),
    )?;
    // For the extension.
    let helper = crate::browser::place();
    fs::create_dir_all(helper.parent().expect("has a folder"))?;
    fs::write(helper, crate::browser::manifest(&bin))?;
    // So that it's offered for torrents; not every desktop has or needs this.
    let _ = std::process::Command::new("update-desktop-database").arg(home(".local/share/applications")).stderr(std::process::Stdio::null()).status();
    // KDE remembers icons it couldn't find; this is its signal to look again.
    let _ = std::process::Command::new("dbus-send")
        .args(["--session", "--type=signal", "/KIconLoader", "org.kde.KIconLoader.iconChanged", "int32:0"])
        .status();
    println!("Installed. Find Demuse in your app menu, or run: demuse");
    if !crate::video::ytdlp::Tools::default().missing().is_empty() {
        println!("For videos, run this as well:\n  {}", crate::sys::install());
    }
    Ok(())
}

/// Removes the program; the download list and settings stay.
pub fn uninstall() -> io::Result<()> {
    for f in files().into_iter().chain(PNGS.map(|(size, _)| png(size))).chain([autostart_file()]).chain([crate::browser::place()]) {
        gone(&f)?;
    }
    println!("Removed. Your list and settings are still in {}", crate::engine::store::Store::default_dir().display());
    Ok(())
}
