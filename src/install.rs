//! Adding Demuse to the app menu, for this user only.

use std::fs;
use std::io;
use std::path::PathBuf;

const ICON: &str = include_str!("../assets/demuse.svg");

fn home(p: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(p)
}

fn files() -> [PathBuf; 3] {
    [home(".local/bin/demuse"), home(".local/share/applications/demuse.desktop"), home(".local/share/icons/hicolor/scalable/apps/demuse.svg")]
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
    fs::write(
        entry,
        format!(
            "[Desktop Entry]\nType=Application\nName=Demuse\nGenericName=MEGA downloader\nComment=Download MEGA files and folders\nExec=\"{}\" %u\nIcon=demuse\nTerminal=false\nCategories=Network;FileTransfer;\nStartupWMClass=demuse\n",
            bin.display()
        ),
    )?;
    println!("Installed. Find Demuse in your app menu, or run: demuse");
    Ok(())
}

/// Removes the program; the download list and settings stay.
pub fn uninstall() -> io::Result<()> {
    for f in files() {
        match fs::remove_file(f) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    println!("Removed. Your list and settings are still in {}", crate::engine::store::Store::default_dir().display());
    Ok(())
}
