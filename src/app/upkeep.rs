//! Looks after what has finished: whether its files are still there, moving
//! them to the trash, and taking old ones off the list.

use super::cards::{lines, Card, Cards};
use super::*;
use crate::{sys, trash};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;
use std::time::Instant;

/// Which finished downloads aren't where they were put any more.
#[derive(Default, Clone)]
pub struct Seen(Arc<Mutex<Look>>);

#[derive(Default)]
struct Look {
    gone: HashSet<(Side, u64)>,
    /// When it last looked, and whether it still does.
    at: Option<Instant>,
    busy: bool,
}

impl Seen {
    fn lock(&self) -> MutexGuard<'_, Look> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Notes on every card what's known, and looks again now and then. That
    /// happens aside, as a drive may have to wake up first.
    pub fn mark(&self, all: &mut [Cards; 4], torrents: &Arc<Torrents>, window: &Arc<Mutex<Option<egui::Context>>>) {
        let mut s = self.lock();
        for r in all.iter_mut().flat_map(|c| &mut c.rows).filter(|r| r.is(Status::Done)) {
            r.gone = s.gone.contains(&(r.side, r.id));
        }
        if s.busy || s.at.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return;
        }
        s.busy = true;
        let ask: Vec<(Side, u64, Option<PathBuf>)> = all.iter().flat_map(|c| &c.rows).filter(|r| r.is(Status::Done) && r.extracting().is_none()).map(|r| (r.side, r.id, r.target.clone())).collect();
        let (me, torrents, window) = (self.clone(), torrents.clone(), window.clone());
        crate::engine::spawn("seen", move || {
            let missing = |p: &Path| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            let gone: HashSet<_> = ask.into_iter().filter(|(side, id, at)| at.clone().or_else(|| if *side == Side::Torrents { torrents.target(*id) } else { None }).is_some_and(|p| missing(&p))).map(|x| (x.0, x.1)).collect();
            let mut s = me.lock();
            let new = s.gone != gone;
            (s.gone, s.at, s.busy) = (gone, Some(Instant::now()), false);
            drop(s);
            if let (true, Some(c)) = (new, &*window.lock().unwrap_or_else(|p| p.into_inner())) {
                c.request_repaint();
            }
        });
    }
}

/// What's to go to the trash together: downloads and their files.
#[derive(Clone)]
pub struct Rubbish {
    side: Side,
    ids: Vec<u64>,
    files: Vec<PathBuf>,
    /// Folders may only go from here on down.
    below: Option<PathBuf>,
}

impl App {
    /// Finds out what belongs to these.
    pub(super) fn rubbish(&self, rows: &[&Card]) -> Vec<Rubbish> {
        let mut out: Vec<(Option<u64>, Rubbish)> = vec![];
        for r in rows {
            let one = |files: Vec<PathBuf>, below: Option<PathBuf>| Rubbish { side: r.side, ids: vec![r.id], files, below };
            match (&r.target, &r.set) {
                (None, _) if r.side == Side::Torrents => out.push((None, one(self.torrents.own_files(r.id), Some(r.dest.clone())))),
                (Some(t), Some((set, _))) if !r.extracted => match out.iter_mut().find(|x| x.0 == Some(*set) && x.1.side == r.side) {
                    Some((_, x)) => {
                        x.ids.push(r.id);
                        let near = t.parent().unwrap_or(t);
                        while x.below.as_ref().is_some_and(|b| !near.starts_with(b)) && x.below.as_mut().is_some_and(|b| b.pop()) {}
                        x.files.push(t.clone());
                    }
                    // What came as a folder can go as one.
                    None => out.push((Some(*set), one(vec![t.clone()], t.parent().map(Into::into)))),
                },
                (t, _) => out.push((None, one(t.iter().cloned().collect(), None))),
            }
        }
        out.into_iter().map(|mut x| {
            // Of one file nobody knows whether its folder was there before.
            if x.0.is_some() && x.1.files.len() < 2 {
                x.1.below = None;
            }
            x.1
        }).collect()
    }

    /// Moves the files of these to the trash, and takes them off the list.
    pub(super) fn trash(&self, all: Vec<Rubbish>) {
        let s = self.eng.with_settings(|s| s.clone());
        // These stay, whatever is or isn't in them.
        let mut stay: Vec<PathBuf> = [s.dest, s.file_dest, s.video_dest, s.torrent_dest].into_iter().chain(s.recent).chain(s.watch_folder).chain(s.hub_dest).chain(dirs()).collect();
        stay.retain(|d| d.is_absolute());
        let parts = Parts { eng: self.eng.clone(), vids: self.vids.clone(), files: self.files.clone(), torrents: self.torrents.clone(), unpacker: self.unpacker.clone(), converter: self.converter.clone() };
        crate::engine::spawn("trash", move || {
            let mut failed: Vec<String> = vec![];
            for x in all {
                let torrent = x.side == Side::Torrents;
                let may = |d: &Path| x.below.as_ref().is_some_and(|b| d.starts_with(b) && !(torrent && d == b)) && !stay.iter().any(|s| s.starts_with(d));
                let mut whole = true;
                for f in trash::gather(x.files.clone(), &may) {
                    if stay.iter().any(|s| s.starts_with(&f)) {
                        continue;
                    }
                    if let Err(e) = trash::put(&f) {
                        whole = false;
                        failed.push(format!("{}: {e}", f.file_name().unwrap_or_default().to_string_lossy()));
                    }
                }
                if whole {
                    parts.keeper(x.side).remove(&x.ids);
                }
            }
            if let Some(first) = failed.first() {
                let more = if failed.len() > 1 { format!(" ({} more couldn't either)", failed.len() - 1) } else { String::new() };
                parts.eng.notify(format!("Couldn't move this to {}: {first}{more}", sys::TRASH));
            }
        });
    }
}

fn dirs() -> Vec<PathBuf> {
    sys::home().into_iter().flat_map(|h| ["", "Downloads", "Videos", "Music", "Pictures", "Documents", "Desktop"].map(|d| h.join(d))).chain(sys::Place::ALL.map(sys::place)).collect()
}

/// Takes what has finished long ago off the list. The files stay.
pub fn tidy(p: &Parts, now: u64) {
    let (days, kept, paused) = p.eng.with_settings(|s| (s.tidy_days, s.kept.clone(), [s.downloads_paused, s.videos_paused, s.torrents_paused]));
    if days == 0 && kept.is_empty() {
        return;
    }
    let busy = p.unpacker.view();
    let mut v = p.eng.view();
    let all = [Cards::files(p.files.view(), paused[0], 60, &busy), Cards::videos(p.vids.view(), paused[1], 60), Cards::mega(&mut v, 0.0, &busy), Cards::torrents(p.torrents.view(), paused[2], 60, &busy)];
    let there: BTreeSet<String> = all.iter().flat_map(|c| &c.rows).map(Card::tag).collect();
    if kept.iter().any(|k| !there.contains(k)) {
        p.eng.set(|s| s.kept.retain(|k| there.contains(k)));
    }
    if days == 0 {
        return;
    }
    for l in lines(&all) {
        let ended = |r: &&Card| if r.finished > 0 { r.finished } else { r.added };
        let last = l.rows.iter().map(ended).max().unwrap_or(0);
        let old = last > 0 && l.rows.iter().all(|r| ended(r) > 0) && now.saturating_sub(last) > days as u64 * 86400;
        let quiet = l.finished() && !l.busy() && !l.rows.iter().any(|r| r.shares() || kept.contains(&r.tag()));
        if old && quiet {
            p.keeper(l.side()).remove(&l.rows.iter().map(|r| r.id).collect::<Vec<_>>());
        }
    }
}
