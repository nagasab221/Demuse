//! The pages for downloads and videos: what's running, waiting and finished.
//! Both lists look and work the same.

use super::list::{backdrop, buttons, figure, open_path, progress, slide, tile, under, write, NAME};
use super::thumbs::Key;
use super::vpicker::stamp;
use super::*;
use crate::torrent;
use crate::unpack::{self, List, Progress, State};
use crate::web;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

const HEAD: f32 = 34.0;
const PIC: egui::Vec2 = vec2(80.0, 45.0);

/// One download, whichever list it's on.
#[derive(Default)]
pub struct Card {
    pub id: u64,
    pub url: String,
    pub name: String,
    /// What it is and where it's from.
    pub about: String,
    pub status: Option<Status>,
    pub error: Option<String>,
    pub note: Option<String>,
    pub size: u64,
    pub done: u64,
    pub speed: f64,
    pub again: Option<u64>,
    /// Something else it's busy with, and how far that is in percent.
    pub task: Option<(&'static str, u32)>,
    pub stale: bool,
    pub high: bool,
    pub set: Option<(u64, String)>,
    pub dest: PathBuf,
    pub target: Option<PathBuf>,
    pub secs: Option<u64>,
    pub thumb: Option<String>,
    pub audio: bool,
    /// What's special about a torrent.
    pub torrent: Option<Box<torrent::Row>>,
    /// It's an archive that can be extracted, or already was.
    pub packed: bool,
    pub extracted: bool,
    pub unpack: Option<State>,
}

impl Card {
    /// What extracting it takes; a question if it needs a password.
    fn can_extract(&self) -> bool {
        self.packed && !self.extracted && self.is(Status::Done) && !matches!(self.unpack, Some(State::Waiting | State::Running(_)))
    }

    fn extracting(&self) -> Option<Progress> {
        match self.unpack {
            Some(State::Running(p)) => Some(p),
            Some(State::Waiting) => Some(Progress::default()),
            _ => None,
        }
    }

    fn shares(&self) -> bool {
        self.torrent.as_ref().is_some_and(|t| t.j.sharing)
    }

    /// Settles what's to be said about extracting.
    fn unpacking(mut self, s: Option<&State>) -> Card {
        self.unpack = s.cloned();
        match s {
            Some(State::Password) => self.note = Some("Needs a password to be extracted".into()),
            Some(State::Failed(e)) => self.note = Some(e.clone()),
            _ if self.extracted && self.note.is_none() => {
                let to = self.target.as_ref().and_then(|t| t.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.about = format!("Extracted to {to}");
            }
            _ => {}
        }
        self
    }

    fn is(&self, s: Status) -> bool {
        self.status == Some(s)
    }

    /// Still to come.
    fn open(&self) -> bool {
        !self.is(Status::Done) && !self.is(Status::Failed)
    }
}

pub struct Cards {
    side: Side,
    rows: Vec<Card>,
    speed: f64,
    /// The speed to count on.
    average: f64,
    history: Vec<f32>,
    left: u64,
    paused: bool,
    up: Option<f64>,
}

impl Cards {
    pub fn videos(v: video::View, paused: bool, telling: usize) -> Cards {
        Cards {
            side: Side::Videos, speed: v.speed, average: average(&lately(&v.history, telling)), left: v.left(), paused, up: None, history: v.history,
            rows: v.rows.into_iter().map(|r| {
                let j = r.j;
                let done = j.status == Status::Done;
                let quality = j.kind();
                Card {
                    about: [quality.as_str(), &j.site, &j.by, j.info.as_deref().filter(|_| done).unwrap_or("")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
                    id: j.id, url: j.url, name: j.title, status: Some(j.status), error: j.error, note: j.note, size: j.size, done: j.done, speed: r.speed, again: r.again,
                    task: r.synced.map(|n| ("Fixing the sync", n)), stale: false, high: j.high, set: j.set, dest: j.dest, target: j.target, secs: j.secs, thumb: j.thumb, audio: j.quality.audio(), ..Default::default()
                }
            }).collect(),
        }
    }

    pub fn torrents(v: torrent::View, paused: bool, telling: usize, busy: &HashMap<(List, u64), State>) -> Cards {
        let left = |r: &torrent::Row| if matches!(r.j.status.0, Status::Queued | Status::Active) { r.j.size.saturating_sub(r.j.done) } else { 0 };
        Cards {
            side: Side::Torrents, speed: v.speed, average: average(&lately(&v.history, telling)), left: v.rows.iter().map(left).sum(), paused, up: Some(v.up), history: v.history,
            rows: v.rows.into_iter().map(|r| {
                let j = &r.j;
                Card {
                    about: torrents::about(&r), id: j.id, url: j.magnet.clone(), name: j.name.clone(), status: Some(j.status.0), error: j.error.clone(), note: j.note.clone(), size: j.size, done: j.done, speed: r.speed, again: r.again,
                    task: r.task, high: j.high, dest: j.dest.clone(), target: j.extracted.clone(), packed: r.packed, extracted: j.extracted.is_some(), torrent: Some(Box::new(r.clone())), ..Default::default()
                }.unpacking(busy.get(&(List::Torrents, r.j.id)))
            }).collect(),
        }
    }

    pub fn files(v: web::View, paused: bool, telling: usize, busy: &HashMap<(List, u64), State>) -> Cards {
        let left = |r: &web::Row| if matches!(r.j.status, Status::Queued | Status::Active) { r.j.size.saturating_sub(r.j.done) } else { 0 };
        Cards {
            side: Side::Files, speed: v.speed, average: average(&lately(&v.history, telling)), left: v.rows.iter().map(left).sum(), paused, up: None, history: v.history,
            rows: v.rows.into_iter().map(|r| {
                let site = r.j.site();
                let j = r.j;
                let (packed, id) = (unpack::is_archive(&j.name), j.id);
                Card {
                    about: format!("{} · {site}", kind_of(&j.name)),
                    id: j.id, url: j.url, name: j.name, status: Some(j.status), error: j.error, note: j.note, size: j.size, done: j.done, speed: r.speed, again: r.again,
                    task: r.passing.map(|n| ("Catching up", n)), stale: j.stale, high: j.high, set: j.set, dest: j.dest, target: j.target, extracted: j.extracted, packed, ..Default::default()
                }.unpacking(busy.get(&(List::Files, id)))
            }).collect(),
        }
    }

    pub fn active(&self) -> bool {
        self.rows.iter().any(|r| r.is(Status::Active) || r.is(Status::Checking))
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn coming(&self) -> bool {
        self.rows.iter().any(Card::open)
    }

    pub fn failed(&self) -> usize {
        self.rows.iter().filter(|r| r.is(Status::Failed)).count()
    }
}

/// Data comes in bursts, with the site being asked in between, so only the
/// moments that it came count.
fn lately(history: &[f32], telling: usize) -> Vec<f32> {
    history.iter().rev().take(telling.min(40)).copied().filter(|s| *s > 2048.0).collect()
}

/// "ZIP file", from its name.
pub(super) fn kind_of(name: &str) -> String {
    std::path::Path::new(name).extension().filter(|e| e.len() <= 5).map_or("File".into(), |e| format!("{} file", e.to_string_lossy().to_uppercase()))
}

/// What both kinds of downloads can be told.
pub trait Keeper {
    fn pause(&self, ids: &[u64]);
    fn resume(&self, ids: &[u64]);
    fn set_high(&self, ids: &[u64], on: bool);
    fn move_to_top(&self, ids: &[u64]);
    fn remove(&self, ids: &[u64]);
    fn pause_all(&self, on: bool);
    fn retry_failed(&self);
    fn clear_done(&self);
}

macro_rules! keeper {
    ($($t:ty),*) => {$(impl Keeper for Arc<$t> {
        fn pause(&self, ids: &[u64]) { <$t>::pause(self, ids) }
        fn resume(&self, ids: &[u64]) { <$t>::resume(self, ids) }
        fn set_high(&self, ids: &[u64], on: bool) { <$t>::set_high(self, ids, on) }
        fn move_to_top(&self, ids: &[u64]) { <$t>::move_to_top(self, ids) }
        fn remove(&self, ids: &[u64]) { <$t>::remove(self, ids) }
        fn pause_all(&self, on: bool) { <$t>::pause_all(self, on) }
        fn retry_failed(&self) { <$t>::retry_failed(self) }
        fn clear_done(&self) { <$t>::clear_done(self) }
    })*};
}
keeper!(Videos, web::Files, torrent::Torrents);

/// What a page keeps between frames.
#[derive(Default)]
pub struct CardList {
    filter: Filter,
    selected: HashSet<u64>,
    anchor: Option<u64>,
    /// Folders and playlists opened or closed by hand; the others are open
    /// until finished.
    opened: HashMap<u64, bool>,
    search: Option<String>,
    menu: Option<egui::Pos2>,
    blank_menu: Option<egui::Pos2>,
}

impl CardList {
    /// Shows what was just added.
    pub fn show_all(&mut self) {
        self.filter = Filter::All;
    }

    pub fn unselect(&mut self) {
        self.selected.clear();
    }
}

/// A playlist's videos together, or a folder's files.
struct Set<'a> {
    id: u64,
    name: &'a str,
    rows: Vec<&'a Card>,
}

enum Line<'a> {
    Set(usize),
    Card(&'a Card, bool),
}

#[derive(Clone, Copy)]
enum Do {
    Open,
    Folder,
    Pause,
    Resume,
    Retry,
    Restart,
    High(bool),
    Next,
    Relink,
    CopyLink,
    Remove,
    Extract,
    StopExtracting,
    /// For torrents only.
    Play,
    Share(bool),
    KeepSharing(bool),
    InOrder(bool),
    Recheck,
    Announce,
    Track,
    Move,
    Rename,
    /// With its files.
    Delete,
}

enum Hit {
    Click(u64),
    Menu(Vec<u64>, egui::Pos2),
    Show(u64, bool),
}

/// Unfinished ones first, in the order they'll run; then failed ones, then
/// finished ones, the latest first.
fn place(r: &Card, n: usize) -> (u8, i64) {
    match r.status {
        Some(Status::Failed) => (1, -(r.id as i64)),
        Some(Status::Done) => (2, -(r.id as i64)),
        _ => (0, n as i64),
    }
}

/// Everything in order, a playlist where the first of its videos belongs.
fn arrange(v: &Cards) -> Vec<(Option<(u64, &str)>, Vec<&Card>)> {
    let mut at: HashMap<u64, usize> = HashMap::new();
    let mut out: Vec<((u8, i64), Option<(u64, &str)>, Vec<&Card>)> = vec![];
    for (n, r) in v.rows.iter().enumerate() {
        let key = place(r, n);
        match &r.set {
            Some((id, name)) => {
                let i = *at.entry(*id).or_insert_with(|| {
                    out.push((key, Some((*id, name)), vec![]));
                    out.len() - 1
                });
                out[i].0 = out[i].0.min(key);
                out[i].2.push(r);
            }
            None => out.push((key, None, vec![r])),
        }
    }
    out.sort_by_key(|o| o.0);
    out.into_iter().map(|o| (o.1, o.2)).collect()
}

impl App {
    pub(super) fn cards(&mut self, ui: &mut Ui, p: &Palette, v: &View, vv: &Cards) {
        let video = vv.side == Side::Videos;
        let torrent = vv.side == Side::Torrents;
        let [name, hint, none, how] = match vv.side {
            Side::Videos => ["Videos", "Paste a video link: YouTube, Twitch, Kick, Instagram and many more", "No videos yet", "Copy a video's link, then press Ctrl+V anywhere in this window"],
            Side::Torrents => ["Torrents", "Paste a magnet link, or a link to a torrent file", "No torrents yet", "Copy a magnet link, then press Ctrl+V anywhere in this window"],
            _ => ["Downloads", "Paste any link: a file, a torrent, Google Drive, a video or MEGA", "No downloads yet", "Copy a link, then press Ctrl+V anywhere in this window"],
        };
        header(ui, p, name, "");
        if torrent { self.torrent_box(ui, hint) } else { self.link_box(ui, hint) }
        if video {
            // Pictures of pages that are closed, and of videos that are gone.
            self.thumbs.keep(|k| matches!(k, Key::Job(id) if vv.rows.iter().any(|r| r.id == *id)));
            let missing = self.missing_tools();
            if !missing.is_empty() {
                self.install_hint(ui, p, &missing);
            }
        }
        if vv.rows.is_empty() {
            let rect = ui.available_rect_before_wrap();
            let c = rect.center() - vec2(0.0, 16.0);
            icons::paint_large(ui.painter(), c - vec2(0.0, 34.0), if video { Icon::Video } else if torrent { Icon::Magnet } else { Icon::Download }, 2.4, p.faint);
            ui.painter().text(c + vec2(0.0, 4.0), Align2::CENTER_CENTER, none, theme::medium(14.0), p.ink);
            ui.painter().text(c + vec2(0.0, 26.0), Align2::CENTER_CENTER, how, theme::sans(12.5), p.sub);
            self.blank_cards(ui, vv, rect, &[]);
            return;
        }
        self.figures(ui, p, &Figures { speed: vv.speed, average: vv.average, history: &vv.history, left: if vv.paused { 0 } else { vv.left }, up: vv.up });

        let side = vv.side;
        let find = self.cl(side).search.as_deref().unwrap_or("").trim().to_lowercase();
        let filter = self.cl(side).filter;
        let shows = |r: &&Card| r.status.is_some_and(|s| filter.shows(s)) && (find.is_empty() || [&r.name, &r.about].iter().any(|t| t.to_lowercase().contains(&find)) || r.set.as_ref().is_some_and(|s| s.1.to_lowercase().contains(&find)));
        let mut sets: Vec<Set> = vec![];
        let mut lines: Vec<Line> = vec![];
        for (set, rows) in arrange(vv) {
            let Some((id, name)) = set.filter(|_| rows.len() > 1) else {
                lines.extend(rows.into_iter().filter(shows).map(|r| Line::Card(r, false)));
                continue;
            };
            let shown: Vec<&Card> = rows.iter().copied().filter(|r| shows(&r)).collect();
            if shown.is_empty() {
                continue;
            }
            lines.push(Line::Set(sets.len()));
            sets.push(Set { id, name, rows });
            let set = sets.last().expect("just added");
            if !find.is_empty() || self.set_open(side, set) {
                lines.extend(shown.into_iter().map(|r| Line::Card(r, true)));
            }
        }
        let shown: Vec<&Card> = lines.iter().filter_map(|l| if let Line::Card(r, _) = l { Some(*r) } else { None }).collect();
        // Nothing is selected out of sight, except in a closed playlist.
        let mut ids: HashSet<u64> = shown.iter().map(|r| r.id).collect();
        ids.extend(sets.iter().filter(|s| !self.set_open(side, s)).flat_map(|s| s.rows.iter().map(|r| r.id)));
        self.cl(side).selected.retain(|i| ids.contains(i));
        self.card_keys(ui, v, vv, &shown);

        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            if self.cl(side).selected.len() > 1 { self.chosen_bar(ui, vv) } else { self.card_tabs(ui, v, vv) }
        });
        if let Some(mut s) = self.cl(side).search.take() {
            ui.add_space(2.0);
            let r = w::field(ui, "card-search", &mut s, if video { "Search titles, channels and playlists" } else if torrent { "Search torrents" } else { "Search names and sites" }, ui.available_width());
            ui.add_space(4.0);
            if !(r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                self.cl(side).search = Some(s);
            }
        }
        ui.add_space(4.0);
        w::hairline(ui);

        let mut area = ui.available_rect_before_wrap();
        // One torrent alone shows its details below the list.
        if torrent {
            let one = self.cl(side).selected.iter().next().copied().filter(|_| self.cl(side).selected.len() == 1);
            if let Some(r) = one.and_then(|id| vv.rows.iter().find(|r| r.id == id)).and_then(|r| r.torrent.as_deref()) {
                area = self.torrent_panel(ui, p, r, area);
            }
        }
        if lines.is_empty() {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, if find.is_empty() { "Nothing here" } else { "Nothing matches" }, theme::sans(12.5), p.sub);
        }
        self.blank_cards(ui, vv, area, &shown);
        let tall = |l: &Line| if let Line::Set(_) = l { HEAD } else if video { 56.0 } else { 52.0 };
        let mut hit = None;
        let mut inner = ui.new_child(egui::UiBuilder::new().id_salt("cards-list").max_rect(area));
        egui::ScrollArea::vertical().id_salt(("cards", side)).auto_shrink(false).max_height(area.height()).show(&mut inner, |ui| {
            let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), lines.iter().map(tall).sum()), Sense::hover());
            let (mut y, seen) = (all.top(), ui.clip_rect());
            for l in &lines {
                let rect = Rect::from_min_size(pos2(all.left(), y), vec2(all.width(), tall(l)));
                y = rect.bottom();
                if !rect.intersects(seen) {
                    continue;
                }
                let h = match l {
                    Line::Set(i) => self.set_row(ui, p, vv, &sets[*i], rect),
                    Line::Card(r, inside) => self.card_row(ui, p, vv, r, rect, *inside),
                };
                hit = hit.take().or(h);
            }
        });
        let right = matches!(hit, Some(Hit::Menu(..)));
        match hit {
            Some(Hit::Click(id)) => self.select_card(side, ui.input(|i| i.modifiers), id, &shown),
            Some(Hit::Menu(ids, at)) => {
                if !ids.iter().all(|i| self.cl(side).selected.contains(i)) {
                    self.cl(side).anchor = ids.first().copied();
                    self.cl(side).selected = ids.into_iter().collect();
                }
                self.cl(side).menu = Some(at);
            }
            Some(Hit::Show(id, open)) => _ = self.cl(side).opened.insert(id, open),
            None => {}
        }
        let mut at = self.cl(side).menu;
        w::menu_at(ui.ctx(), "card-menu", &mut at, right, 200.0, |ui| {
            let rows = self.chosen_cards(vv);
            for (name, act, key) in doable(side, &rows) {
                if matches!(act, Do::Remove) {
                    if rows.len() < shown.len() && w::menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
                        self.cl(side).selected = shown.iter().map(|r| r.id).collect();
                    }
                    w::menu_line(ui);
                }
                if w::menu_item(ui, name, key) {
                    self.do_cards(ui.ctx(), side, &rows, act);
                }
            }
        });
        self.cl(side).menu = at;
    }

    fn set_open(&self, side: Side, s: &Set) -> bool {
        self.cards[side as usize].opened.get(&s.id).copied().unwrap_or(s.rows.iter().any(|r| !r.is(Status::Done)))
    }

    fn cl(&mut self, side: Side) -> &mut CardList {
        &mut self.cards[side as usize]
    }

    pub(super) fn keeper(&self, side: Side) -> &dyn Keeper {
        match side {
            Side::Videos => &self.vids,
            Side::Torrents => &self.torrents,
            _ => &self.files,
        }
    }

    fn chosen_cards<'a>(&self, v: &'a Cards) -> Vec<&'a Card> {
        v.rows.iter().filter(|r| self.cards[v.side as usize].selected.contains(&r.id)).collect()
    }

    fn select_card(&mut self, side: Side, keys: egui::Modifiers, id: u64, shown: &[&Card]) {
        let at = |id: u64| shown.iter().position(|r| r.id == id);
        let l = self.cl(side);
        match l.anchor.and_then(at).zip(at(id)) {
            Some((a, b)) if keys.shift => {
                if !keys.command {
                    l.selected.clear();
                }
                l.selected.extend(shown[a.min(b)..=a.max(b)].iter().map(|r| r.id));
                return;
            }
            _ if keys.command => {
                if !l.selected.remove(&id) {
                    l.selected.insert(id);
                }
            }
            _ => l.selected = HashSet::from([id]),
        }
        l.anchor = Some(id);
    }

    fn card_keys(&mut self, ui: &Ui, v: &View, vv: &Cards, shown: &[&Card]) {
        let side = vv.side;
        let ctx = ui.ctx();
        let menu = self.cl(side).menu.is_some() || self.cl(side).blank_menu.is_some() || egui::Popup::is_any_open(ctx);
        if ctx.memory(|m| m.focused()).is_some() || menu || self.asking() || v.power_in.is_some() || v.notice.is_some() {
            return;
        }
        let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if key(egui::Modifiers::COMMAND, egui::Key::F) {
            self.search_cards(ctx, side);
        }
        if key(egui::Modifiers::COMMAND, egui::Key::A) {
            self.cl(side).selected = shown.iter().map(|r| r.id).collect();
        }
        if key(egui::Modifiers::NONE, egui::Key::Delete) {
            let rows = self.chosen_cards(vv);
            self.do_cards(ctx, side, &rows, Do::Remove);
        }
        if key(egui::Modifiers::NONE, egui::Key::Escape) {
            if self.cl(side).selected.is_empty() { self.cl(side).search = None } else { self.cl(side).selected.clear() }
        }
    }

    fn search_cards(&mut self, ctx: &egui::Context, side: Side) {
        self.cl(side).search.get_or_insert_default();
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("card-search")));
    }

    fn card_tabs(&mut self, ui: &mut Ui, v: &View, vv: &Cards) {
        let side = vv.side;
        let count = |f: Filter| vv.rows.iter().filter(|r| r.status.is_some_and(|s| f.shows(s))).count();
        ui.spacing_mut().item_spacing.x = 16.0;
        for (f, label) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Waiting, "Waiting"), (Filter::Done, "Done"), (Filter::Failed, "Failed")] {
            let c = count(f);
            if f != Filter::All && c == 0 && self.cl(side).filter != f {
                continue;
            }
            if w::tab(ui, &format!("{label} {c}"), self.cl(side).filter == f).clicked() {
                self.cl(side).filter = f;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (paused, coming) = (vv.paused, vv.coming());
            if paused || coming {
                let (label, kind) = if paused { ("Resume all", Kind::Primary) } else { ("Pause all", Kind::Soft) };
                if w::button(ui, label, kind, true).clicked() {
                    self.keeper(side).pause_all(!paused);
                }
            }
            if coming || v.power.is_some() {
                self.after(ui, v);
            }
            if icons::toggle(ui, Icon::Search, "Search (Ctrl+F)", self.cl(side).search.is_some()).clicked() && self.cl(side).search.take().is_none() {
                self.search_cards(ui.ctx(), side);
            }
            ui.add_space(4.0);
            if count(Filter::Failed) > 0 && self.cl(side).filter != Filter::Done && ui.available_width() > 80.0 {
                if w::button(ui, "Retry failed", Kind::Quiet, true).clicked() {
                    self.keeper(side).retry_failed();
                }
            } else if count(Filter::Done) > 0 && ui.available_width() > 90.0 && w::button(ui, "Clear finished", Kind::Quiet, true).on_hover_text("Takes finished downloads off this list; the files stay").clicked() {
                self.keeper(side).clear_done();
            }
        });
    }

    fn chosen_bar(&mut self, ui: &mut Ui, vv: &Cards) {
        let side = vv.side;
        let rows = self.chosen_cards(vv);
        ui.label(RichText::new(format!("{} selected", rows.len())).font(theme::medium(12.5)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if icons::button(ui, Icon::Close, "Select nothing (Esc)").clicked() {
                self.cl(side).selected.clear();
            }
            for (name, act, _) in doable(side, &rows).into_iter().rev() {
                if matches!(act, Do::Pause | Do::Resume | Do::Retry | Do::High(_) | Do::Remove) && w::button(ui, name, Kind::Quiet, true).clicked() {
                    self.do_cards(ui.ctx(), side, &rows, act);
                }
            }
        });
    }

    /// Clicks beside the downloads.
    fn blank_cards(&mut self, ui: &mut Ui, vv: &Cards, area: Rect, shown: &[&Card]) {
        let side = vv.side;
        let r = ui.interact(area, egui::Id::new("cards-blank"), Sense::click());
        if r.clicked() {
            self.cl(side).selected.clear();
        }
        let new = r.secondary_clicked();
        if new {
            self.cl(side).blank_menu = r.interact_pointer_pos();
        }
        let mut at = self.cl(side).blank_menu;
        w::menu_at(ui.ctx(), "cards-menu", &mut at, new, 190.0, |ui| {
            if w::menu_item(ui, "Paste link", Mark::Key("Ctrl+V")) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            if !shown.is_empty() && w::menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
                self.cl(side).selected = shown.iter().map(|r| r.id).collect();
            }
            if vv.rows.iter().any(|r| r.is(Status::Done)) {
                w::menu_line(ui);
                if w::menu_item(ui, "Clear finished", Mark::None) {
                    self.keeper(side).clear_done();
                }
            }
        });
        self.cl(side).blank_menu = at;
    }

    fn do_cards(&mut self, ctx: &egui::Context, side: Side, rows: &[&Card], act: Do) {
        let Some(first) = rows.first() else { return };
        let ids: Vec<u64> = rows.iter().map(|r| r.id).collect();
        let only = |s: Status| rows.iter().filter(|r| r.is(s)).map(|r| r.id).collect::<Vec<_>>();
        match act {
            Do::Open => self.where_it_is(side, first).iter().for_each(|t| open_path(t)),
            Do::Folder if first.extracted => self.where_it_is(side, first).iter().for_each(|t| open_path(t)),
            Do::Folder => match self.where_it_is(side, first) {
                // A torrent's own folder is what's meant.
                Some(t) if side == Side::Torrents && t.is_dir() => open_path(&t),
                t => open_path(t.as_deref().and_then(|t| t.parent()).unwrap_or(&first.dest)),
            },
            Do::Extract => {
                let list = if side == Side::Torrents { List::Torrents } else { List::Files };
                match rows {
                    [r] if r.unpack == Some(State::Password) => self.prompt = Some(torrents::Prompt::password(list, r.id, &r.name)),
                    _ => rows.iter().filter(|r| r.can_extract()).for_each(|r| self.unpacker.add(list, r.id, None)),
                }
            }
            Do::StopExtracting => ids.iter().for_each(|i| self.unpacker.cancel(if side == Side::Torrents { List::Torrents } else { List::Files }, *i)),
            Do::Play => if let Err(e) = self.torrents.play(first.id, None) {
                self.eng.notify(e);
            },
            Do::Share(on) => self.torrents.share(&ids, on),
            Do::KeepSharing(on) => self.torrents.set_share(&ids, on.then_some(crate::engine::store::Share::Forever)),
            Do::InOrder(on) => self.torrents.set_sequential(&ids, on),
            Do::Recheck => self.torrents.recheck(&ids),
            Do::Announce => self.torrents.announce(&ids),
            Do::Track => self.prompt = Some(torrents::Prompt::trackers(ids, &first.name)),
            Do::Rename => self.prompt = Some(torrents::Prompt::rename(first.id, &self.where_it_is(side, first).and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or(first.name.clone()))),
            Do::Move => {
                self.panel.moving = ids;
                self.choose_folder(ctx, &first.dest, Folder::Move);
            }
            Do::Delete => {
                let name = if rows.len() == 1 { first.name.clone() } else { format!("{} torrents", rows.len()) };
                self.removing = Some(Removal { ids, question: "Delete with all files?", name, lost: 0, kept: 0, side, anew: false, files: Some(true) });
            }
            Do::Pause => self.keeper(side).pause(&ids),
            Do::Resume => self.keeper(side).resume(&only(Status::Paused)),
            Do::Retry => self.keeper(side).resume(&only(Status::Failed)),
            Do::High(on) => self.keeper(side).set_high(&ids, on),
            Do::Next => self.keeper(side).move_to_top(&ids),
            Do::Restart => {
                let (name, lost) = (if rows.len() == 1 { first.name.clone() } else { format!("{} files", rows.len()) }, rows.iter().map(|r| r.done).sum());
                self.removing = Some(Removal { ids, question: "Start over?", name, lost, kept: 0, side, anew: true, files: None });
            }
            Do::Relink => self.relink = Some(relink::Relink::new(side, first.id, &first.name)),
            Do::CopyLink => ctx.copy_text(rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>().join("\n")),
            Do::Remove => {
                let left: Vec<_> = rows.iter().filter(|r| !r.is(Status::Done)).collect();
                let lost = left.iter().map(|r| r.done).sum();
                let found = rows.iter().any(|r| r.torrent.as_ref().is_some_and(|t| t.j.found));
                if side == Side::Torrents && !left.is_empty() && lost > 0 {
                    let (question, name) = if rows.len() == 1 { ("Remove this torrent?", first.name.clone()) } else { ("Remove these torrents?", format!("{} torrents", rows.len())) };
                    // What was there before it came isn't its to delete.
                    self.removing = Some(Removal { ids, question, name, lost: 0, kept: 0, side, anew: false, files: Some(!found && left.len() == rows.len()) });
                    return;
                }
                if lost > 20 << 20 || left.len() > 1 {
                    let (question, name) = if rows.len() == 1 { ("Remove this download?", first.name.clone()) } else { ("Remove these downloads?", format!("{} {}", rows.len(), things(side))) };
                    self.removing = Some(Removal { ids, question, name, lost, kept: rows.len() - left.len(), side, anew: false, files: None });
                } else {
                    self.keeper(side).remove(&ids);
                }
            }
        }
    }

    /// A playlist's heading, or a folder's.
    fn set_row(&mut self, ui: &mut Ui, p: &Palette, vv: &Cards, s: &Set, rect: Rect) -> Option<Hit> {
        let side = vv.side;
        let resp = ui.interact(rect, egui::Id::new(("set", side, s.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        let has = |x: Status| s.rows.iter().any(|r| r.is(x));
        let selected = !self.cl(side).selected.is_empty() && s.rows.iter().all(|r| self.cl(side).selected.contains(&r.id));
        backdrop(ui, p, rect, over, selected);
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        let (mid, is_open) = (rect.center().y - 1.0, self.set_open(side, s));
        icons::paint(ui.painter(), pos2(rect.left() + 9.0, mid), if is_open { Icon::Down } else { Icon::Right }, p.sub);
        let (n, done) = (s.rows.len(), s.rows.iter().filter(|r| r.is(Status::Done)).count());
        let failed = s.rows.iter().filter(|r| r.is(Status::Failed)).count();
        let mut text = if done == n { format!("{n} {}", things(side)) } else { format!("{done} of {n} {}", things(side)) };
        if failed > 0 {
            text += &format!(" · {failed} failed");
        }
        let end = figure(ui, pos2(rect.right() - 10.0 - slide(ui, &resp, over), mid), text, p.sub);
        let (cut, _) = write(ui, pos2(rect.left() + 21.0, mid), end - 14.0, s.name, theme::semibold(13.0), p.ink);
        if done < n && (done > 0 || has(Status::Active)) {
            // Counted by videos, as most of their sizes aren't known yet.
            let part = |r: &&Card| if r.is(Status::Done) { 1000 } else { r.done * 1000 / r.size.max(r.done).max(1) };
            under(ui, p, rect, ("set-bar", side, s.id), s.rows.iter().map(part).sum(), n as u64 * 1000, if has(Status::Active) { p.accent } else { p.faint });
        }
        if over {
            let mut child = buttons(ui, rect, ("set-acts", side, s.id));
            let ui = &mut child;
            if icons::button(ui, Icon::Close, if done == n { "Take off the list" } else { "Remove" }).clicked() {
                self.do_cards(ui.ctx(), side, &s.rows, Do::Remove);
            }
            if has(Status::Active) || has(Status::Queued) {
                if icons::button(ui, Icon::Pause, "Pause").clicked() {
                    self.do_cards(ui.ctx(), side, &s.rows, Do::Pause);
                }
            } else if has(Status::Paused) {
                if icons::button(ui, Icon::Play, "Resume").clicked() {
                    self.do_cards(ui.ctx(), side, &s.rows, Do::Resume);
                }
            } else if failed > 0 && icons::button(ui, Icon::Retry, "Try again").clicked() {
                self.do_cards(ui.ctx(), side, &s.rows, Do::Retry);
            }
            if done > 0 && icons::button(ui, Icon::Folder, "Open its folder").clicked() {
                self.do_cards(ui.ctx(), side, &s.rows, Do::Folder);
            }
        }
        let hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Menu(s.rows.iter().map(|r| r.id).collect(), at)),
            _ => resp.clicked().then_some(Hit::Show(s.id, !is_open)),
        };
        if cut {
            resp.on_hover_text(s.name);
        }
        hit
    }

    fn card_row(&mut self, ui: &mut Ui, p: &Palette, vv: &Cards, r: &Card, full: Rect, inside: bool) -> Option<Hit> {
        let (side, j) = (vv.side, r);
        let video = side == Side::Videos;
        let rect = if inside { full.with_min_x(full.left() + 15.0) } else { full };
        let resp = ui.interact(rect, egui::Id::new(("card", side, j.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        backdrop(ui, p, rect, over, self.cl(side).selected.contains(&j.id));
        let left = if video { self.picture(ui, p, r, rect) } else {
            tile(ui, p, rect, if j.extracted { Icon::Folder } else if j.packed && side != Side::Torrents { Icon::Extract } else if side == Side::Torrents && j.torrent.as_ref().is_some_and(|t| !t.film && !t.packed) { Icon::Magnet } else { torrents::icon(j).unwrap_or_else(|| icon_for(&j.name)) });
            rect.left() + NAME
        };
        let done = j.is(Status::Done);

        let by = if video { 9.5 } else { 9.0 };
        let (up, low) = (rect.center().y - by, rect.center().y + by);
        // It stays where it is when the rest makes room for the buttons.
        let (room, extract) = if j.can_extract() {
            let (x, clicked) = pill(ui, p, pos2(rect.right() - 10.0, rect.center().y), "Extract", ("extract", side, j.id));
            (rect.with_max_x(x - 2.0), clicked)
        } else {
            (rect, false)
        };
        let right = room.right() - 10.0 - slide(ui, &resp, over);
        let put = |y: f32, s: String, c: Color32| figure(ui, pos2(right, y), s, c);
        let paused = vv.paused;
        let status = j.status.unwrap_or(Status::Queued);
        let extracting = j.extracting();
        let (word, color) = match status {
            _ if extracting.is_some() => self::extracting(p, extracting.unwrap_or_default()),
            _ if j.task.is_some() => j.task.map(|(t, n)| (format!("{t} {n}%"), p.sub)).unwrap_or_default(),
            Status::Active if r.speed > 512.0 && j.done > 0 => {
                // Its share of the figure above, so the two never disagree.
                let all: f64 = vv.rows.iter().map(|r| r.speed).sum();
                let left = if r.speed > 2048.0 && j.size > j.done { format!(" · {}", fmt::time(((j.size - j.done) as f64 / r.speed) as u64)) } else { String::new() };
                (fmt::speed(vv.speed * r.speed / all) + &left, p.ink)
            }
            Status::Active if j.torrent.is_some() => (torrents::doing(j.torrent.as_deref()).into(), p.sub),
            Status::Active if j.done > 0 => ("Connecting".into(), p.sub),
            Status::Active => ("Starting".into(), p.sub),
            Status::Checking => (if video { "Finishing" } else { "Checking" }.into(), p.sub),
            Status::Queued if paused => ("Paused".into(), p.sub),
            Status::Queued => (r.again.map_or("Waiting".into(), |s| format!("Again in {}", fmt::time(s))), p.sub),
            Status::Paused => ("Paused".into(), p.sub),
            Status::Done if j.shares() && !paused => (j.torrent.as_ref().map(|t| t.up).filter(|u| *u > 512.0).map_or("Sharing".into(), |u| format!("{} up", fmt::speed(u))), p.ok),
            Status::Done => ("Done".into(), p.sub),
            Status::Failed => ("Failed".into(), p.danger),
        };
        let mut size = if let Some(x) = extracting { if x.size == 0 { fmt::size(j.size) } else { progress(x.done, x.size) } } else if j.size == 0 { String::new() } else if done || j.is(Status::Checking) { fmt::size(j.size) } else { progress(j.done, j.size) };
        if j.is(Status::Failed) {
            size.clear();
        }
        let (end_up, end_low) = (put(up, word, color), put(low, size, p.sub));
        let mut x = left;
        if j.high && j.open() {
            icons::paint(ui.painter(), pos2(x + 4.5, up), Icon::High, p.accent);
            x += 16.0;
        }
        let (cut, _) = write(ui, pos2(x, up), end_up - 14.0, &j.name, theme::semibold(13.0), p.ink);
        let x = left;
        let trouble = j.error.as_ref().filter(|_| !done && matches!(status, Status::Failed | Status::Queued));
        let (cut_low, _) = match (trouble, &j.note) {
            (Some(e), _) => write(ui, pos2(x, low), end_low - 14.0, e, theme::sans(12.0), if j.is(Status::Failed) { p.danger } else { p.warn }),
            _ if extracting.is_some() => {
                let s = extracting_line(extracting.unwrap_or_default());
                write(ui, pos2(left, low), end_low - 14.0, &s, theme::sans(12.0), p.sub)
            }
            (None, Some(n)) if done => write(ui, pos2(x, low), end_low - 14.0, n, theme::sans(12.0), p.warn),
            _ => write(ui, pos2(x, low), end_low - 14.0, &j.about, theme::sans(12.0), p.sub),
        };
        if let Some(x) = extracting.filter(|x| x.size > 0) {
            under(ui, p, rect, ("unpack-bar", side, j.id), x.done, x.size, p.accent);
        } else if j.done > 0 && !done {
            let color = match status {
                Status::Active | Status::Checking => p.accent,
                Status::Failed => p.danger,
                _ => p.faint,
            };
            let (part, all) = j.task.filter(|_| video).map_or((j.done, j.size), |(_, n)| (n as u64, 100));
            under(ui, p, rect, ("card-bar", side, j.id), part, all, color);
        } else {
            ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        }

        if over {
            let mut child = buttons(ui, room, ("card-acts", side, j.id));
            let ui = &mut child;
            let mut act = None;
            if extracting.is_some() {
                if icons::button(ui, Icon::Close, "Stop extracting; the archive stays").clicked() {
                    self.do_cards(ui.ctx(), side, &[r], Do::StopExtracting);
                }
                return self.card_hit(r, resp, cut || cut_low, trouble);
            }
            if icons::button(ui, Icon::Close, if done { "Take off the list" } else { "Remove" }).clicked() {
                act = Some(Do::Remove);
            }
            let (icon, tip, does) = match status {
                Status::Active | Status::Queued => (Icon::Pause, "Pause", Some(Do::Pause)),
                Status::Paused => (Icon::Play, "Resume", Some(Do::Resume)),
                Status::Failed => (Icon::Retry, "Try again", Some(Do::Retry)),
                Status::Done => (Icon::Folder, "Open its folder", Some(Do::Folder)),
                Status::Checking => (Icon::Pause, "", None),
            };
            if does.is_some() && icons::button(ui, icon, tip).clicked() {
                act = does;
            }
            let film = j.torrent.as_ref().is_some_and(|t| t.film) && !j.extracted;
            if side == Side::Torrents {
                if film && status != Status::Checking && icons::button(ui, Icon::Play, if done { "Play" } else { "Play while it downloads" }).clicked() {
                    act = Some(Do::Play);
                }
                if done && !j.extracted && icons::toggle(ui, Icon::Up, if j.shares() { "Stop sharing" } else { "Share with others" }, j.shares()).clicked() {
                    act = Some(Do::Share(!j.shares()));
                }
            } else if done && !j.extracted && icons::button(ui, if video { Icon::Play } else { Icon::File }, if video { "Play" } else { "Open" }).clicked() {
                act = Some(Do::Open);
            }
            if status == Status::Failed && side != Side::Torrents && icons::toggle(ui, Icon::Link, "Continue with a new link", j.stale).clicked() {
                act = Some(Do::Relink);
            }
            // There's only room for three.
            if !(film && side == Side::Torrents) && matches!(status, Status::Queued | Status::Paused | Status::Active) && icons::toggle(ui, Icon::High, if j.high { "Back to normal priority" } else { "High priority" }, j.high).clicked() {
                act = Some(Do::High(!j.high));
            }
            if let Some(a) = act {
                self.do_cards(ui.ctx(), side, &[r], a);
            }
        }
        if extract {
            self.do_cards(ui.ctx(), side, &[r], Do::Extract);
        }
        if resp.double_clicked() && done && !extract {
            self.do_cards(ui.ctx(), side, &[r], Do::Open);
        }
        self.card_hit(r, resp, cut || cut_low, trouble)
    }

    fn card_hit(&self, j: &Card, resp: egui::Response, cut: bool, trouble: Option<&String>) -> Option<Hit> {
        let hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Menu(vec![j.id], at)),
            _ => resp.clicked().then_some(Hit::Click(j.id)),
        };
        if cut {
            let more = trouble.or(j.note.as_ref()).map(|e| format!("\n{e}")).unwrap_or_default();
            resp.on_hover_text(format!("{}{more}", j.name));
        }
        hit
    }

    /// Where a finished download is, or its folder.
    fn where_it_is(&self, side: Side, r: &Card) -> Option<PathBuf> {
        if side == Side::Torrents { self.torrents.target(r.id) } else { r.target.clone() }
    }

    /// A video's picture, which plays it once it's there; returns where the
    /// text beside it starts.
    fn picture(&mut self, ui: &mut Ui, p: &Palette, j: &Card, rect: Rect) -> f32 {
        let r = j;
        let pic = Rect::from_min_size(pos2(rect.left() + 6.0, rect.center().y - PIC.y / 2.0 - 0.5), PIC);
        ui.painter().rect_filled(pic, 6, p.sunken);
        if !self.thumbs.paint(ui, pic, Key::Job(j.id), j.thumb.as_deref(), 6) {
            icons::paint(ui.painter(), pic.center(), if j.audio { Icon::Sound } else { Icon::Video }, p.faint);
        }
        if let Some(s) = j.secs {
            stamp(ui, pic, &fmt::clock(s), 9.5);
        }
        if j.is(Status::Done) {
            let play = ui.interact(pic, egui::Id::new(("play", j.id)), Sense::click());
            let t = w::hover_t(ui, &play, true);
            if t > 0.0 {
                ui.painter().rect_filled(pic, 6, Color32::from_black_alpha((130.0 * t) as u8));
                icons::paint_large(ui.painter(), pic.center(), Icon::Play, 1.5, Color32::WHITE.gamma_multiply(t));
            }
            if play.clicked() {
                self.do_cards(ui.ctx(), Side::Videos, &[r], Do::Open);
            }
        }
        pic.right() + 12.0
    }

    /// Says how to install what's missing.
    fn install_hint(&mut self, ui: &mut Ui, p: &Palette, missing: &[&str]) {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let many = missing.len() > 1;
            ui.label(RichText::new(format!("{} {} needed for videos, but {} installed.", missing.join(" and "), if many { "are" } else { "is" }, if many { "aren't" } else { "isn't" })).color(p.warn));
            ui.add_space(6.0);
            if w::button(ui, "Copy the command to install", Kind::Link, true).on_hover_text(INSTALL).clicked() {
                ui.ctx().copy_text(INSTALL.into());
            }
        });
    }
}

/// What a list's downloads are called.
fn things(side: Side) -> &'static str {
    match side {
        Side::Videos => "videos",
        Side::Torrents => "torrents",
        _ => "files",
    }
}

/// How extracting goes, in a word or with its speed.
pub(super) fn extracting(p: &Palette, x: Progress) -> (String, Color32) {
    match x {
        x if x.size == 0 => ("Waiting".into(), p.sub),
        x if x.done >= x.size => ("Finishing".into(), p.sub),
        x if x.done == 0 => ("Starting".into(), p.sub),
        x => {
            let now = if x.still { "Waiting for the disk".into() } else { fmt::speed(x.speed) };
            (x.left.map_or(now.clone(), |l| format!("{now} · {}", fmt::time(l.max(1)))), if x.still { p.sub } else { p.ink })
        }
    }
}

/// "12 of 114 files", as far as that's known.
pub(super) fn files_out(x: Progress) -> Option<String> {
    let n = |n: u64| list::thousands(n as usize);
    match x.files {
        (_, 0 | 1) if x.files.0 < 2 => None,
        (a, 0) => Some(format!("{} files", n(a))),
        (a, b) => Some(format!("{} of {} files", n(a), n(b))),
    }
}

/// What the line below the name says meanwhile.
pub(super) fn extracting_line(x: Progress) -> String {
    let mut s = if x.size == 0 { "Waiting to be extracted".into() } else if x.at.1 > 1 { format!("Extracting {} of {}", x.at.0, x.at.1) } else { "Extracting".to_string() };
    if let Some(f) = files_out(x).filter(|_| x.size > 0) {
        s += &format!(" · {f}");
    }
    s
}

/// A small button in a row that's always in sight, ending at `at`; returns
/// where it starts, and whether it was clicked.
pub(super) fn pill(ui: &Ui, p: &Palette, at: egui::Pos2, text: &str, id: impl std::hash::Hash + std::fmt::Debug) -> (f32, bool) {
    let g = ui.painter().layout_no_wrap(text.into(), theme::medium(12.0), Color32::PLACEHOLDER);
    let rect = Rect::from_min_max(pos2(at.x - g.size().x - 20.0, at.y - 12.0), pos2(at.x, at.y + 12.0));
    let r = ui.interact(rect, egui::Id::new(id), Sense::click());
    let t = w::hover_t(ui, &r, true);
    ui.painter().rect_filled(rect, 7, p.accent.gamma_multiply(0.16 + 0.84 * t));
    ui.painter().galley(rect.center() - g.size() / 2.0, g, mix(p.accent, Color32::WHITE, t));
    (rect.left(), r.clicked())
}

fn icon_for(name: &str) -> Icon {
    let e = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase());
    match e.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" => Icon::Video,
        "mp3" | "flac" | "m4a" | "ogg" | "opus" | "wav" => Icon::Sound,
        _ => Icon::File,
    }
}

/// What can be done with these, in the menu's order.
fn doable(side: Side, rows: &[&Card]) -> Vec<(&'static str, Do, Mark<'static>)> {
    let any = |s: &[Status]| rows.iter().any(|r| r.status.is_some_and(|x| s.contains(&x)));
    let all_done = rows.iter().all(|r| r.is(Status::Done));
    let same = rows.windows(2).all(|r| r[0].dest == r[1].dest);
    let coming: Vec<_> = rows.iter().filter(|r| r.open() && !r.is(Status::Checking)).collect();
    let high = coming.iter().all(|r| r.high);
    let one = rows.len() == 1;
    let torrent = side == Side::Torrents;
    let whole = rows.iter().all(|r| !r.extracted);
    let busy = rows.iter().any(|r| r.extracting().is_some());
    let shares = rows.iter().any(|r| r.shares());
    let kept = |t: &torrent::Row| t.j.share == Some(crate::engine::store::Share::Forever);
    let all_t = |f: &dyn Fn(&torrent::Row) -> bool| rows.iter().all(|r| r.torrent.as_ref().is_some_and(|t| f(t)));
    [
        (busy, "Stop extracting", Do::StopExtracting, Mark::None),
        (rows.iter().any(|r| r.can_extract()), "Extract", Do::Extract, Mark::None),
        (one && torrent && whole && all_t(&|t| t.film), if all_done { "Play" } else { "Play while it downloads" }, Do::Play, Mark::None),
        (one && all_done, if side == Side::Videos { "Play" } else { "Open" }, Do::Open, Mark::None),
        (same && any(&[Status::Done]), "Open its folder", Do::Folder, Mark::None),
        (any(&[Status::Active, Status::Queued]), "Pause", Do::Pause, Mark::None),
        (any(&[Status::Paused]), "Resume", Do::Resume, Mark::None),
        (any(&[Status::Failed]), "Try again", Do::Retry, Mark::None),
        (!coming.is_empty(), if high { "Normal priority" } else { "High priority" }, Do::High(!high), Mark::None),
        (any(&[Status::Queued, Status::Paused]), "Download next", Do::Next, Mark::None),
        (torrent && all_done && whole, if shares { "Stop sharing" } else { "Share with others" }, Do::Share(!shares), Mark::None),
        (torrent && whole, "Never stop sharing", Do::KeepSharing(!all_t(&kept)), if all_t(&kept) { Mark::Tick } else { Mark::None }),
        (torrent && !all_done, "Download in order", Do::InOrder(!all_t(&|t| t.j.sequential)), if all_t(&|t| t.j.sequential) { Mark::Tick } else { Mark::None }),
        (torrent && any(&[Status::Active]) || shares, "Look for more peers", Do::Announce, Mark::None),
        (torrent && whole, "Add trackers…", Do::Track, Mark::None),
        (torrent && whole && all_t(&|t| t.j.known), "Check the files", Do::Recheck, Mark::None),
        (torrent && whole, "Move to…", Do::Move, Mark::None),
        (torrent && whole && one && all_t(&|t| t.j.placed), "Rename…", Do::Rename, Mark::None),
        (one && !torrent && !all_done && !rows[0].is(Status::Checking), "Change link", Do::Relink, Mark::None),
        (side == Side::Files && rows.iter().all(|r| r.is(Status::Failed) && r.done > 0), "Start over", Do::Restart, Mark::None),
        (true, if one { "Copy link" } else { "Copy links" }, Do::CopyLink, Mark::None),
        (true, if all_done { "Take off the list" } else { "Remove" }, Do::Remove, Mark::Key("Del")),
        (torrent && all_done && whole, "Delete with files…", Do::Delete, Mark::None),
    ].into_iter().filter(|x| x.0).map(|x| (x.1, x.2, x.3)).collect()
}
