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

    fn poll(&mut self, v: &View, eng: &Engine) {
        match self.rx.try_recv() {
            Ok(Ok(l)) => {
                self.listings = l;
                let queued = eng.handles();
                let _ = v;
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
    /// The picker dialog. Returns whether it stays open.
    pub(super) fn picker_dialog(&mut self, ctx: &egui::Context, p: &Palette, v: &View) {
        let Some(mut pk) = self.picker.take() else { return };
        pk.poll(v, &self.eng);
        let (mut close, mut start, mut browse) = (false, false, false);
        let screen = ctx.content_rect();
        let width = (screen.width() - 72.0).min(640.0);
        let r = w::modal("picker", ctx).show(ctx, |ui| {
            ui.set_width(width);
            if let Some(e) = &pk.error {
                ui.label(RichText::new("Can't open this link").text_style(theme::title()).color(p.ink));
                ui.add_space(4.0);
                ui.label(RichText::new(e).color(p.muted));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| close |= w::outlined_button(ui, "Close", true).clicked());
                return;
            }
            if pk.files.is_empty() {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    ui.label(RichText::new("Reading the link…").color(p.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| close |= w::outlined_button(ui, "Cancel", true).clicked());
                });
                return;
            }
            let title = if pk.listings.len() == 1 { pk.listings[0].title.clone() } else { format!("{} links", pk.listings.len()) };
            ui.add(egui::Label::new(RichText::new(title).text_style(theme::title()).color(p.ink)).truncate());
            ui.add_space(4.0);

            let lines = pk.lines();
            let shown: Vec<usize> = lines.iter().filter_map(|l| if let Line::File(i) = l { Some(*i) } else { None }).collect();
            ui.horizontal(|ui| {
                let all = !shown.is_empty() && shown.iter().all(|i| pk.picked.contains(i));
                if w::check(ui, all).clicked() {
                    toggle(&mut pk.picked, &shown, !all);
                }
                let have = pk.files.iter().filter(|f| f.have).count();
                let mut s = count(pk.files.len());
                if have > 0 {
                    s += &format!(", {have} already downloaded");
                }
                ui.label(RichText::new(s).color(p.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if pk.files.len() > 8 {
                        w::field(ui, &mut pk.search, "Filter by name", false, 150.0);
                    }
                });
            });
            ui.add_space(4.0);
            w::hairline(ui);
            let tall = (screen.height() - 250.0).clamp(80.0, 420.0).min(lines.len() as f32 * 23.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical().id_salt("pick").max_height(tall).min_scrolled_height(tall).auto_shrink([false, true]).show_rows(ui, 23.0, lines.len(), |ui, range| {
                    for l in &lines[range] {
                        pick_row(ui, p, &mut pk, l);
                    }
                });
            });
            w::hairline(ui);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("To").color(p.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    browse |= w::outlined_button(ui, "Browse", self.folder_choice.is_none()).clicked();
                    let r = w::field(ui, &mut pk.dest, "Folder", false, ui.available_width() - 18.0);
                    if r.lost_focus() {
                        pk.recheck();
                    }
                });
            });
            ui.add_space(8.0);
            let size: u64 = pk.picked.iter().map(|i| pk.files[*i].f.size).sum();
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let n = pk.picked.len();
                let label = match n {
                    0 => "Nothing selected".into(),
                    1 => format!("Download 1 file ({})", fmt::size(size)),
                    _ => format!("Download {n} files ({})", fmt::size(size)),
                };
                start |= w::primary_button(ui, &label, n > 0 && Path::new(pk.dest.trim()).is_absolute()).clicked();
                close |= w::outlined_button(ui, "Cancel", true).clicked();
            });
        });
        close |= r.should_close() && self.folder_choice.is_none();
        if browse {
            let d = PathBuf::from(&pk.dest);
            self.choose_folder(ctx, &d, true);
        }
        if start {
            let dest = PathBuf::from(pk.dest.trim());
            for (n, l) in pk.listings.iter().enumerate() {
                let want: Vec<RemoteFile> = pk.files.iter().enumerate().filter(|(i, f)| f.listing == n && pk.picked.contains(i)).map(|(_, f)| f.f.clone()).collect();
                self.eng.add(l, &want, &dest);
            }
            self.eng.set(|s| s.dest = dest);
            close = true;
        }
        if close {
            self.link.clear();
        } else {
            self.picker = Some(pk);
        }
    }
}

fn count(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

fn toggle(picked: &mut HashSet<usize>, which: &[usize], on: bool) {
    for i in which {
        if on { picked.insert(*i) } else { picked.remove(i) };
    }
}

fn pick_row(ui: &mut Ui, p: &Palette, pk: &mut Picker, line: &Line) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 23.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 3, p.hover());
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (on, name, note, indent, ink) = match line {
        Line::Folder(label, files) => {
            let n = files.iter().filter(|i| pk.picked.contains(i)).count();
            let size = files.iter().map(|i| pk.files[*i].f.size).sum::<u64>();
            (n == files.len(), label.clone(), format!("{}, {}", count(files.len()), fmt::size(size)), 0.0, p.muted)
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
    let n = painter.text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, note, FontId::proportional(11.5), p.muted);
    let x = rect.left() + indent + 27.0;
    let mut job = egui::text::LayoutJob::simple_singleline(name, FontId::proportional(12.5), ink);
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
