//! Choosing what to download from a link.

use super::*;
use crate::engine::store::ProxyMode;
use crate::mega::api::{Listing, RemoteFile};
use crate::mega::copies::{self, Clue};
use crate::mega::link;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

enum Line {
    /// A folder heading: its path and the files under it.
    Folder(String, Vec<usize>),
    File(usize),
}

struct File {
    listing: usize,
    f: RemoteFile,
    have: bool,
    queued: bool,
}

enum News {
    Files(Result<Vec<Listing>, String>),
    /// About files' contents, by their place in the list.
    Clues(Vec<(usize, Clue)>),
    Compared,
}

pub struct Picker {
    rx: Receiver<News>,
    cancel: Arc<AtomicBool>,
    error: Option<String>,
    listings: Vec<Listing>,
    files: Vec<File>,
    picked: HashSet<usize>,
    search: String,
    dest: String,
    clues: Vec<Clue>,
    /// For each file, the one it's a copy of.
    copy_of: Vec<Option<usize>>,
    /// Files that may be copies but couldn't be compared.
    unsure: usize,
    comparing: bool,
    skip_copies: bool,
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Picker {
    pub fn open(eng: &Arc<Engine>, text: &str) -> Picker {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (api, c, text) = (eng.api().clone(), cancel.clone(), text.to_string());
        // Slices come from where downloads do, which "proxies only" rules out.
        let slices = eng.view().settings.proxy_mode != ProxyMode::Always;
        std::thread::spawn(move || {
            let links = link::find_all(&text);
            let r = if links.is_empty() {
                Err(match text.contains("mega.") {
                    true => "This link is incomplete. It should have a # and a key at the end.".into(),
                    false => "That isn't a MEGA link".to_string(),
                })
            } else {
                links.iter().map(|l| api.list(l, &c).map_err(|e| e.to_string())).collect()
            };
            let files: Vec<RemoteFile> = r.iter().flatten().flat_map(|l: &Listing| l.files.clone()).collect();
            let _ = tx.send(News::Files(r));
            copies::look(&api, &files.iter().collect::<Vec<_>>(), slices, &c, |news| {
                let _ = tx.send(News::Clues(news.to_vec()));
            });
            let _ = tx.send(News::Compared);
        });
        Picker {
            rx,
            cancel,
            error: None,
            listings: vec![],
            files: vec![],
            picked: HashSet::new(),
            search: String::new(),
            dest: eng.view().settings.dest.display().to_string(),
            clues: vec![],
            copy_of: vec![],
            unsure: 0,
            comparing: true,
            skip_copies: false,
        }
    }

    pub fn set_dest(&mut self, dir: &Path) {
        self.dest = dir.display().to_string();
        self.recheck();
    }

    /// Whether "All" should tick this file.
    fn wanted(&self, i: usize) -> bool {
        !(self.skip_copies && self.copy_of[i].is_some())
    }

    /// Unticks files that are already complete in the chosen folder.
    fn recheck(&mut self) {
        let dest = PathBuf::from(&self.dest);
        for i in 0..self.files.len() {
            let f = &mut self.files[i];
            let have = Engine::already_have(&self.listings[f.listing], &f.f, &dest);
            if have != f.have {
                f.have = have;
                if have || f.queued || !self.wanted(i) { self.picked.remove(&i) } else { self.picked.insert(i) };
            }
        }
        self.find_copies();
    }

    /// Works out which files are copies, and unticks new ones if asked to.
    fn find_copies(&mut self) {
        let files: Vec<&RemoteFile> = self.files.iter().map(|f| &f.f).collect();
        // Of each set, one that's downloaded or in the list stays, or else the
        // shortest name: "a.mp4" before "a (1).mp4".
        let rank = |i: usize| (!self.files[i].have, !self.files[i].queued, self.files[i].f.name.chars().count());
        let (of, unsure) = copies::find(&files, &self.clues, rank);
        let before = std::mem::replace(&mut self.copy_of, of);
        self.unsure = unsure;
        if self.skip_copies {
            for (i, was) in before.iter().enumerate() {
                match (was.is_some(), self.copy_of[i].is_some()) {
                    (false, true) => _ = self.picked.remove(&i),
                    (true, false) => self.tick_again(i),
                    _ => {}
                }
            }
        }
    }

    fn tick_again(&mut self, i: usize) {
        if !self.files[i].have && !self.files[i].queued {
            self.picked.insert(i);
        }
    }

    fn set_skip_copies(&mut self, on: bool) {
        self.skip_copies = on;
        for i in (0..self.files.len()).filter(|i| self.copy_of[*i].is_some()).collect::<Vec<_>>() {
            if on { _ = self.picked.remove(&i) } else { self.tick_again(i) }
        }
    }

    fn poll(&mut self, eng: &Engine) {
        let mut learnt = false;
        while let Ok(news) = self.rx.try_recv() {
            match news {
                News::Files(Ok(l)) => {
                    self.listings = l;
                    let queued = eng.handles();
                    for (n, l) in self.listings.iter().enumerate() {
                        for f in &l.files {
                            let q = queued.contains(&f.handle);
                            if !q {
                                self.picked.insert(self.files.len());
                            }
                            self.files.push(File { listing: n, f: f.clone(), have: false, queued: q });
                        }
                    }
                    self.clues = vec![Clue::default(); self.files.len()];
                    self.copy_of = vec![None; self.files.len()];
                    self.recheck();
                }
                News::Files(Err(e)) => self.error = Some(e),
                News::Clues(v) => {
                    v.into_iter().for_each(|(i, c)| self.clues[i].add(c));
                    learnt = true;
                }
                News::Compared => self.comparing = false,
            }
        }
        if learnt {
            self.find_copies();
        }
    }

    /// Whether everything "All" would tick is ticked.
    fn all_ticked(&self, which: &[usize]) -> bool {
        let mut w = which.iter().filter(|i| self.wanted(**i)).peekable();
        w.peek().is_some() && w.all(|i| self.picked.contains(i))
    }

    fn toggle(&mut self, which: &[usize], on: bool) {
        for i in which {
            if !on { self.picked.remove(i); } else if self.wanted(*i) { self.picked.insert(*i); }
        }
    }

    fn lines(&self) -> Vec<Line> {
        let find = self.search.trim().to_lowercase();
        let mut out: Vec<Line> = vec![];
        let mut last = None;
        for (i, f) in self.files.iter().enumerate() {
            if !find.is_empty() && !f.f.name.to_lowercase().contains(&find) {
                continue;
            }
            let path = (f.listing, f.f.path.clone());
            if last.as_ref() != Some(&path) {
                let l = &self.listings[f.listing];
                if l.is_folder {
                    let label = std::iter::once(&l.title).chain(&f.f.path).cloned().collect::<Vec<_>>().join(" / ");
                    out.push(Line::Folder(label, vec![]));
                }
                last = Some(path);
            }
            if let Some(Line::Folder(_, v)) = out.iter_mut().rev().find(|l| matches!(l, Line::Folder(..))) {
                v.push(i);
            }
            out.push(Line::File(i));
        }
        out
    }
}

impl App {
    pub(super) fn pick(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(mut pk) = self.picker.take() else {
            self.page = Page::Downloads;
            return;
        };
        pk.poll(&self.eng);
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape)) && self.folder_choice.is_none();
        if pk.files.is_empty() {
            let title = if pk.error.is_some() { "Can't open this link" } else { "Opening the link" };
            header(ui, p, title, "");
            ui.horizontal(|ui| {
                if pk.error.is_none() {
                    ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                }
                ui.label(RichText::new(pk.error.as_deref().unwrap_or("Reading the list of files…")).color(p.sub));
            });
            ui.add_space(14.0);
            close |= w::button(ui, "Back", Kind::Soft, true).clicked();
        } else {
            close |= self.pick_files(ui, p, &mut pk);
        }
        if close {
            self.link.clear();
            self.page = Page::Downloads;
        } else {
            self.picker = Some(pk);
        }
    }

    /// Returns true once it's done with.
    fn pick_files(&mut self, ui: &mut Ui, p: &Palette, pk: &mut Picker) -> bool {
        let title = if pk.listings.len() == 1 { pk.listings[0].title.clone() } else { format!("{} links", pk.listings.len()) };
        let have = pk.files.iter().filter(|f| f.have).count();
        let mut note = count(pk.files.len());
        if have > 0 {
            note += &format!(" · {have} already downloaded");
        }
        header(ui, p, &title, &note);

        let lines = pk.lines();
        let shown: Vec<usize> = lines.iter().filter_map(|l| if let Line::File(i) = l { Some(*i) } else { None }).collect();
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            let all = pk.all_ticked(&shown);
            if w::check(ui, all).clicked() {
                pk.toggle(&shown, !all);
            }
            ui.label(RichText::new(if pk.search.trim().is_empty() { "All files" } else { "All that match" }).color(p.sub));
            copies_check(ui, p, pk);
            if pk.files.len() > 8 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| w::field(ui, "pick-search", &mut pk.search, "Filter by name", 180.0));
            }
        });
        ui.add_space(6.0);
        w::hairline(ui);
        let tall = (ui.available_height() - 92.0).max(60.0);
        egui::ScrollArea::vertical().id_salt("pick").max_height(tall).min_scrolled_height(tall).auto_shrink(false).show_rows(ui, PICK_ROW, lines.len(), |ui, range| {
            for l in &lines[range] {
                pick_row(ui, p, pk, l);
            }
        });
        w::hairline(ui);
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new("Save to").color(p.sub));
            ui.add_space(4.0);
            let r = w::field(ui, "pick-dest", &mut pk.dest, "Folder", (ui.available_width() - 75.0).max(60.0));
            if r.lost_focus() {
                pk.recheck();
            }
            if w::button(ui, "Browse", Kind::Soft, self.folder_choice.is_none()).clicked() {
                let d = PathBuf::from(&pk.dest);
                self.choose_folder(ui.ctx(), &d, true);
            }
        });
        ui.add_space(8.0);
        let size: u64 = pk.picked.iter().map(|i| pk.files[*i].f.size).sum();
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let n = pk.picked.len();
            let label = if n == 0 { "Nothing selected".into() } else { format!("Download {} · {}", count(n), fmt::size(size)) };
            let start = w::button(ui, &label, Kind::Primary, n > 0 && Path::new(pk.dest.trim()).is_absolute()).clicked();
            if start {
                let dest = PathBuf::from(pk.dest.trim());
                for (n, l) in pk.listings.iter().enumerate() {
                    let want: Vec<RemoteFile> = pk.files.iter().enumerate().filter(|(i, f)| f.listing == n && pk.picked.contains(i)).map(|(_, f)| f.f.clone()).collect();
                    self.eng.add(l, &want, &dest);
                }
                self.eng.set(|s| s.dest = dest);
            }
            start | w::button(ui, "Cancel", Kind::Soft, true).clicked()
        })
        .inner
    }
}

const PICK_ROW: f32 = 25.0;

fn count(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// "Skip copies", shown once a link turns out to hold any.
fn copies_check(ui: &mut Ui, p: &Palette, pk: &mut Picker) {
    let (n, size) = pk.copy_of.iter().zip(&pk.files).filter(|(c, _)| c.is_some()).fold((0, 0), |(n, s), (_, f)| (n + 1, s + f.f.size));
    if n == 0 && !pk.comparing && !pk.skip_copies {
        return;
    }
    ui.add_space(14.0);
    let on = pk.skip_copies;
    let mut clicked = w::check(ui, on).clicked();
    let text = match n {
        0 if pk.comparing => "Skip copies".to_string(),
        0 => "No copies".to_string(),
        1 => format!("Skip 1 copy · {}", fmt::size(size)),
        n => format!("Skip {n} copies · {}", fmt::size(size)),
    };
    let label = ui.add(egui::Label::new(RichText::new(text).color(p.sub)).selectable(false).sense(Sense::click()));
    clicked |= label.clicked();
    let mut tip = "Unticks files this link holds more than once, and keeps one of each.".to_string();
    if pk.comparing {
        ui.add(egui::Spinner::new().size(11.0).color(p.faint)).on_hover_text("Still comparing files of the same size");
    } else if pk.unsure > 0 {
        tip += &format!(" {} more may be copies but couldn't be compared, so they stay ticked.", count(pk.unsure));
    }
    label.on_hover_text(tip);
    if clicked {
        pk.set_skip_copies(!on);
    }
}

fn pick_row(ui: &mut Ui, p: &Palette, pk: &mut Picker, line: &Line) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), PICK_ROW), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6, p.pill.gamma_multiply(0.6));
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (on, name, note, indent, ink) = match line {
        Line::Folder(label, files) => {
            let size = files.iter().map(|i| pk.files[*i].f.size).sum::<u64>();
            (pk.all_ticked(files), label.clone(), format!("{}, {}", count(files.len()), fmt::size(size)), 0.0, p.sub)
        }
        Line::File(i) => {
            let f = &pk.files[*i];
            let note = match () {
                _ if f.queued => "In the list".into(),
                _ if f.have => "Already downloaded".into(),
                _ if pk.copy_of[*i].is_some() => format!("Copy · {}", fmt::size(f.f.size)),
                _ => fmt::size(f.f.size),
            };
            (pk.picked.contains(i), f.f.name.clone(), note, if pk.listings[f.listing].is_folder { 16.0 } else { 0.0 }, p.ink)
        }
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.translate(vec2(indent, 0.0))).layout(Layout::left_to_right(Align::Center)));
    let ticked = w::check(&mut child, on).clicked();
    let painter = ui.painter_at(rect);
    let n = painter.text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, note, theme::mono(11.0), p.sub);
    let x = rect.left() + indent + 26.0;
    let mut job = egui::text::LayoutJob::simple_singleline(name, theme::sans(13.0), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width((n.left() - 10.0 - x).max(20.0));
    let g = painter.layout_job(job);
    painter.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, ink);
    if ticked || resp.clicked() {
        match line {
            Line::Folder(_, files) => pk.toggle(files, !on),
            Line::File(i) if !pk.files[*i].queued => {
                // Ticking one by hand counts even for a copy.
                if on { pk.picked.remove(i) } else { pk.picked.insert(*i) };
            }
            _ => {}
        }
    }
}
