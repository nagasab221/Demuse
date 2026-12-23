//! Puts files in the trash the way every Linux desktop does, or into Windows'
//! Recycle Bin, so that they can be brought back from there.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub use crate::sys::recycle as put;
#[cfg(not(windows))]
pub use desktop::put;

#[cfg(not(windows))]
mod desktop {
    use std::ffi::OsStr;
    use std::fs;
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::{Path, PathBuf};

    /// Moves a file or folder to the trash of the drive that it's on.
    pub fn put(what: &Path) -> io::Result<()> {
        let home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
        put_in(what, home.map(|h| h.join("Trash")))
    }

    pub(super) fn put_in(what: &Path, home: Option<PathBuf>) -> io::Result<()> {
        let odd = || io::Error::new(io::ErrorKind::InvalidInput, "that can't go to the trash");
        let (parent, name) = (what.parent().ok_or_else(odd)?.canonicalize()?, what.file_name().ok_or_else(odd)?);
        let at = parent.join(name);
        let dev = fs::symlink_metadata(&at)?.dev();
        if fs::metadata(&parent)?.dev() != dev {
            return Err(odd()); // a drive itself
        }
        let mut trash = None;
        if let Some(h) = home {
            private(&h)?;
            if fs::metadata(&h)?.dev() == dev {
                trash = Some((h, at.clone()));
            }
        }
        let (trash, says) = match trash {
            Some(t) => t,
            None => {
                // Another drive has a trash of its own at its top.
                let top = parent.ancestors().take_while(|d| fs::metadata(d).is_ok_and(|m| m.dev() == dev)).last().ok_or_else(odd)?;
                let uid = unsafe { libc::getuid() };
                let shared = top.join(".Trash");
                let good = fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0);
                let t = if good { shared.join(uid.to_string()) } else { top.join(format!(".Trash-{uid}")) };
                private(&t)?;
                (t, at.strip_prefix(top).map_err(|_| odd())?.to_path_buf())
            }
        };
        let (files, info) = (trash.join("files"), trash.join("info"));
        private(&files)?;
        private(&info)?;
        let words = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", escaped(says.as_os_str()), crate::fmt::stamp(crate::now()));
        for n in 1.. {
            let called = if n == 1 { name.to_os_string() } else { numbered(name, n) };
            let mut note = called.clone();
            note.push(".trashinfo");
            let note = info.join(note);
            // Whoever makes the note has the name.
            let mut f = match fs::OpenOptions::new().write(true).create_new(true).open(&note) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            let to = files.join(&called);
            if fs::symlink_metadata(&to).is_ok() {
                let _ = fs::remove_file(&note);
                continue;
            }
            let done = f.write_all(words.as_bytes()).and_then(|_| fs::rename(&at, &to));
            if done.is_err() {
                let _ = fs::remove_file(&note);
            }
            return done;
        }
        unreachable!()
    }

    fn private(d: &Path) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(d)
    }

    /// `film.mkv` as `film 2.mkv`; long names lose some of their middle.
    fn numbered(name: &OsStr, n: usize) -> std::ffi::OsString {
        let p = Path::new(name);
        let (mut stem, ext) = (p.file_stem().unwrap_or(name).to_string_lossy().into_owned(), p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default());
        while stem.len() + ext.len() > 230 && stem.pop().is_some() {}
        format!("{stem} {n}{ext}").into()
    }

    fn escaped(p: &OsStr) -> String {
        p.as_bytes().iter().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(b) { (*b as char).to_string() } else { format!("%{b:02X}") }).collect()
    }
}

/// Folders in place of what's in them, wherever nothing else is. `may` says
/// which folders can go.
pub fn gather(all: Vec<PathBuf>, may: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut left: HashSet<PathBuf> = all.into_iter().filter(|p| fs::symlink_metadata(p).is_ok()).collect();
    let mut kept: HashSet<PathBuf> = HashSet::new();
    loop {
        let mut by: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for d in left.iter().filter_map(|p| p.parent()).filter(|d| !kept.contains(*d)) {
            *by.entry(d.into()).or_default() += 1;
        }
        // The deepest first, as those above depend on it.
        let Some((d, _)) = by.into_iter().max_by_key(|(d, _)| d.components().count()) else { break };
        let whole = may(&d) && fs::read_dir(&d).is_ok_and(|mut r| r.all(|e| e.is_ok_and(|e| left.contains(&e.path()))));
        if whole {
            left.retain(|p| p.parent() != Some(&d));
            left.insert(d);
        } else {
            kept.insert(d);
        }
    }
    let mut out: Vec<_> = left.into_iter().collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    use super::desktop::put_in;
    use super::*;

    fn place(name: &str) -> PathBuf {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("demuse-trash-{name}-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(not(windows))]
    #[test]
    fn goes_where_it_can_be_found_again() {
        let d = place("put");
        let t = d.join("T");
        let f = d.join("ä film.mkv");
        for body in ["one", "two"] {
            fs::write(&f, body).unwrap();
            put_in(&f, Some(t.clone())).unwrap();
            assert!(!f.exists());
        }
        assert_eq!(fs::read_to_string(t.join("files/ä film.mkv")).unwrap(), "one");
        assert_eq!(fs::read_to_string(t.join("files/ä film 2.mkv")).unwrap(), "two");
        let note = fs::read_to_string(t.join("info/ä film 2.mkv.trashinfo")).unwrap();
        assert!(note.starts_with(&format!("[Trash Info]\nPath={}/%C3%A4%20film.mkv\nDeletionDate=20", d.display())), "{note}");
        assert!(put_in(&d.join("none"), Some(t.clone())).is_err());
        assert_eq!(fs::read_dir(t.join("info")).unwrap().count(), 2, "no notes about nothing");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn whole_folders_go_as_one() {
        let d = &place("gather");
        for f in ["a/x/1", "a/x/2", "a/3", "b/4", "b/mine"] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), "").unwrap();
        }
        let ours = |v: &[&str]| v.iter().map(|f| d.join(f)).collect::<Vec<_>>();
        let below = |p: &Path| p.starts_with(d) && p != d;
        assert_eq!(gather(ours(&["a/x/1", "a/x/2", "a/3", "b/4", "gone"]), &below), ours(&["a", "b/4"]));
        assert_eq!(gather(ours(&["a/x/1", "a/x/2"]), &|p| p != d.join("a/x")), ours(&["a/x/1", "a/x/2"]));
        fs::remove_dir_all(d).unwrap();
    }
}
