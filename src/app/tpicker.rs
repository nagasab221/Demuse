//! What's in a torrent, before it's downloaded.

use super::torrents::{with_prio, Did, Tree};
use super::*;
use crate::engine::free_space;
use crate::torrent::meta::{prio_of, Info};
use crate::torrent::{read_file, stream, Job, New};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a torrent comes from.
#[derive(Clone, PartialEq, Debug)]
pub enum Src {
    Magnet(String),
    File(PathBuf),
    /// A torrent file on the web.
    Link(String),
}

/// Finds torrents in a text, and returns what else is in it.
pub fn sources(text: &str) -> (Vec<Src>, String) {
    let is = |s: &str| s.to_lowercase().ends_with(".torrent");
    let (mut out, mut rest) = (vec![], vec![]);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // A path may have spaces in it.
        let path = line.strip_prefix("file://").map(|p| crate::web::http::decode(p)).or(line.starts_with('/').then(|| line.to_string()));
        if let Some(p) = path.filter(|p| is(p)) {
            out.push(Src::File(p.into()));
            continue;
        }
        let mut other = vec![];
        for word in line.split_whitespace() {
            let low = word.to_lowercase();
            let bare = word.split(['?', '#']).next().unwrap_or(word);
            if low.starts_with("magnet:?") {
                out.push(Src::Magnet(word.into()));
            } else if (low.starts_with("http://") || low.starts_with("https://")) && is(bare) {
                out.push(Src::Link(word.into()));
            } else {
                other.push(word);
            }
        }
        if !other.is_empty() {
            rest.push(other.join(" "));
        }
    }
    let mut seen: Vec<Src> = vec![];
    out.retain(|s| !seen.contains(s) && { seen.push(s.clone()); true });
    (out, rest.join("\n"))
}

type Read = Result<(Vec<u8>, Info), String>;

enum Now {
    Reading(Receiver<Read>, Arc<AtomicBool>),
    /// The number of the look at a magnet link.
    Looking(u64),
    Ready(Vec<u8>, Box<Info>),
    Failed(String),
}

pub struct TPicker {
    queue: VecDeque<Src>,
    src: Src,
    now: Now,
    /// It's on the list already.
    same: Option<Job>,
    peers: (u64, Vec<(String, u16)>),
    prio: String,
    tree: Tree,
    sequential: bool,
    play: bool,
    dest: String,
    /// Which one of how many.
    at: (usize, usize),
    name: String,
    torrents: Arc<Torrents>,
    files: Arc<Files>,
    window: Arc<Mutex<Option<egui::Context>>>,
}

impl Drop for TPicker {
    fn drop(&mut self) {
        self.leave();
    }
}

impl TPicker {
    pub fn open(eng: &Engine, torrents: &Arc<Torrents>, files: &Arc<Files>, all: Vec<Src>, window: Arc<Mutex<Option<egui::Context>>>) -> TPicker {
        let mut queue: VecDeque<Src> = all.into();
        let src = queue.pop_front().unwrap_or(Src::Magnet(String::new()));
        let mut t = TPicker {
            at: (1, queue.len() + 1), queue, src, now: Now::Failed(String::new()), same: None, peers: Default::default(), prio: String::new(), tree: Tree::default(), sequential: false, play: false,
            dest: eng.with_settings(|s| s.torrent_dest.display().to_string()), name: String::new(), torrents: torrents.clone(), files: files.clone(), window,
        };
        t.begin();
        t
    }

    /// How large its dialog is.
    pub fn size(&self) -> egui::Vec2 {
        match &self.now {
            _ if self.same.is_some() => vec2(480.0, 250.0),
            Now::Failed(_) => vec2(480.0, 250.0),
            Now::Ready(_, i) => vec2(640.0, (i.files.len() as f32 * 24.0 + 260.0).clamp(320.0, 560.0)),
            _ => vec2(560.0, 330.0),
        }
    }

    /// Everything that isn't settled yet, for starting over with more.
    pub fn rest(&self) -> Vec<Src> {
        std::iter::once(&self.src).chain(&self.queue).cloned().collect()
    }

    pub fn set_dest(&mut self, dir: &Path) {
        self.dest = dir.display().to_string();
    }

    fn leave(&mut self) {
        match &self.now {
            Now::Looking(id) => self.torrents.unlook(*id),
            Now::Reading(_, c) => c.store(true, Ordering::Relaxed),
            _ => {}
        }
    }

    /// Goes to the next one, if there is any.
    fn next(&mut self) -> bool {
        self.leave();
        let Some(s) = self.queue.pop_front() else { return false };
        self.src = s;
        self.at.0 += 1;
        self.begin();
        true
    }

    fn begin(&mut self) {
        (self.same, self.peers, self.prio, self.tree, self.sequential, self.play) = (None, Default::default(), String::new(), Tree::default(), false, false);
        self.now = match self.src.clone() {
            Src::Magnet(m) => {
                let known = Info::magnet(&m);
                self.name = known.as_ref().map(|i| i.name.clone()).unwrap_or_default();
                self.same = known.as_ref().ok().and_then(|i| self.torrents.same(i));
                match known.and_then(|i| if self.same.is_some() { Ok(Now::Ready(vec![], Box::new(i))) } else { self.torrents.look(&m).map(Now::Looking) }) {
                    Ok(n) => n,
                    Err(e) => Now::Failed(e),
                }
            }
            src => {
                self.name = match &src {
                    Src::File(p) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    Src::Link(l) => crate::web::http::decode(l.split(['?', '#']).next().unwrap_or(l).rsplit('/').next().unwrap_or(l)),
                    Src::Magnet(_) => String::new(),
                };
                let (tx, rx) = std::sync::mpsc::channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let (files, c, w) = (self.files.clone(), cancel.clone(), self.window.clone());
                std::thread::spawn(move || {
                    let r = match src {
                        Src::File(p) => read_file(&p),
                        Src::Link(l) => files.small(&l, 64 << 20, &c).map_err(|t| t.to_string()).and_then(|b| Info::read(&b).map(|i| (b, i))),
                        Src::Magnet(_) => return,
                    };
                    let _ = tx.send(r);
                    if let Some(c) = &*w.lock().unwrap_or_else(|p| p.into_inner()) {
                        c.request_repaint();
                    }
                });
                Now::Reading(rx, cancel)
            }
        };
    }

    fn poll(&mut self) {
        let new = match &self.now {
            Now::Reading(rx, _) => rx.try_recv().ok(),
            Now::Looking(id) => match self.torrents.looked(*id) {
                Some(l) => {
                    self.peers = (l.peers, l.addresses);
                    l.found
                }
                None => Some(Err("This was stopped".into())),
            },
            _ => None,
        };
        let Some(r) = new else { return };
        self.leave();
        self.now = match r {
            Ok((b, i)) => {
                self.same = self.torrents.same(&i);
                self.name = i.name.clone();
                Now::Ready(b, Box::new(i))
            }
            Err(e) => Now::Failed(e),
        };
    }

    /// Puts it on the list; returns its number.
    fn add(&self, later: bool) -> Result<u64, String> {
        let magnet = if let Src::Magnet(m) = &self.src { m.clone() } else { String::new() };
        self.torrents.add(New {
            torrent: if let Now::Ready(b, _) = &self.now { Some(b.clone()).filter(|b| !b.is_empty()) } else { None },
            magnet,
            file: if let Src::File(p) = &self.src { Some(p.clone()) } else { None },
            dest: PathBuf::from(self.dest.trim()),
            prio: self.prio.clone(),
            later,
            sequential: self.sequential,
            peers: self.peers.1.clone(),
        })
    }
}

enum Choice {
    Download { later: bool, all: bool },
    Merge,
    Skip,
    Cancel,
}

impl App {
    pub(super) fn pick_torrent(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(mut pk) = self.tpicker.take() else { return };
        pk.poll();
        if matches!(pk.now, Now::Looking(_) | Now::Reading(..)) {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        let busy = egui::Popup::is_any_open(ui.ctx()) || self.asking() || self.folder_choice.is_some();
        let several = pk.at.1 > 1;
        let title = if pk.name.is_empty() { "Torrent" } else { &pk.name };
        header(ui, p, title, &if several { format!("{} of {}", pk.at.0, pk.at.1) } else { String::new() });
        let choice = match &pk.now {
            _ if pk.same.is_some() => self.same_torrent(ui, p, &pk),
            Now::Failed(e) => {
                let c = ui.available_rect_before_wrap().center();
                icons::paint_large(ui.painter(), c - vec2(0.0, 74.0), Icon::Magnet, 2.4, p.faint);
                words(ui, c - vec2(0.0, 28.0), e, p.ink, 420.0);
                slot(ui, c + vec2(0.0, 18.0), |ui| {
                    if pk.queue.is_empty() { w::button(ui, "Close", Kind::Soft, true).clicked().then_some(Choice::Cancel) } else { w::button(ui, "Next", Kind::Soft, true).clicked().then_some(Choice::Skip) }
                })
            }
            _ => self.new_torrent(ui, p, &mut pk, busy),
        };
        let escape = !busy && ui.input(|i| i.key_pressed(egui::Key::Escape));
        let on = match choice.or(escape.then_some(Choice::Cancel)) {
            None => true,
            Some(Choice::Cancel) => return,
            Some(Choice::Skip) => pk.next(),
            Some(Choice::Merge) => {
                if let (Some(j), Now::Ready(_, i)) = (&pk.same, &pk.now) {
                    self.torrents.track(j.id, &i.trackers);
                }
                pk.next()
            }
            Some(Choice::Download { later, all }) => {
                if !later {
                    self.wake(Side::Torrents);
                }
                loop {
                match pk.add(later) {
                    Ok(id) => {
                        self.show_new();
                        if pk.play {
                            if let Err(e) = self.torrents.play(id, None) {
                                self.eng.notify(e);
                            }
                        }
                    }
                    Err(e) => {
                        self.eng.notify(e);
                        if !all {
                            break true;
                        }
                    }
                }
                let more = pk.next();
                if !all || !more {
                    break more;
                }
                // What a file has in it is known in no time.
                let t = std::time::Instant::now();
                while matches!(pk.now, Now::Reading(..)) && matches!(pk.src, Src::File(_)) && t.elapsed() < Duration::from_secs(2) {
                    std::thread::sleep(Duration::from_millis(2));
                    pk.poll();
                }
                // One from the web needs its time.
                if matches!(pk.now, Now::Reading(..) | Now::Failed(_)) || pk.same.is_some() {
                    break true;
                }
                }
            }
        };
        if on {
            self.tpicker = Some(pk);
        }
    }

    fn same_torrent(&mut self, ui: &mut Ui, p: &Palette, pk: &TPicker) -> Option<Choice> {
        let (Some(j), Now::Ready(_, i)) = (&pk.same, &pk.now) else { return None };
        let new = i.trackers.iter().filter(|t| !j.trackers.contains(t)).count();
        let c = ui.available_rect_before_wrap().center();
        icons::paint_large(ui.painter(), c - vec2(0.0, 84.0), Icon::Magnet, 2.4, p.faint);
        ui.painter().text(c - vec2(0.0, 38.0), Align2::CENTER_CENTER, "This torrent is on the list already", theme::medium(14.0), p.ink);
        if new > 0 {
            words(ui, c - vec2(0.0, 14.0), &format!("This link knows {}. Adding them can help to find more peers", if new == 1 { "another tracker".into() } else { format!("{new} other trackers") }), p.sub, 420.0);
        }
        slot(ui, c + vec2(0.0, 24.0), |ui| {
            if new > 0 && w::button(ui, "Add trackers", Kind::Primary, true).clicked() {
                return Some(Choice::Merge);
            }
            w::button(ui, if new > 0 { "Cancel" } else { "OK" }, Kind::Soft, true).clicked().then_some(Choice::Skip)
        })
    }

    fn new_torrent(&mut self, ui: &mut Ui, p: &Palette, pk: &mut TPicker, busy: bool) -> Option<Choice> {
        let bottom = 98.0;
        let mut size = None;
        let mut film = false;
        let mut any = true;
        if let Now::Ready(_, info) = &pk.now {
            let info = info.clone();
            let find = pk.tree.search.trim().to_lowercase();
            let shown: Vec<usize> = (0..info.files.len()).filter(|i| !info.files[*i].pad && (find.is_empty() || info.files[*i].path.to_lowercase().contains(&find))).collect();
            let real = info.files.iter().filter(|f| !f.pad).count();
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
                let on = !shown.is_empty() && shown.iter().all(|i| prio_of(&pk.prio, *i) > 0);
                ui.add_space(4.0);
                let name = if !find.is_empty() { "All that match".into() } else if real == 1 { "1 file".into() } else { format!("All {real} files") };
                let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new(name).color(p.sub)).selectable(false).sense(Sense::click()));
                if w::check(ui, on).clicked() | label(ui).clicked() {
                    pk.prio = with_prio(&info, &pk.prio, &shown, if on { 0 } else { 4 });
                }
                if real > 8 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| w::field(ui, "tpick-search", &mut pk.tree.search, "Filter by name", 200.0));
                }
            });
            ui.add_space(4.0);
            w::hairline(ui);
            let area = ui.available_rect_before_wrap();
            let area = area.with_max_y(area.bottom() - bottom);
            if let Some(Did::Prio(f, to)) = pk.tree.show(ui, p, u64::MAX - pk.at.0 as u64, &info, &pk.prio, None, false, area) {
                pk.prio = with_prio(&info, &pk.prio, &f, to);
            }
            ui.allocate_rect(area, Sense::hover());
            size = Some(info.wanted(&pk.prio));
            any = (0..info.files.len()).any(|i| !info.files[i].pad && prio_of(&pk.prio, i) > 0);
            film = info.files.iter().enumerate().any(|(i, f)| prio_of(&pk.prio, i) > 0 && stream::kind(&f.path).is_some());
        } else {
            w::hairline(ui);
            let area = ui.available_rect_before_wrap();
            let area = area.with_max_y(area.bottom() - bottom);
            let c = area.center();
            let turn = ui.input(|i| i.time) as f32 * 4.0;
            let ring: Vec<_> = (0..=24).map(|i| c - vec2(0.0, 34.0) + egui::Vec2::angled(turn + i as f32 / 24.0 * 4.4) * 11.0).collect();
            ui.painter().add(egui::Shape::line(ring, Stroke::new(2.0, p.accent)));
            ui.ctx().request_repaint_after(Duration::from_millis(33));
            let looking = matches!(pk.now, Now::Looking(_));
            ui.painter().text(c, Align2::CENTER_CENTER, if looking { "Getting the file list" } else { "Opening the torrent" }, theme::medium(14.0), p.ink);
            if looking {
                let peers = match pk.peers.0 {
                    0 => "Looking for others who have it".to_string(),
                    1 => "Asking 1 peer".into(),
                    n => format!("Asking {n} peers"),
                };
                ui.painter().text(c + vec2(0.0, 22.0), Align2::CENTER_CENTER, peers, theme::sans(12.5), p.sub);
                ui.painter().text(c + vec2(0.0, 42.0), Align2::CENTER_CENTER, "You can also start now and choose files later", theme::sans(12.5), p.sub);
            }
            ui.allocate_rect(area, Sense::hover());
        }
        w::hairline(ui);
        ui.add_space(6.0);
        let dest = PathBuf::from(pk.dest.trim());
        // The nearest folder that's there tells how much fits.
        let free = dest.ancestors().find(|d| d.is_dir()).and_then(free_space);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::left_to_right(Align::Center), |ui| {
            if film {
                let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new("Play while it downloads").color(p.sub)).selectable(false).sense(Sense::click()));
                if w::check(ui, pk.play).clicked() | label(ui).clicked() {
                    pk.play = !pk.play;
                }
                ui.add_space(12.0);
            }
            if size.is_some() {
                let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new("In order").color(p.sub)).selectable(false).sense(Sense::click())).on_hover_text("Fetches files from the beginning to the end");
                if w::check(ui, pk.sequential).clicked() | label(ui).clicked() {
                    pk.sequential = !pk.sequential;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let little = matches!((size, free), (Some(s), Some(f)) if s > f);
                let s = [size.map(fmt::size), free.map(|f| format!("{} free", fmt::size(f)))].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                ui.label(RichText::new(s).color(if little { p.danger } else { p.sub }));
            });
        });
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new("Save to").color(p.sub));
            ui.add_space(4.0);
            w::field(ui, "tpick-dest", &mut pk.dest, "Folder", (ui.available_width() - 75.0).max(60.0));
            if w::button(ui, "Browse", Kind::Soft, self.folder_choice.is_none()).clicked() {
                self.choose_folder(ui.ctx(), &dest, Folder::TorrentPicker);
            }
        });
        ui.add_space(8.0);
        let ready = any && dest.is_absolute() && matches!(pk.now, Now::Ready(..) | Now::Looking(_));
        let enter = !busy && ui.ctx().memory(|m| m.focused()).is_none() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if w::button(ui, "Download", Kind::Primary, ready).clicked() || enter && ready {
                return Some(Choice::Download { later: false, all: false });
            }
            let left = pk.queue.len();
            if left > 0 && w::button(ui, &format!("Download all {}", left + 1), Kind::Soft, ready).clicked() {
                return Some(Choice::Download { later: false, all: true });
            }
            if w::button(ui, "Download later", Kind::Soft, ready).on_hover_text("Puts it on the list, paused").clicked() {
                return Some(Choice::Download { later: true, all: false });
            }
            if left > 0 && w::button(ui, "Skip", Kind::Soft, true).clicked() {
                return Some(Choice::Skip);
            }
            w::button(ui, "Cancel", Kind::Soft, true).clicked().then_some(Choice::Cancel)
        })
        .inner
    }
}

/// Text in the middle, on more than one line if it has to be.
fn words(ui: &Ui, at: egui::Pos2, text: &str, color: Color32, wide: f32) {
    let g = ui.painter().layout(text.into(), theme::sans(13.0), color, wide);
    ui.painter().galley(at - g.size() / 2.0, g, color);
}

/// Buttons in the middle.
fn slot<T>(ui: &mut Ui, at: egui::Pos2, add: impl FnOnce(&mut Ui) -> T) -> T {
    let id = egui::Id::new("middle-slot");
    let wide = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(120.0);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(at, vec2(wide, 30.0))).layout(Layout::left_to_right(Align::Center)));
    let r = add(&mut child);
    let now = child.min_rect().width();
    if now != wide {
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_torrents_among_other_links() {
        let (t, rest) = sources("magnet:?xt=urn:btih:abc&dn=x\nhttps://a.b/file.zip https://a.b/c.torrent?x=1\n/home/me/My film.torrent\nfile:///home/me/An%20other.TORRENT\nmagnet:?xt=urn:btih:abc&dn=x");
        assert_eq!(t, [Src::Magnet("magnet:?xt=urn:btih:abc&dn=x".into()), Src::Link("https://a.b/c.torrent?x=1".into()), Src::File("/home/me/My film.torrent".into()), Src::File("/home/me/An other.TORRENT".into())]);
        assert_eq!(rest, "https://a.b/file.zip");
        assert!(sources("https://a.b/torrent and words").0.is_empty());
    }
}
