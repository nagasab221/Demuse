//! Finding files that a link holds more than once.
//!
//! Copies uploaded separately have different keys and often no fingerprint, so
//! MEGA's records alone don't show them. Equal size isn't enough either: the
//! parts of a split archive all share one, and so do some unrelated pictures.
//! So files of one size are compared by their thumbnails, and where those
//! don't settle it, by a slice of their contents. Anything still unsettled is
//! treated as a file of its own.

use super::api::{Api, RemoteFile};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};

/// What was learnt about a file's contents, as hashes.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Clue {
    pub thumb: Option<u64>,
    pub slice: Option<u64>,
}

impl Clue {
    pub fn add(&mut self, more: Clue) {
        self.thumb = more.thumb.or(self.thumb);
        self.slice = more.slice.or(self.slice);
    }
}

const BATCH: usize = 40;
/// Slices need a request each, so a huge link can't ask for endless ones.
const MAX_SLICES: usize = 800;

/// Whether two files are the same; `None` when there's nothing to tell by.
/// The strongest evidence comes first.
fn same(a: (&RemoteFile, Clue), b: (&RemoteFile, Clue)) -> Option<bool> {
    let ((f, x), (g, y)) = (a, b);
    if f.size != g.size {
        return Some(false);
    }
    if f.key == g.key {
        return Some(true);
    }
    let eq = |a: Option<u64>, b: Option<u64>| Some(a? == b?);
    f.print.zip(g.print).map(|(a, b)| a == b).or(eq(x.slice, y.slice)).or(eq(x.thumb, y.thumb))
}

fn by_size(files: &[&RemoteFile]) -> Vec<Vec<usize>> {
    let mut sizes: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate().filter(|(_, f)| f.size > 0) {
        sizes.entry(f.size).or_default().push(i);
    }
    sizes.into_values().filter(|g| g.len() > 1).collect()
}

/// For every file, the one it's a copy of, and how many files might be copies
/// but couldn't be compared. Of each set, the file with the lowest `rank` stays.
pub fn find<K: Ord>(files: &[&RemoteFile], clues: &[Clue], rank: impl Fn(usize) -> K) -> (Vec<Option<usize>>, usize) {
    let (mut of, mut unsure) = (vec![None; files.len()], 0);
    for mut g in by_size(files) {
        g.sort_by_key(|i| (rank(*i), *i));
        for (n, &i) in g.iter().enumerate() {
            let told = |j: &usize| same((files[i], clues[i]), (files[*j], clues[*j]));
            match g[..n].iter().find(|j| told(j) == Some(true)) {
                Some(&j) => of[i] = of[j].or(Some(j)),
                None => unsure += g[..n].iter().any(|j| told(j).is_none()) as usize,
            }
        }
    }
    (of, unsure)
}

/// The files that share a size with another and aren't all known to be one.
fn open(files: &[&RemoteFile], clues: &[Clue]) -> Vec<usize> {
    let (of, _) = find(files, clues, |i| i);
    let mut v: Vec<usize> = by_size(files).into_iter().filter(|g| g.iter().filter(|i| of[**i].is_none()).count() > 1).flatten().collect();
    v.sort();
    v
}

/// Runs `job` for every item on `threads` threads, passing on what they learn.
fn each<T: Sync>(items: &[T], threads: usize, cancel: &AtomicBool, clues: &mut [Clue], report: &mut dyn FnMut(&[(usize, Clue)]), job: impl Fn(&T, &Sender<Vec<(usize, Clue)>>) + Sync) {
    let (tx, rx) = channel();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads.min(items.len()) {
            let (tx, next, job) = (tx.clone(), &next, &job);
            s.spawn(move || {
                while let Some(t) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    job(t, &tx);
                }
            });
        }
        drop(tx);
        for news in rx {
            for (i, c) in &news {
                clues[*i].add(*c);
            }
            report(&news);
        }
    });
}

/// Looks for clues about every file that may be a copy. `report` gets them as
/// they arrive, by the file's place in `files`. Without `slices`, nothing is
/// fetched from the files themselves.
pub fn look(api: &Api, files: &[&RemoteFile], slices: bool, cancel: &AtomicBool, mut report: impl FnMut(&[(usize, Clue)])) {
    let mut clues = vec![Clue::default(); files.len()];
    // A second round for whatever the first one missed.
    for _ in 0..2 {
        let mut groups: HashMap<_, Vec<usize>> = HashMap::new();
        for i in open(files, &clues) {
            if let (Some((server, _)), None) = (files[i].thumb, clues[i].thumb) {
                groups.entry((&files[i].folder, server)).or_default().push(i);
            }
        }
        let batches: Vec<Vec<usize>> = groups.into_values().flat_map(|g| g.chunks(BATCH).map(<[_]>::to_vec).collect::<Vec<_>>()).collect();
        each(&batches, 12, cancel, &mut clues, &mut report, |batch, tx| {
            let want: Vec<&RemoteFile> = batch.iter().map(|i| files[*i]).collect();
            if let Ok(found) = api.thumbs(&want, cancel) {
                let _ = tx.send(batch.iter().zip(found).map(|(i, thumb)| (*i, Clue { thumb, slice: None })).collect());
            }
        });
    }
    let mut rest = open(files, &clues);
    rest.truncate(if slices { MAX_SLICES } else { 0 });
    each(&rest, 16, cancel, &mut clues, &mut report, |i, tx| {
        if let Ok(slice) = api.slice(files[*i], cancel) {
            let _ = tx.send(vec![(*i, Clue { thumb: None, slice })]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mega::crypto::FileKey;

    fn file(name: &str, size: u64, key: u8) -> RemoteFile {
        RemoteFile { handle: name.into(), folder: None, name: name.into(), path: vec![], size, key: FileKey::from_bytes(&[key; 32]).unwrap(), print: None, thumb: None, time: 0 }
    }

    fn run(files: &[RemoteFile], clues: &[Clue]) -> (Vec<Option<usize>>, usize) {
        find(&files.iter().collect::<Vec<_>>(), clues, |i| files[i].name.len())
    }

    #[test]
    fn equal_size_alone_is_never_a_copy() {
        let parts = [file("a.part1.rar", 100, 1), file("a.part2.rar", 100, 2), file("other", 7, 3)];
        assert_eq!(run(&parts, &[Clue::default(); 3]), (vec![None; 3], 1));
        let c = |n| Clue { thumb: None, slice: Some(n) };
        assert_eq!(run(&parts, &[c(1), c(2), c(1)]), (vec![None; 3], 0));
    }

    #[test]
    fn copies_by_each_kind_of_evidence() {
        // The same MEGA file twice; the shorter name stays.
        assert_eq!(run(&[file("b (1)", 9, 1), file("b", 9, 1)], &[Clue::default(); 2]), (vec![Some(1), None], 0));
        let t = |n| Clue { thumb: Some(n), slice: None };
        let three = [file("a", 9, 1), file("b", 9, 2), file("c", 9, 3)];
        assert_eq!(run(&three, &[t(5), t(6), t(5)]), (vec![None, None, Some(0)], 0));
        // Contents outweigh thumbnails, and fingerprints outweigh both.
        let (x, y) = (Clue { thumb: Some(1), slice: Some(1) }, Clue { thumb: Some(1), slice: Some(2) });
        assert_eq!(run(&three[..2], &[x, y]), (vec![None; 2], 0));
        let mut p = three.clone();
        p[0].print = Some([1; 16]);
        p[1].print = Some([1; 16]);
        assert_eq!(run(&p[..2], &[x, y]), (vec![None, Some(0)], 0));
        p[1].print = Some([2; 16]);
        assert_eq!(run(&p[..2], &[t(1), t(1)]), (vec![None; 2], 0));
    }

    #[test]
    fn empty_files_are_left_alone() {
        assert_eq!(run(&[file("a", 0, 1), file("b", 0, 1)], &[Clue::default(); 2]), (vec![None; 2], 0));
    }
}
