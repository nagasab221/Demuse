//! The file list.

use crate::unpack::{Progress, State};
use super::*;
use crate::engine::{OpRow, Row};
use crate::order::{Order, SortBy};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

/// A download, and a file or folder inside one.
const TOP: f32 = 52.0;
const ROW: f32 = 30.0;
/// The square with a download's icon, and where names start after it.
const TILE: f32 = 34.0;
pub(super) const NAME: f32 = 6.0 + TILE + 12.0;
const INDENT: f32 = 16.0;
/// Room for a row's buttons.
pub(super) const ACTS: f32 = 76.0;

/// What the list keeps between frames.
#[derive(Default)]
pub struct List {
    selected: HashSet<u64>,
    /// The download that was selected as a whole, by its heading.
    whole: Option<u64>,
    /// Where a Shift+click's range starts.
    anchor: Option<u64>,
    folded: HashSet<(u64, PathBuf)>,
    /// Downloads opened or closed by hand; the others are open until complete.
    opened: HashMap<u64, bool>,
    search: Option<String>,
    /// An open right-click menu: on the selected files, or on the list.
    menu: Option<egui::Pos2>,
    /// What's being extracted, or couldn't be.
    packed: HashMap<u64, State>,
    blank_menu: Option<egui::Pos2>,
    /// Rows in order, and what that was worked out from.
    sorted: Vec<usize>,
    from: u64,
}

/// A folder's files, those that are hidden included.
#[derive(Default)]
struct Dir {
    files: usize,
    ended: usize,
    size: u64,
    done: u64,
    active: bool,
}

enum Line<'a> {
    Op(&'a OpRow),
    Folder(u64, &'a Path),
    /// A file, and how far it's indented; a link to one file has no heading.
    File(&'a Row, f32),
}

/// What was clicked: files, by a plain or a right click.
enum Hit {
    Click(u64),
    Menu(Vec<u64>, egui::Pos2),
    /// A right click on a download's heading: all of it, listed or not.
    Whole(u64, egui::Pos2),
    Fold(u64, PathBuf),
    /// Open or close a download.
    Show(u64, bool),
}

/// What rows need to know about the whole list.
struct Look {
    /// A file with high priority is taking the connections.
    yielding: bool,
    dates: bool,
    searching: bool,
    packed: HashMap<u64, State>,
}

impl Look {
    fn extracting(&self, r: &Row) -> Option<Progress> {
        match self.packed.get(&r.id) {
            Some(State::Running(x)) => Some(*x),
            Some(State::Waiting) => Some(Progress::default()),
            _ => None,
        }
    }

    /// Whether there's a button for it: not while it's at it.
    fn can_extract(&self, r: &Row) -> bool {
        can_extract(r) && self.extracting(r).is_none()
    }

    /// Why it isn't extracted.
    fn trouble(&self, r: &Row) -> Option<String> {
        match self.packed.get(&r.id) {
            Some(State::Failed(e)) => Some(e.clone()),
            Some(State::Password) => Some("Needs a password to be extracted".into()),
            _ => None,
        }
    }
}

fn can_extract(r: &Row) -> bool {
    r.status == Status::Done && !r.extracted && unpack::is_archive(&r.name)
}

/// Things to do with the selected files.
enum Act {
    Open,
    Folder,
    Pause,
    Resume,
    Retry,
    High(bool),
    Next,
    Copy,
    Relink,
    Remove,
    Extract,
    StopExtracting,
}

impl App {
    pub(super) fn files(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        if v.rows.is_empty() {
            w::hairline(ui);
            let rect = ui.available_rect_before_wrap();
            let c = rect.center();
            ui.painter().text(c - vec2(0.0, 12.0), Align2::CENTER_CENTER, "Nothing to download", theme::medium(14.0), p.ink);
            ui.painter().text(c + vec2(0.0, 10.0), Align2::CENTER_CENTER, "Paste a link above, or anywhere in this window", theme::sans(12.5), p.sub);
            self.blank(ui, v, rect, &[]);
            return;
        }
        self.arrange(v);
        self.list.packed = self.unpacker.view().into_iter().filter(|x| x.0.0 == unpack::List::Mega).map(|x| (x.0.1, x.1)).collect();
        let find = self.list.search.as_deref().unwrap_or("").trim().to_lowercase();
        let here: HashSet<u64> = v.ops.iter().filter(|o| self.filter.has(o)).map(|o| o.id).collect();
        let titles: HashMap<u64, String> = if find.is_empty() { HashMap::new() } else { v.ops.iter().map(|o| (o.id, o.title.to_lowercase())).collect() };
        let shows = |r: &Row| here.contains(&r.op) && self.filter.shows(r.status) && (find.is_empty() || r.name.to_lowercase().contains(&find) || titles.get(&r.op).is_some_and(|t| t.contains(&find)) || folder_name(v, &r.folder).to_lowercase().contains(&find));
        let shown: Vec<&Row> = self.list.sorted.iter().map(|i| &v.rows[*i]).filter(|r| shows(r)).collect();
        // Only what's in sight can be selected, so nothing is removed unseen,
        // or else a whole download by its heading.
        let mut ids: HashSet<u64> = shown.iter().map(|r| r.id).collect();
        if self.list.whole.is_some_and(|op| shown.iter().any(|r| r.op == op)) {
            ids.extend(v.rows.iter().filter(|r| Some(r.op) == self.list.whole).map(|r| r.id));
        }
        self.list.selected.retain(|i| ids.contains(i));
        self.list_keys(ui, v, &shown);

        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            if self.list.selected.len() > 1 { self.selection_bar(ui, p, v) } else { self.tabs(ui, v) }
        });
        if let Some(mut s) = self.list.search.take() {
            ui.add_space(2.0);
            let r = w::field(ui, "search", &mut s, "Search names and folders", ui.available_width());
            ui.add_space(4.0);
            if !(r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                self.list.search = Some(s);
            }
        }
        ui.add_space(4.0);
        w::hairline(ui);

        let group = v.settings.order.group;
        let mut folders: HashMap<(u64, &Path), Dir> = HashMap::new();
        if group {
            for r in &v.rows {
                let f = folders.entry((r.op, &r.folder)).or_default();
                f.files += 1;
                f.ended += (r.status == Status::Done) as usize;
                f.size += r.size;
                f.active |= matches!(r.status, Status::Active | Status::Checking);
                f.done += if r.status == Status::Checking { r.size } else { r.done };
            }
        }
        // A download's only folder needs no heading of its own.
        let mut several: HashMap<u64, usize> = HashMap::new();
        folders.keys().for_each(|(op, _)| *several.entry(*op).or_default() += 1);
        let ops: HashMap<u64, &OpRow> = v.ops.iter().map(|o| (o.id, o)).collect();
        let mut lines: Vec<Line> = Vec::with_capacity(shown.len());
        let (mut in_op, mut in_folder, mut open) = (None, None, true);
        for r in &shown {
            let Some(op) = ops.get(&r.op) else { continue };
            if op.files == 1 && r.name == op.title {
                lines.push(Line::File(r, 0.0));
                continue;
            }
            if in_op != Some(r.op) {
                lines.push(Line::Op(op));
                // While searching, what's folded shows what it has all the same.
                open = !find.is_empty() || self.is_open(op);
                (in_op, in_folder) = (Some(r.op), None);
            }
            if !open {
                continue;
            }
            let sub = several.get(&r.op).is_some_and(|n| *n > 1);
            if sub && in_folder != Some(&r.folder) {
                lines.push(Line::Folder(r.op, &r.folder));
                in_folder = Some(&r.folder);
            }
            if !sub || !find.is_empty() || !self.list.folded.contains(&(r.op, r.folder.clone())) {
                lines.push(Line::File(r, if sub { NAME + INDENT } else { NAME }));
            }
        }
        let look = Look {
            yielding: v.rows.iter().any(|r| r.high && r.status == Status::Active && r.conns > 0),
            dates: v.settings.order.by == SortBy::Date,
            searching: !find.is_empty(),
            packed: self.list.packed.clone(),
        };
        let area = ui.available_rect_before_wrap();
        if lines.is_empty() && !find.is_empty() {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, "No files match", theme::sans(12.5), p.sub);
        }
        self.blank(ui, v, area, &shown);
        let mut hit = None;
        let tall = |l: &Line| if matches!(l, Line::Op(_) | Line::File(_, 0.0)) { TOP } else { ROW };
        egui::ScrollArea::vertical().id_salt("files").auto_shrink(false).show(ui, |ui| {
            let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), lines.iter().map(tall).sum()), Sense::hover());
            let (mut y, seen) = (all.top(), ui.clip_rect());
            for (n, l) in lines.iter().enumerate() {
                let rect = Rect::from_min_size(pos2(all.left(), y), vec2(all.width(), tall(l)));
                y = rect.bottom();
                if !rect.intersects(seen) {
                    continue;
                }
                // Downloads are set apart, not their files.
                if n > 0 && tall(l) == TOP {
                    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, p.line));
                }
                let h = match l {
                    Line::Op(o) => self.op_row(ui, p, v, o, &look, rect),
                    Line::File(r, 0.0) => self.lone_row(ui, p, v, r, &look, rect),
                    Line::File(r, indent) => self.row(ui, p, v, r, &look, rect.with_min_x(rect.left() + indent)),
                    Line::Folder(op, f) => self.folder_row(ui, p, v, (*op, f), &folders[&(*op, *f)], &shown, rect.with_min_x(rect.left() + NAME)),
                };
                hit = hit.take().or(h);
            }
        });
        let right = matches!(hit, Some(Hit::Menu(..) | Hit::Whole(..)));
        match hit {
            Some(Hit::Click(id)) => {
                self.list.whole = None;
                self.select(ui.input(|i| i.modifiers), id, &lines);
            }
            Some(Hit::Whole(op, at)) => {
                self.list.whole = Some(op);
                self.list.selected = v.rows.iter().filter(|r| r.op == op).map(|r| r.id).collect();
                self.list.menu = Some(at);
            }
            Some(Hit::Menu(ids, at)) => {
                // Inside the selection it's about all of that.
                if !ids.iter().all(|i| self.list.selected.contains(i)) {
                    self.list.whole = None;
                    self.list.anchor = ids.first().copied();
                    self.list.selected = ids.into_iter().collect();
                }
                self.list.menu = Some(at);
            }
            Some(Hit::Fold(op, f)) => {
                let f = (op, f);
                if !self.list.folded.remove(&f) {
                    self.list.folded.insert(f);
                }
            }
            Some(Hit::Show(op, open)) => {
                self.list.opened.insert(op, open);
            }
            None => {}
        }
        let mut at = self.list.menu;
        w::menu_at(ui.ctx(), "file-menu", &mut at, right, 190.0, |ui| self.file_menu(ui, v, &shown));
        self.list.menu = at;
    }

    fn searching(&self) -> bool {
        self.list.search.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    fn is_open(&self, o: &OpRow) -> bool {
        self.list.opened.get(&o.id).copied().unwrap_or(!o.complete())
    }

    /// Sorts the rows within their downloads, but only when something about
    /// their order has changed.
    fn arrange(&mut self, v: &View) {
        let mut h = DefaultHasher::new();
        v.settings.order.hash(&mut h);
        v.rows.iter().for_each(|r| (r.id, r.time).hash(&mut h));
        v.ops.iter().for_each(|o| o.id.hash(&mut h));
        let from = h.finish();
        if from != self.list.from || self.list.sorted.len() != v.rows.len() {
            let names: Vec<String> = if v.settings.order.group { v.rows.iter().map(|r| folder_name(v, &r.folder)).collect() } else { vec![] };
            let about = |i: usize| (v.rows[i].name.as_str(), v.rows[i].size, v.rows[i].time);
            self.list.sorted = v.settings.order.arrange(v.rows.len(), about, |i| &names[i]);
            let place: HashMap<u64, usize> = v.ops.iter().enumerate().map(|(n, o)| (o.id, n)).collect();
            self.list.sorted.sort_by_key(|i| place.get(&v.rows[*i].op));
            self.list.from = from;
        }
    }

    fn select(&mut self, keys: egui::Modifiers, id: u64, lines: &[Line]) {
        let files = || lines.iter().filter_map(|l| if let Line::File(r, _) = l { Some(r.id) } else { None });
        let place = |id: u64| files().position(|i| i == id);
        let sel = &mut self.list.selected;
        match self.list.anchor.and_then(place).zip(place(id)) {
            Some((a, b)) if keys.shift => {
                if !keys.command {
                    sel.clear();
                }
                sel.extend(files().skip(a.min(b)).take(a.abs_diff(b) + 1));
                return;
            }
            _ if keys.command => {
                if !sel.remove(&id) {
                    sel.insert(id);
                }
            }
            _ => *sel = HashSet::from([id]),
        }
        self.list.anchor = Some(id);
    }

    fn list_keys(&mut self, ui: &Ui, v: &View, shown: &[&Row]) {
        let ctx = ui.ctx();
        // Not while typing, or with a menu or a question open.
        let menu = self.list.menu.is_some() || self.list.blank_menu.is_some() || egui::Popup::is_any_open(ctx);
        if ctx.memory(|m| m.focused()).is_some() || menu || self.asking() || v.power_in.is_some() || v.notice.is_some() {
            return;
        }
        let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if key(egui::Modifiers::COMMAND, egui::Key::F) {
            self.open_search(ctx);
        }
        if key(egui::Modifiers::COMMAND, egui::Key::A) {
            self.list.selected = shown.iter().map(|r| r.id).collect();
        }
        if key(egui::Modifiers::NONE, egui::Key::Delete) {
            self.act(ctx, v, Act::Remove);
        }
        if key(egui::Modifiers::NONE, egui::Key::Escape) {
            if self.list.selected.is_empty() { self.list.search = None } else { self.list.selected.clear() }
        }
    }

    fn open_search(&mut self, ctx: &egui::Context) {
        self.list.search.get_or_insert_default();
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("search")));
    }

    /// The tabs, and what concerns the whole list.
    fn tabs(&mut self, ui: &mut Ui, v: &View) {
        // Downloads, as that's what the list is made of.
        let count = |f: Filter| v.ops.iter().filter(|o| f.has(o)).count();
        ui.spacing_mut().item_spacing.x = 16.0;
        for (f, label) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Waiting, "Waiting"), (Filter::Done, "Done"), (Filter::Failed, "Failed")] {
            let c = count(f);
            if f != Filter::All && c == 0 && self.filter != f {
                continue;
            }
            if w::tab(ui, &format!("{label} {c}"), self.filter == f).clicked() {
                (self.filter, self.list.whole) = (f, None);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let paused = v.settings.paused;
            if paused || v.rows.iter().any(|r| !matches!(r.status, Status::Done | Status::Failed)) {
                let (label, kind) = if paused { ("Resume all", Kind::Primary) } else { ("Pause all", Kind::Soft) };
                if w::button(ui, label, kind, true).clicked() {
                    self.eng.pause_all(!paused);
                }
            }
            let r = icons::button(ui, Icon::Sort, "Sort and tidy");
            w::menu(&r, 190.0, false, |ui| self.sort_menu(ui, v));
            if icons::toggle(ui, Icon::Search, "Search (Ctrl+F)", self.list.search.is_some()).clicked() {
                if self.list.search.take().is_none() {
                    self.open_search(ui.ctx());
                }
            }
            ui.add_space(4.0);
            // Also in the menu, for when there's no room here.
            let (failed, done) = (count(Filter::Failed), count(Filter::Done));
            if failed > 0 && self.filter != Filter::Done && ui.available_width() > 80.0 {
                if w::button(ui, "Retry failed", Kind::Quiet, true).clicked() {
                    self.eng.retry_failed();
                }
            } else if done > 0 && ui.available_width() > 90.0 && w::button(ui, "Clear finished", Kind::Quiet, true).on_hover_text("Takes finished downloads off this list; the files stay").clicked() {
                self.eng.clear_done();
            }
        });
    }

    fn sort_menu(&mut self, ui: &mut Ui, v: &View) {
        if let Some(o) = order_menu(ui, v.settings.order, Some("Order added")) {
            self.eng.set(|s| s.order = o);
        }
        let has = |s: Status| v.rows.iter().any(|r| r.status == s);
        let finished = v.ops.iter().any(|o| o.complete());
        if has(Status::Failed) || finished {
            w::menu_line(ui);
        }
        if has(Status::Failed) && w::menu_item(ui, "Retry failed", Mark::None) {
            self.eng.retry_failed();
        }
        if finished && w::menu_item(ui, "Clear finished", Mark::None) {
            self.eng.clear_done();
        }
    }

    /// Takes the tabs' place while several files are selected.
    fn selection_bar(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let rows = self.chosen(v);
        let size = rows.iter().map(|r| r.size).sum();
        ui.label(RichText::new(format!("{} selected", rows.len())).font(theme::medium(12.5)));
        ui.label(RichText::new(fmt::size(size)).font(theme::sans(12.0)).color(p.sub));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if icons::button(ui, Icon::Close, "Select nothing (Esc)").clicked() {
                self.list.selected.clear();
            }
            for (name, act, _) in acts(&rows, &self.list.packed).into_iter().rev() {
                if matches!(act, Act::Pause | Act::Resume | Act::Retry | Act::High(_) | Act::Remove) && w::button(ui, name, Kind::Quiet, true).clicked() {
                    self.act(ui.ctx(), v, act);
                }
            }
        });
    }

    fn chosen<'a>(&self, v: &'a View) -> Vec<&'a Row> {
        self.list.sorted.iter().filter_map(|i| v.rows.get(*i)).filter(|r| self.list.selected.contains(&r.id)).collect()
    }

    fn file_menu(&mut self, ui: &mut Ui, v: &View, shown: &[&Row]) {
        let rows = self.chosen(v);
        for (name, act, key) in acts(&rows, &self.list.packed) {
            if matches!(act, Act::Remove) {
                if rows.len() < shown.len() && w::menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
                    self.list.selected = shown.iter().map(|r| r.id).collect();
                }
                w::menu_line(ui);
            }
            if w::menu_item(ui, name, key) {
                self.act(ui.ctx(), v, act);
            }
        }
    }

    /// Clicks beside the files: a left one selects nothing, a right one opens
    /// a menu about the list.
    fn blank(&mut self, ui: &mut Ui, v: &View, area: Rect, shown: &[&Row]) {
        let r = ui.interact(area, egui::Id::new("list-blank"), Sense::click());
        if r.clicked() {
            self.list.selected.clear();
        }
        let new = r.secondary_clicked();
        if new {
            self.list.blank_menu = r.interact_pointer_pos();
        }
        let mut at = self.list.blank_menu;
        w::menu_at(ui.ctx(), "list-menu", &mut at, new, 190.0, |ui| {
            if w::menu_item(ui, "Paste link", Mark::Key("Ctrl+V")) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            if !shown.is_empty() && w::menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
                self.list.selected = shown.iter().map(|r| r.id).collect();
            }
            if !v.rows.is_empty() {
                let paused = v.settings.paused;
                if w::menu_item(ui, if paused { "Resume all" } else { "Pause all" }, Mark::None) {
                    self.eng.pause_all(!paused);
                }
                w::menu_line(ui);
                self.sort_menu(ui, v);
            }
        });
        self.list.blank_menu = at;
    }

    /// Does something with the selected files.
    fn act(&mut self, ctx: &egui::Context, v: &View, act: Act) {
        let rows = self.chosen(v);
        let Some(first) = rows.first() else { return };
        let ids: Vec<u64> = rows.iter().map(|r| r.id).collect();
        let only = |s: Status| rows.iter().filter(|r| r.status == s).map(|r| r.id).collect::<Vec<_>>();
        match act {
            Act::Open => open_path(&first.target),
            Act::Extract => match rows[..] {
                [r] => self.extract_mega(r),
                _ => rows.iter().filter(|r| can_extract(r)).for_each(|r| self.unpacker.add(unpack::List::Mega, r.id, None)),
            },
            Act::StopExtracting => ids.iter().for_each(|i| self.unpacker.cancel(unpack::List::Mega, *i)),
            Act::Folder if rows.len() == 1 && first.extracted => open_path(&first.target),
            Act::Folder => open_path(&common_place(rows.iter().copied())),
            Act::Pause => self.eng.pause(&ids),
            Act::Resume => self.eng.resume(&only(Status::Paused)),
            Act::Retry => self.eng.resume(&only(Status::Failed)),
            Act::High(on) => self.eng.set_high(&ids, on),
            Act::Next => self.eng.move_to_top(&ids),
            Act::Relink => self.relink = Some(relink::Relink::new(Side::Mega, first.id, &first.name)),
            Act::Copy => ctx.copy_text(rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join("\n")),
            Act::Remove => self.ask_remove(v, &rows),
        }
    }

    /// Removes files, after a question if that loses anything.
    fn ask_remove(&mut self, v: &View, rows: &[&Row]) {
        let ids: Vec<u64> = rows.iter().map(|r| r.id).collect();
        let open: Vec<_> = rows.iter().filter(|r| r.status != Status::Done).collect();
        let done = open.iter().map(|r| r.done).sum();
        if done > 20 << 20 || open.len() > 1 {
            let whole = v.ops.iter().find(|o| o.files == rows.len() && rows.iter().all(|r| r.op == o.id));
            let (question, name) = match whole {
                Some(o) => ("Remove this download?", o.title.clone()),
                None if rows.len() == 1 => ("Remove this file?", rows[0].name.clone()),
                None => ("Remove these files?", format!("{} files", rows.len())),
            };
            self.removing = Some(Removal { ids, question, name, lost: done, kept: rows.len() - open.len(), side: Side::Mega, anew: false, files: None });
        } else {
            self.eng.remove(&ids);
        }
    }

    /// A download of several files.
    fn op_row(&mut self, ui: &mut Ui, p: &Palette, v: &View, o: &OpRow, look: &Look, rect: Rect) -> Option<Hit> {
        let resp = ui.interact(rect, egui::Id::new(("op", o.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        let files = || v.rows.iter().filter(|r| r.op == o.id);
        let selected = !self.list.selected.is_empty() && files().all(|r| self.list.selected.contains(&r.id));
        backdrop(ui, p, rect, over, selected);
        let open = self.is_open(o);
        let (up, low) = (rect.center().y - 9.0, rect.center().y + 9.0);
        tile(ui, p, rect, Icon::Folder);
        let right = rect.right() - 10.0 - slide(ui, &resp, over);

        let (word, color) = if o.speed > 512.0 {
            // Its share of the figures above, so the two never disagree.
            let share = o.speed / v.ops.iter().map(|o| o.speed).sum::<f64>();
            let lately = self.typical(v) * share;
            let left = if lately > 2048.0 && !v.settings.paused { format!(" · {}", fmt::time(((o.size - o.done) as f64 / lately) as u64)) } else { String::new() };
            (fmt::speed(v.speed * share) + &left, p.ink)
        } else if o.left == 0 && o.failed > 0 {
            ("Failed".into(), p.danger)
        } else {
            let word = match o {
                _ if o.left == 0 => "Done",
                _ if o.running > 0 && o.conns > 0 => "Connecting",
                _ if o.running > 0 && look.yielding && !o.high => "Waiting",
                _ if o.running > 0 => "Starting",
                _ if o.active => "Checking",
                _ if v.settings.paused || !o.queued => "Paused",
                _ => "Waiting",
            };
            (word.into(), p.sub)
        };
        let end_up = figure(ui, pos2(right, up), word, color);
        let end_low = figure(ui, pos2(right, low), if o.complete() { fmt::size(o.size) } else { progress(o.done, o.size) }, p.sub);
        let mut x = rect.left() + NAME;
        if o.high && o.left > 0 {
            icons::paint(ui.painter(), pos2(x + 4.5, up), Icon::High, p.accent);
            x += 16.0;
        }
        let (cut, end) = write(ui, pos2(x, up), end_up - 34.0, &o.title, theme::semibold(13.0), p.ink);
        icons::paint(ui.painter(), pos2(end + 12.0, up + 0.5), if open || look.searching { Icon::Down } else { Icon::Right }, if over { p.ink } else { p.sub });
        let (_, end) = write(ui, pos2(rect.left() + NAME, low), end_low - 14.0, &how_many(o.finished, o.files), theme::sans(12.0), p.sub);
        if o.failed > 0 {
            write(ui, pos2(end, low), end_low - 14.0, &format!(" · {} failed", o.failed), theme::sans(12.0), p.danger);
        }
        if !o.complete() && (o.done > 0 || o.active) {
            under(ui, p, rect, ("op-bar", o.id), o.done, o.size, if o.active { p.accent } else { p.faint });
        }

        if over {
            let mut child = buttons(ui, rect, ("op-buttons", o.id));
            let ui = &mut child;
            let ids = || files().map(|r| r.id).collect::<Vec<_>>();
            if icons::button(ui, Icon::Close, if o.complete() { "Take off the list" } else { "Remove" }).clicked() {
                self.ask_remove(v, &files().collect::<Vec<_>>());
            }
            if o.complete() {
                if icons::button(ui, Icon::Folder, "Open its folder").clicked() {
                    open_path(&common_place(files()));
                }
            } else if o.left == 0 {
                if icons::button(ui, Icon::Retry, "Try again").clicked() {
                    self.eng.resume(&files().filter(|r| r.status == Status::Failed).map(|r| r.id).collect::<Vec<_>>());
                }
            } else {
                if o.running > 0 || o.queued {
                    if icons::button(ui, Icon::Pause, "Pause").clicked() {
                        self.eng.pause(&ids());
                    }
                } else if !o.active && icons::button(ui, Icon::Play, "Resume").clicked() {
                    self.eng.resume(&files().filter(|r| r.status == Status::Paused).map(|r| r.id).collect::<Vec<_>>());
                }
                let tip = if o.high { "Back to normal priority" } else { "High priority" };
                if icons::toggle(ui, Icon::High, tip, o.high).clicked() {
                    self.eng.set_high(&ids(), !o.high);
                }
            }
        }
        let hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Whole(o.id, at)),
            _ => resp.clicked().then_some(Hit::Show(o.id, !open)),
        };
        if cut {
            resp.on_hover_text(&o.title);
        }
        hit
    }

    #[allow(clippy::too_many_arguments)]
    fn folder_row(&mut self, ui: &mut Ui, p: &Palette, v: &View, (op, path): (u64, &Path), f: &Dir, shown: &[&Row], rect: Rect) -> Option<Hit> {
        let resp = ui.interact(rect, egui::Id::new(("folder", op, path)), Sense::click());
        let files = || shown.iter().filter(|r| r.op == op && r.folder == path).map(|r| r.id);
        let selected = !self.list.selected.is_empty() && files().all(|i| self.list.selected.contains(&i));
        backdrop(ui, p, rect.with_min_x(rect.left() - 8.0), resp.hovered(), selected);
        let mid = rect.center().y;
        let folded = self.list.folded.contains(&(op, path.into()));
        icons::paint(ui.painter(), pos2(rect.left() + 4.0, mid), if folded && !self.searching() { Icon::Right } else { Icon::Down }, p.sub);
        let done = f.ended == f.files;
        let size = if done { fmt::size(f.size) } else { progress(f.done, f.size) };
        let end = figure(ui, pos2(rect.right() - 10.0, mid), format!("{} · {size}", how_many(f.ended, f.files)), p.sub);
        let title = folder_name(v, path);
        let (cut, _) = write(ui, pos2(rect.left() + INDENT, mid), end - 14.0, &title, theme::medium(12.5), p.ink);
        if !done && (f.done > 0 || f.active) {
            under(ui, p, rect, ("folder-bar", op, path), f.done, f.size, if f.active { p.accent } else { p.faint });
        }
        let hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Menu(files().collect(), at)),
            _ => resp.clicked().then(|| Hit::Fold(op, path.into())),
        };
        if cut {
            resp.on_hover_text(title);
        }
        hit
    }

    /// A link to one file: a download by itself, and it looks like one.
    fn lone_row(&mut self, ui: &mut Ui, p: &Palette, v: &View, r: &Row, look: &Look, rect: Rect) -> Option<Hit> {
        let resp = ui.interact(rect, egui::Id::new(("file", r.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        backdrop(ui, p, rect, over, self.list.selected.contains(&r.id));
        let (up, low) = (rect.center().y - 9.0, rect.center().y + 9.0);
        tile(ui, p, rect, if r.extracted { Icon::Folder } else if unpack::is_archive(&r.name) { Icon::Extract } else { Icon::File });
        // It stays where it is when the rest makes room for the buttons.
        let (room, extract) = if look.can_extract(r) {
            let (x, clicked) = cards::pill(ui, p, pos2(rect.right() - 10.0, rect.center().y), "Extract", ("extract", r.id));
            (rect.with_max_x(x - 2.0), clicked)
        } else {
            (rect, false)
        };
        let right = room.right() - 10.0 - slide(ui, &resp, over);
        let (word, color) = state(p, v, r, look);
        let end_up = figure(ui, pos2(right, up), word, color);
        let busy = look.extracting(r);
        let size = match r.status {
            _ if busy.is_some_and(|x| x.size > 0) => busy.map(|x| progress(x.done, x.size)).unwrap_or_default(),
            Status::Done | Status::Checking => fmt::size(r.size),
            _ => progress(r.done, r.size),
        };
        let end_low = figure(ui, pos2(right, low), size, p.sub);
        let mut x = rect.left() + NAME;
        if r.high && !matches!(r.status, Status::Done | Status::Checking) {
            icons::paint(ui.painter(), pos2(x + 4.5, up), Icon::High, p.accent);
            x += 16.0;
        }
        let (cut, _) = write(ui, pos2(x, up), end_up - 14.0, &r.name, theme::semibold(13.0), p.ink);
        let (about, color) = match r.error.as_ref().filter(|_| r.status == Status::Failed) {
            Some(e) => (e.clone(), p.danger),
            None if busy.is_some() => (cards::extracting_line(busy.unwrap_or_default()), p.sub),
            None if r.extracted => (format!("Extracted to {}", r.target.file_name().unwrap_or_default().to_string_lossy()), p.sub),
            None if look.trouble(r).is_some() => (look.trouble(r).unwrap_or_default(), p.warn),
            None => {
                let kind = Path::new(&r.name).extension().filter(|e| e.len() <= 5).map_or("File".into(), |e| format!("{} file", e.to_string_lossy().to_uppercase()));
                (if look.dates && r.time > 0 { format!("{kind} · {}", fmt::date(r.time)) } else { kind }, p.sub)
            }
        };
        let (cut_low, _) = write(ui, pos2(rect.left() + NAME, low), end_low - 14.0, &about, theme::sans(12.0), color);
        file_bar(ui, p, rect, r, look);
        self.file_buttons(ui, v, r, look, room, over);
        if extract {
            self.extract_mega(r);
            return None;
        }
        file_hit(ui, r, resp, cut || cut_low)
    }

    /// A file inside a download.
    fn row(&mut self, ui: &mut Ui, p: &Palette, v: &View, r: &Row, look: &Look, rect: Rect) -> Option<Hit> {
        // Known by its file, so a click holds when the list moves under it.
        let resp = ui.interact(rect, egui::Id::new(("file", r.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        backdrop(ui, p, rect.with_min_x(rect.left() - 8.0), over, self.list.selected.contains(&r.id));
        let mid = rect.center().y;
        // It stays where it is when the rest makes room for the buttons.
        let (room, extract) = if look.can_extract(r) {
            let (x, clicked) = cards::pill(ui, p, pos2(rect.right() - 10.0, rect.center().y), "Extract", ("extract", r.id));
            (rect.with_max_x(x - 2.0), clicked)
        } else {
            (rect, false)
        };
        let right = room.right() - 10.0 - slide(ui, &resp, over);
        let end = match r.status {
            Status::Failed => {
                let msg = r.error.as_deref().unwrap_or("Failed");
                let mut job = egui::text::LayoutJob::simple_singleline(msg.into(), theme::sans(12.0), p.danger);
                job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() * 0.6);
                let g = ui.painter().layout_job(job);
                let x = right - g.size().x;
                ui.painter().galley(pos2(x, mid - g.size().y / 2.0), g, p.danger);
                x
            }
            Status::Done if look.extracting(r).is_some_and(|x| x.size > 0) => {
                let x = look.extracting(r).unwrap_or_default();
                let end = figure(ui, pos2(right, mid), state(p, v, r, look).0, p.ink);
                let files = cards::files_out(x).map(|f| format!("{f} · ")).unwrap_or_default();
                figure(ui, pos2((right - 72.0).min(end - 16.0), mid), files + &progress(x.done, x.size), p.sub)
            }
            Status::Done => {
                icons::paint(ui.painter(), pos2(right - 6.0, mid), if r.extracted { Icon::Folder } else { Icon::Tick }, p.sub);
                let mut end = figure(ui, pos2(right - 26.0, mid), fmt::size(r.size), p.sub);
                if look.dates && r.time > 0 {
                    end = figure(ui, pos2(end.min(right - 90.0) - 14.0, mid), fmt::date(r.time), p.sub);
                }
                if let Some(e) = look.trouble(r) {
                    end = figure(ui, pos2(end - 14.0, mid), if e.chars().count() > 34 { "Couldn't be extracted".into() } else { e }, p.warn);
                }
                end
            }
            _ => {
                let (word, color) = state(p, v, r, look);
                let word_end = figure(ui, pos2(right, mid), word, color);
                let mut end = figure(ui, pos2((right - 72.0).min(word_end - 16.0), mid), if r.status == Status::Checking { fmt::size(r.size) } else { so_far(r.done, r.size) }, p.sub);
                if look.dates && r.time > 0 && rect.width() > 520.0 {
                    end = figure(ui, pos2(end - 16.0, mid), fmt::date(r.time), p.sub);
                }
                end
            }
        };
        let mut x = rect.left();
        if r.high && !matches!(r.status, Status::Done | Status::Checking) {
            icons::paint(ui.painter(), pos2(x + 4.5, mid), Icon::High, p.accent);
            x += 16.0;
        }
        let calm = matches!(r.status, Status::Queued | Status::Paused);
        let (cut, _) = write(ui, pos2(x, mid), end - 14.0, &r.name, theme::sans(12.5), if calm { p.ink.gamma_multiply(0.75) } else { p.ink });
        file_bar(ui, p, rect, r, look);
        self.file_buttons(ui, v, r, look, room, over);
        if extract {
            self.extract_mega(r);
            return None;
        }
        let resp = match look.trouble(r) {
            Some(e) => resp.on_hover_text(e),
            None => resp,
        };
        file_hit(ui, r, resp, cut)
    }

    fn extract_mega(&mut self, r: &Row) {
        if self.list.packed.get(&r.id) == Some(&State::Password) {
            self.prompt = Some(torrents::Prompt::password(unpack::List::Mega, r.id, &r.name));
        } else {
            self.unpacker.add(unpack::List::Mega, r.id, None);
        }
    }

    fn file_buttons(&mut self, ui: &mut Ui, v: &View, r: &Row, look: &Look, rect: Rect, over: bool) {
        if !over {
            return;
        }
        let mut child = buttons(ui, rect, r.id);
        let ui = &mut child;
        if look.extracting(r).is_some() {
            if icons::button(ui, Icon::Close, "Stop extracting; the archive stays").clicked() {
                self.unpacker.cancel(unpack::List::Mega, r.id);
            }
            return;
        }
        if icons::button(ui, Icon::Close, if r.status == Status::Done { "Take off the list" } else { "Remove" }).clicked() {
            self.ask_remove(v, &[r]);
        }
        match r.status {
            Status::Active | Status::Queued => {
                if icons::button(ui, Icon::Pause, "Pause").clicked() {
                    self.eng.pause(&[r.id]);
                }
            }
            Status::Paused => {
                if icons::button(ui, Icon::Play, "Resume").clicked() {
                    self.eng.resume(&[r.id]);
                }
            }
            Status::Failed => {
                if icons::button(ui, Icon::Retry, "Try again").clicked() {
                    self.eng.resume(&[r.id]);
                }
            }
            Status::Done => {
                if icons::button(ui, Icon::Folder, "Open its folder").clicked() {
                    open_path(if r.extracted { &r.target } else { r.target.parent().unwrap_or(&r.target) });
                }
            }
            Status::Checking => {}
        }
        if matches!(r.status, Status::Queued | Status::Paused | Status::Active) {
            let tip = if r.high { "Back to normal priority" } else { "High priority" };
            if icons::toggle(ui, Icon::High, tip, r.high).clicked() {
                self.eng.set_high(&[r.id], !r.high);
            }
        }
    }
}

/// What a file is doing, in a word or with its speed.
fn state(p: &Palette, v: &View, r: &Row, look: &Look) -> (String, Color32) {
    if let Some(x) = look.extracting(r) {
        return cards::extracting(p, x);
    }
    let word = match r.status {
        Status::Active if r.speed > 512.0 => {
            let left = (r.size - r.done.min(r.size)) as f64 / r.speed;
            return (format!("{} · {}", fmt::speed(r.speed), fmt::time(left as u64)), p.ink);
        }
        Status::Active if r.conns > 0 => "Connecting",
        Status::Active if look.yielding && !r.high => "Waiting",
        Status::Active => "Starting",
        Status::Checking => "Checking",
        Status::Failed => return ("Failed".into(), p.danger),
        Status::Done => "Done",
        Status::Paused => "Paused",
        Status::Queued if v.settings.paused => "Paused",
        Status::Queued => "Waiting",
    };
    (word.into(), p.sub)
}

fn file_bar(ui: &Ui, p: &Palette, rect: Rect, r: &Row, look: &Look) {
    if let Some(x) = look.extracting(r).filter(|x| x.size > 0) {
        under(ui, p, rect, ("unpack-bar", r.id), x.done, x.size, p.accent);
        return;
    }
    if matches!(r.status, Status::Active | Status::Checking) || (r.done > 0 && r.status != Status::Done) {
        let color = match r.status {
            Status::Active | Status::Checking => p.accent,
            Status::Failed => p.danger,
            _ => p.faint,
        };
        under(ui, p, rect, ("bar", r.id), r.done, r.size, color);
    }
}

fn file_hit(_: &Ui, r: &Row, resp: egui::Response, cut: bool) -> Option<Hit> {
    if resp.double_clicked() && r.status == Status::Done {
        open_path(&r.target);
    }
    let hit = match resp.interact_pointer_pos() {
        Some(at) if resp.secondary_clicked() => Some(Hit::Menu(vec![r.id], at)),
        _ => resp.clicked().then_some(Hit::Click(r.id)),
    };
    if cut || r.error.is_some() {
        resp.on_hover_text(r.error.as_ref().map_or(r.name.clone(), |e| format!("{}\n{e}", r.name)));
    }
    hit
}

/// What can be done with these files, in the menu's order.
fn acts(rows: &[&Row], packed: &HashMap<u64, State>) -> Vec<(&'static str, Act, Mark<'static>)> {
    let any = |s: &[Status]| rows.iter().any(|r| s.contains(&r.status));
    let all_done = rows.iter().all(|r| r.status == Status::Done);
    let open: Vec<_> = rows.iter().filter(|r| !matches!(r.status, Status::Done | Status::Checking)).collect();
    let mut v = vec![];
    let busy = |r: &Row| matches!(packed.get(&r.id), Some(State::Waiting | State::Running(_)));
    if rows.iter().any(|r| busy(r)) {
        v.push(("Stop extracting", Act::StopExtracting, Mark::None));
    }
    if rows.iter().any(|r| can_extract(r) && !busy(r)) {
        v.push(("Extract", Act::Extract, Mark::None));
    }
    if rows.len() == 1 && all_done {
        v.push(("Open", Act::Open, Mark::None));
    }
    if rows.windows(2).all(|r| r[0].op == r[1].op || place_of(r[0]) == place_of(r[1])) && rows.iter().any(|r| r.status == Status::Done || r.done > 0) {
        v.push(("Open its folder", Act::Folder, Mark::None));
    }
    if any(&[Status::Active, Status::Queued]) {
        v.push(("Pause", Act::Pause, Mark::None));
    }
    if any(&[Status::Paused]) {
        v.push(("Resume", Act::Resume, Mark::None));
    }
    if any(&[Status::Failed]) {
        v.push(("Try again", Act::Retry, Mark::None));
    }
    if !open.is_empty() {
        let high = open.iter().all(|r| r.high);
        v.push((if high { "Normal priority" } else { "High priority" }, Act::High(!high), Mark::None));
    }
    if any(&[Status::Queued, Status::Paused]) {
        v.push(("Download next", Act::Next, Mark::None));
    }
    if rows.len() == 1 && !open.is_empty() {
        v.push(("Change link", Act::Relink, Mark::None));
    }
    v.push((if rows.len() == 1 { "Copy name" } else { "Copy names" }, Act::Copy, Mark::None));
    v.push((if all_done { "Take off the list" } else { "Remove" }, Act::Remove, Mark::Key("Del")));
    v
}

/// The sorting part of a menu; returns the new order when it's changed.
pub(super) fn order_menu(ui: &mut Ui, now: Order, added: Option<&str>) -> Option<Order> {
    let mut o = now;
    for (by, name) in [(SortBy::Added, added), (SortBy::Name, Some("Name")), (SortBy::Size, Some("Size")), (SortBy::Date, Some("Date modified"))] {
        let Some(name) = name else { continue };
        let mark = match (now.by == by, now.desc) {
            (false, _) => Mark::None,
            (_, false) => Mark::Up,
            (_, true) => Mark::Down,
        };
        if w::menu_item(ui, name, mark) {
            o.pick(by);
        }
    }
    w::menu_line(ui);
    if w::menu_item(ui, "Group by folder", if now.group { Mark::Tick } else { Mark::None }) {
        o.group = !o.group;
    }
    (o != now).then_some(o)
}

/// Where the file is now.
fn place_of(r: &Row) -> &Path {
    if r.status == Status::Done { r.target.parent().unwrap_or(&r.target) } else { &r.folder }
}

/// The folder that all these files are in, or in folders of.
fn common_place<'a>(rows: impl Iterator<Item = &'a Row>) -> PathBuf {
    let mut all: Option<PathBuf> = None;
    for r in rows {
        let at = place_of(r);
        match &mut all {
            Some(c) => while !at.starts_with(&*c) && c.pop() {},
            None => all = Some(at.into()),
        }
    }
    all.unwrap_or_default()
}

/// What's behind a row.
pub(super) fn backdrop(ui: &Ui, p: &Palette, rect: Rect, over: bool, selected: bool) {
    let rect = rect.shrink2(vec2(0.0, 1.0));
    if selected {
        ui.painter().rect_filled(rect, 7, p.accent.gamma_multiply(if over { 0.24 } else { 0.18 }));
    } else if over {
        ui.painter().rect_filled(rect, 7, p.pill.gamma_multiply(0.6));
    }
}

/// The square with a download's icon.
pub(super) fn tile(ui: &Ui, p: &Palette, rect: Rect, icon: Icon) {
    let at = Rect::from_center_size(pos2(rect.left() + 6.0 + TILE / 2.0, rect.center().y), egui::Vec2::splat(TILE));
    ui.painter().rect_filled(at, 8, p.pill);
    icons::paint_large(ui.painter(), at.center(), icon, 1.25, p.sub);
}

/// How far a row's figures have moved over to make room for its buttons.
pub(super) fn slide(ui: &Ui, resp: &egui::Response, over: bool) -> f32 {
    ui.ctx().animate_bool_with_time(resp.id.with("slide"), over, 0.09) * (ACTS + 2.0)
}

/// Writes a figure that ends at `at`; returns where it starts.
pub(super) fn figure(ui: &Ui, at: egui::Pos2, text: String, color: Color32) -> f32 {
    ui.painter().text(at, Align2::RIGHT_CENTER, text, theme::sans(12.0), color).left()
}

/// Text without what the fonts can't show, such as the latest emoji, which
/// would only be boxes.
pub(super) fn legible<'a>(ui: &Ui, text: &'a str, font: &egui::FontId) -> std::borrow::Cow<'a, str> {
    if text.is_ascii() || ui.fonts_mut(|f| f.has_glyphs(font, text)) {
        return text.into();
    }
    let known: String = ui.fonts_mut(|f| text.chars().map(|c| if c.is_ascii() || f.has_glyph(font, c) { c } else { ' ' }).collect());
    let s = known.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { text.into() } else { s.into() }
}

/// Writes text from `at` up to `end`; returns whether it had to be cut, and
/// where it ends.
pub(super) fn write(ui: &Ui, at: egui::Pos2, end: f32, text: &str, font: egui::FontId, color: Color32) -> (bool, f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(legible(ui, text, &font).into_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((end - at.x).max(30.0));
    let g = ui.painter().layout_job(job);
    let out = (g.elided, at.x + g.size().x);
    ui.painter().galley(pos2(at.x, at.y - g.size().y / 2.0), g, color);
    out
}

/// Progress along the line under a heading.
pub(super) fn under(ui: &Ui, p: &Palette, rect: Rect, id: impl Hash + std::fmt::Debug, done: u64, size: u64, color: Color32) {
    let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom());
    let part = if size == 0 { 0.0 } else { (done as f64 / size as f64) as f32 };
    let part = ui.ctx().animate_value_with_time(egui::Id::new(id), part, 0.25);
    ui.painter().rect_filled(line, 1, p.track);
    ui.painter().rect_filled(line.with_max_x(line.left() + line.width() * part.min(1.0)), 1, color);
}

/// Room for a row's buttons. It takes no space, so the rows below stay put.
pub(super) fn buttons(ui: &mut Ui, rect: Rect, id: impl Hash + std::fmt::Debug) -> Ui {
    let at = Rect::from_min_max(pos2(rect.right() - ACTS, rect.center().y - 12.0), pos2(rect.right() - 6.0, rect.center().y + 12.0));
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(at).layout(Layout::right_to_left(Align::Center)));
    child.spacing_mut().item_spacing.x = 1.0;
    child
}

pub(super) fn so_far(done: u64, size: u64) -> String {
    if done == 0 { fmt::size(size) } else { format!("{} / {}", fmt::size(done), fmt::size(size)) }
}

/// The same with a percentage.
pub(super) fn progress(done: u64, size: u64) -> String {
    if done == 0 || size == 0 { so_far(done, size) } else { format!("{} · {}", so_far(done, size), percent(done, size)) }
}

fn how_many(done: usize, files: usize) -> String {
    match done {
        _ if files == 1 => "1 file".into(),
        _ if done == 0 || done == files => format!("{} files", thousands(files)),
        _ => format!("{} of {} files", thousands(done), thousands(files)),
    }
}

pub(super) fn thousands(n: usize) -> String {
    if n < 1000 { n.to_string() } else { format!("{},{:03}", n / 1000, n % 1000) }
}

/// A folder as the list calls it: its path inside the downloads folder.
fn folder_name(v: &View, path: &Path) -> String {
    let inside = path.strip_prefix(&v.settings.dest).ok().filter(|p| !p.as_os_str().is_empty());
    match inside {
        Some(p) => p.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>().join(" / "),
        None => path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()),
    }
}

/// Opens a file or folder with whatever the desktop uses for it.
pub(super) fn open_path(path: &Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}
