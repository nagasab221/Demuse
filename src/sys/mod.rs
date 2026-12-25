//! What Linux and Windows do in different ways. Both sides have the same
//! functions; the rest of Demuse doesn't know which one it's on.

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
pub use linux::*;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use windows::*;

use std::path::PathBuf;

/// A point in time by the clock on the wall.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Local {
    pub year: i32,
    /// From 1.
    pub month: u32,
    pub day: u32,
    /// Of the year, from 0.
    pub yday: i32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

impl Local {
    fn of(t: &libc::tm) -> Local {
        Local { year: t.tm_year + 1900, month: t.tm_mon.clamp(0, 11) as u32 + 1, day: t.tm_mday as u32, yday: t.tm_yday, hour: t.tm_hour as u32, min: t.tm_min as u32, sec: t.tm_sec as u32 }
    }
}

/// Folders that the system has for everyone.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Place {
    Downloads,
    Videos,
    Music,
    Pictures,
    Documents,
    Desktop,
}

impl Place {
    pub const ALL: [Place; 6] = [Place::Downloads, Place::Videos, Place::Music, Place::Pictures, Place::Documents, Place::Desktop];
}

/// The folder for one of those.
pub fn place(p: Place) -> PathBuf {
    known(p).unwrap_or_else(|| home().unwrap_or_else(std::env::temp_dir).join(format!("{p:?}")))
}

/// Where this program is. On Linux, one that was replaced while it runs is said
/// to be deleted; the new one has its name.
pub fn me() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")).map_or(exe.clone(), PathBuf::from))
}

/// Where a program is, if it's anywhere: with Demuse, or where the system
/// looks for them.
pub fn program(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = own_tools().into_iter().chain(std::env::split_paths(&path)).collect();
    names.iter().find_map(|n| dirs.iter().map(|d| d.join(format!("{n}{}", std::env::consts::EXE_SUFFIX))).find(|p| p.is_file()))
}
