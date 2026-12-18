//! Choosing what to download from a link.

use super::*;
use crate::mega::api::{Listing, RemoteFile};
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

pub struct Picker {
    rx: Receiver<Result<Vec<Listing>, String>>,
    cancel: Arc<AtomicBool>,
    error: Option<String>,
    listings: Vec<Listing>,
    files: Vec<File>,
    picked: HashSet<usize>,
    search: String,
    dest: String,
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
            let _ = tx.send(r);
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
        }
    }

    pub fn set_dest(&mut self, dir: &Path) {
        self.dest = dir.display().to_string();
        self.recheck();
    }

    /// Unticks files that are already complete in the chosen folder.
    fn recheck(&mut self) {
        let dest = PathBuf::from(&self.dest);
        for (i, f) in self.files.iter_mut().enumerate() {
            let have = Engine::already_have(&self.listings[f.listing], &f.f, &dest);
            if have != f.have {
                f.have = have;
                if have || f.queued { self.picked.remove(&i) } else { self.picked.insert(i) };
            }
        }
    }

    fn poll(&mut self, eng: &Engine) {
        match self.rx.try_recv() {
            Ok(Ok(l)) => {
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
                self.recheck();
            }
            Ok(Err(e)) => self.error = Some(e),
            Err(_) => {}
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
            let all = !shown.is_empty() && shown.iter().all(|i| pk.picked.contains(i));
            if w::check(ui, all).clicked() {
                toggle(&mut pk.picked, &shown, !all);
            }
            ui.label(RichText::new(if pk.search.trim().is_empty() { "All files" } else { "All that match" }).color(p.sub));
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

fn toggle(picked: &mut HashSet<usize>, which: &[usize], on: bool) {
    for i in which {
        if on { picked.insert(*i) } else { picked.remove(i) };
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
            let n = files.iter().filter(|i| pk.picked.contains(i)).count();
            let size = files.iter().map(|i| pk.files[*i].f.size).sum::<u64>();
            (n == files.len(), label.clone(), format!("{}, {}", count(files.len()), fmt::size(size)), 0.0, p.sub)
        }
        Line::File(i) => {
            let f = &pk.files[*i];
            let note = match () {
                _ if f.queued => "In the list".into(),
                _ if f.have => "Already downloaded".into(),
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
            Line::Folder(_, files) => toggle(&mut pk.picked, files, !on),
            Line::File(i) if !pk.files[*i].queued => toggle(&mut pk.picked, &[*i], !on),
            _ => {}
        }
    }
}
