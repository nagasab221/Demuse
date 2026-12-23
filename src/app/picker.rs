//! Choosing what to download from a link.

use super::relink::Ask;
use super::*;
use crate::web::Kin;
use crate::engine::store::ProxyMode;
use crate::mega::api::{Listing, RemoteFile};
use crate::mega::copies::{self, Clue};
use crate::mega::link;
use crate::order::{Order, SortBy};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

enum Line {
    /// A folder heading: its path and the files under it.
    Dir(String, Vec<usize>),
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
    /// Unfinished files that some of these would continue.
    Kins(Vec<(usize, Kin)>),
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
    kins: Vec<(usize, Kin)>,
    skip_copies: bool,
    /// The files' places in order, and the order that was for.
    sorted: Vec<usize>,
    sorted_for: Option<Order>,
    /// An open right-click menu, and the files it's about.
    menu: Option<egui::Pos2>,
    menu_for: Vec<usize>,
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
        let (api, c, text, e) = (eng.api().clone(), cancel.clone(), text.to_string(), eng.clone());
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
            // For a single file, the question comes with it.
            let kins = if files.len() == 1 { e.kin(&files, &c) } else { vec![] };
            if files.len() == 1 {
                let _ = tx.send(News::Kins(kins));
            }
            let _ = tx.send(News::Files(r));
            if files.len() > 1 {
                let _ = tx.send(News::Kins(e.kin(&files, &c)));
            }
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
            kins: vec![],
            skip_copies: false,
            sorted: vec![],
            sorted_for: None,
            menu: None,
            menu_for: vec![],
        }
    }

    /// Made-up files, for pictures.
    #[cfg(debug_assertions)]
    pub fn demo(eng: &Arc<Engine>) -> Picker {
        let (tx, rx) = std::sync::mpsc::channel();
        let key = crate::mega::crypto::FileKey::from_bytes(&[1; 32]).unwrap();
        let file = |i: u64| RemoteFile {
            handle: i.to_string(), folder: Some("x".into()), name: format!("Part {i}.mp4"), path: vec![["Cornea", "Lens", "Retina"][i as usize % 3].into()],
            size: (i * 37 % 23 + 1) << 25, key, print: None, thumb: None, time: 1_700_000_000 + (i * 5 % 13) * 5_000_000,
        };
        let l = Listing { title: "Ophthalmology".into(), is_folder: true, files: (1..=24).map(file).collect() };
        let _ = tx.send(News::Files(Ok(vec![l])));
        let _ = tx.send(News::Compared);
        let mut pk = Picker::open(eng, "");
        pk.rx = rx;
        pk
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

    /// Returns true when there's something that could go on.
    fn poll(&mut self, eng: &Engine) -> bool {
        let (mut learnt, mut ask) = (false, false);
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
                    self.sorted_for = None;
                    self.recheck();
                }
                News::Files(Err(e)) => self.error = Some(e),
                News::Clues(v) => {
                    v.into_iter().for_each(|(i, c)| self.clues[i].add(c));
                    learnt = true;
                }
                News::Kins(k) => {
                    self.kins = k;
                    // Nothing to choose, so it's all about going on.
                    ask = true;
                }
                News::Compared => self.comparing = false,
            }
        }
        if learnt {
            self.find_copies();
        }
        ask && !self.kins.is_empty()
    }

    /// How large its dialog is.
    pub fn size(&self) -> egui::Vec2 {
        match self.files.len() {
            0 => vec2(460.0, 150.0),
            n => vec2(680.0, (n as f32 * PICK_ROW + 250.0).min(580.0)),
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

    /// The folder a file is listed under; none for a link to a single file.
    fn folder_of(&self, i: usize) -> String {
        let (f, l) = (&self.files[i], &self.listings[self.files[i].listing]);
        if !l.is_folder {
            return String::new();
        }
        std::iter::once(&l.title).chain(&f.f.path).cloned().collect::<Vec<_>>().join(" / ")
    }

    fn lines(&mut self, order: Order) -> Vec<Line> {
        if self.sorted_for != Some(order) {
            // Two links may hold folders of the same name.
            let names: Vec<String> = (0..self.files.len()).map(|i| format!("{}\0{}", self.folder_of(i), self.files[i].listing)).collect();
            let about = |i: usize| (self.files[i].f.name.as_str(), self.files[i].f.size, self.files[i].f.time);
            self.sorted = order.arrange(self.files.len(), about, |i| &names[i]);
            self.sorted_for = Some(order);
        }
        let find = self.search.trim().to_lowercase();
        let mut out: Vec<Line> = vec![];
        let mut last = None;
        for &i in &self.sorted {
            let f = &self.files[i];
            if !find.is_empty() && !f.f.name.to_lowercase().contains(&find) {
                continue;
            }
            let path = (f.listing, f.f.path.clone());
            if order.group && last.as_ref() != Some(&path) {
                if self.listings[f.listing].is_folder {
                    out.push(Line::Dir(self.folder_of(i), vec![]));
                }
                last = Some(path);
            }
            if let Some(Line::Dir(_, v)) = out.iter_mut().rev().find(|l| matches!(l, Line::Dir(..))) {
                v.push(i);
            }
            out.push(Line::File(i));
        }
        out
    }
}

impl App {
    pub(super) fn pick(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(mut pk) = self.picker.take() else { return };
        let ask = pk.poll(&self.eng);
        if ask && pk.files.iter().all(|f| f.queued) | (pk.files.len() == 1) {
            let some: Vec<_> = pk.kins.iter().filter(|(_, k)| !(k.same && k.going)).cloned().collect();
            match (pk.files.len(), some.is_empty()) {
                (1, true) => {
                    let k = &pk.kins[0].1;
                    self.eng.notify(format!("{} is on the list already, at {}.", k.name, percent(k.done, k.size)));
                    return;
                }
                (_, false) => self.ask = Some(Ask { side: Side::Mega, kins: some, then: false }),
                _ => {}
            }
        }
        // Escape closes an open menu first.
        let menu = pk.menu.is_some() || egui::Popup::is_any_open(ui.ctx());
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape)) && !menu && !self.asking() && self.folder_choice.is_none();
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
        if !close {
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

        let order = self.eng.view().settings.pick_order;
        let lines = pk.lines(order);
        let shown: Vec<usize> = lines.iter().filter_map(|l| if let Line::File(i) = l { Some(*i) } else { None }).collect();
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            let all = pk.all_ticked(&shown);
            if w::check(ui, all).clicked() {
                pk.toggle(&shown, !all);
            }
            ui.label(RichText::new(if pk.search.trim().is_empty() { "All files" } else { "All that match" }).color(p.sub));
            copies_check(ui, p, pk);
            if pk.files.len() > 1 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let r = icons::button(ui, Icon::Sort, "Sort");
                    w::menu(&r, 190.0, false, |ui| {
                        if let Some(o) = list::order_menu(ui, order, None) {
                            self.eng.set(|s| s.pick_order = o);
                        }
                    });
                    if pk.files.len() > 8 {
                        w::field(ui, "pick-search", &mut pk.search, "Filter by name", 180.0);
                    }
                });
            }
        });
        ui.add_space(6.0);
        w::hairline(ui);
        let tall = (ui.available_height() - 75.0).max(60.0);
        let mut right = false;
        egui::ScrollArea::vertical().id_salt("pick").max_height(tall).min_scrolled_height(tall).auto_shrink(false).show_rows(ui, PICK_ROW, lines.len(), |ui, range| {
            for l in &lines[range] {
                right |= pick_row(ui, p, pk, l, order);
            }
        });
        let (mut at, about) = (pk.menu, pk.menu_for.clone());
        w::menu_at(ui.ctx(), "pick-menu", &mut at, right, 190.0, |ui| {
            let all = pk.all_ticked(&about);
            if w::menu_item(ui, if all { "Untick" } else { "Tick" }, Mark::None) {
                pk.toggle(&about, !all);
            }
            if w::menu_item(ui, if about.len() == 1 { "Tick only this" } else { "Tick only these" }, Mark::None) {
                pk.picked.clear();
                pk.toggle(&about, true);
            }
            w::menu_line(ui);
            for (name, on) in [("Tick all", true), ("Untick all", false)] {
                if w::menu_item(ui, name, Mark::None) {
                    pk.toggle(&shown, on);
                }
            }
            w::menu_line(ui);
            if w::menu_item(ui, if about.len() == 1 { "Copy name" } else { "Copy names" }, Mark::None) {
                ui.ctx().copy_text(about.iter().map(|i| pk.files[*i].f.name.as_str()).collect::<Vec<_>>().join("\n"));
            }
        });
        pk.menu = at;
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
                self.choose_folder(ui.ctx(), &d, Folder::MegaPicker);
            }
        });
        ui.add_space(8.0);
        let size: u64 = pk.picked.iter().map(|i| pk.files[*i].f.size).sum();
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let n = pk.picked.len();
            let label = if n == 0 { "Nothing selected".into() } else { format!("Download {} · {}", count(n), fmt::size(size)) };
            let start = w::button(ui, &label, Kind::Primary, n > 0 && Path::new(pk.dest.trim()).is_absolute()).clicked();
            if start {
                let kins: Vec<_> = pk.kins.iter().filter(|(i, k)| pk.picked.contains(i) && !k.same).cloned().collect();
                if !kins.is_empty() {
                    self.ask = Some(Ask { side: Side::Mega, kins, then: true });
                    return false;
                }
                self.add_mega(pk, &[]);
            }
            start | w::button(ui, "Cancel", Kind::Soft, true).clicked()
        })
        .inner
    }

    fn add_mega(&mut self, pk: &Picker, except: &[usize]) {
                let dest = PathBuf::from(pk.dest.trim());
                for (n, l) in pk.listings.iter().enumerate() {
                    let want: Vec<RemoteFile> = pk.files.iter().enumerate().filter(|(i, f)| f.listing == n && pk.picked.contains(i) && !except.contains(i)).map(|(_, f)| f.f.clone()).collect();
                    if !want.is_empty() {
                        self.wake(Side::Mega);
                        self.eng.add(l, &want, &dest);
                    }
                }
                self.eng.set(|s| s.dest = dest);
                self.show_new();
    }

    pub(super) fn settle_mega(&mut self, ask: &Ask, yes: bool) {
        let Some(mut pk) = self.picker.take() else { return };
        if yes {
            ask.kins.iter().for_each(|(i, k)| self.eng.adopt(k.id, &pk.files[*i].f));
        }
        if ask.then {
            let except: Vec<usize> = if yes { ask.kins.iter().map(|k| k.0).collect() } else { vec![] };
            self.add_mega(&pk, &except);
        } else if !yes {
            pk.kins.clear();
            self.picker = Some(pk);
        }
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

/// Returns whether it was right-clicked.
fn pick_row(ui: &mut Ui, p: &Palette, pk: &mut Picker, line: &Line, order: Order) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), PICK_ROW), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6, p.pill.gamma_multiply(0.6));
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (on, name, note, indent, ink) = match line {
        Line::Dir(label, files) => {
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
            let note = if order.by == SortBy::Date && f.f.time > 0 { format!("{} · {note}", fmt::date(f.f.time)) } else { note };
            (pk.picked.contains(i), f.f.name.clone(), note, if order.group && pk.listings[f.listing].is_folder { 16.0 } else { 0.0 }, p.ink)
        }
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.translate(vec2(indent, 0.0))).layout(Layout::left_to_right(Align::Center)));
    let ticked = w::check(&mut child, on).clicked();
    let painter = ui.painter_at(rect);
    let n = painter.text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, note, theme::sans(12.0), p.sub);
    let x = rect.left() + indent + 26.0;
    let mut job = egui::text::LayoutJob::simple_singleline(name, theme::sans(13.0), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width((n.left() - 10.0 - x).max(20.0));
    let g = painter.layout_job(job);
    painter.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, ink);
    if ticked || resp.clicked() {
        match line {
            Line::Dir(_, files) => pk.toggle(files, !on),
            Line::File(i) if !pk.files[*i].queued => {
                // Ticking one by hand counts even for a copy.
                if on { pk.picked.remove(i) } else { pk.picked.insert(*i) };
            }
            _ => {}
        }
    }
    let right = resp.secondary_clicked();
    if right {
        pk.menu = resp.interact_pointer_pos();
        pk.menu_for = match line {
            Line::Dir(_, files) => files.clone(),
            Line::File(i) => vec![*i],
        };
    }
    right
}
