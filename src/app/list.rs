//! The list of downloads: its tabs, its buttons, and the table.

use super::cards::{doable, Do, Filter, Key, Line, Look, Stat};
use super::*;
use crate::order::{Column, Order, SortBy};
use std::collections::HashSet;
use std::hash::Hash;
use std::path::{Path, PathBuf};

pub(super) const ROW: f32 = 26.0;
const HEAD: f32 = 24.0;

/// What the list keeps between frames.
#[derive(Default)]
pub struct List {
    pub filter: Filter,
    /// Only one kind of download.
    pub kind: Option<Side>,
    pub find: String,
    pub selected: HashSet<Key>,
    /// Where a Shift+click's range starts.
    anchor: Option<Key>,
    /// An open right-click menu: on what's selected, or beside the list.
    menu: Option<egui::Pos2>,
    blank_menu: Option<egui::Pos2>,
    /// Scrolls to this one.
    show: Option<Key>,
}

/// What was clicked in a table.
pub enum Hit<K> {
    Click(K),
    Menu(K, egui::Pos2),
    Open(K),
    Extract(K),
    /// The button in place of its icon.
    Turn(K, cards::Turn),
}

/// Where a table's columns are, which depends on its width.
pub struct Cols {
    left: f32,
    /// Where names have to end, and figures of sizes do.
    name: f32,
    size: f32,
    stat: (f32, f32),
    speed: f32,
    time: f32,
    added: Option<f32>,
}

impl Cols {
    pub fn new(rect: Rect) -> Cols {
        let right = rect.right() - 9.0;
        let added = (rect.width() > 760.0).then_some(right);
        let time = if added.is_some() { right - 113.0 } else { right };
        let speed = time - 95.0;
        let bar = if rect.width() > 860.0 { 186.0 } else { 146.0 };
        let stat = (speed - 98.0 - bar, speed - 98.0);
        Cols { left: rect.left() + 9.0, name: stat.0 - 90.0, size: stat.0 - 16.0, stat, speed, time, added }
    }
}

impl App {
    /// The strip at the top: the tabs, tools, settings, the window's buttons.
    pub(super) fn top(&mut self, ui: &mut Ui, p: &Palette, v: &View, lines: &[Line]) {
        egui::Panel::top("top").exact_size(40.0).frame(egui::Frame::NONE.fill(p.bar)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            chrome::drag_region(ui, bar, "titlebar");
            ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, p.line));
            icons::mark(ui.painter(), pos2(bar.left() + 20.0, bar.center().y), 18.0, theme::accent("blue"), Color32::WHITE);
            let end = chrome::window_buttons(ui, p, bar.with_max_x(bar.right() - 6.0));
            let mut right = ui.new_child(egui::UiBuilder::new().id_salt("top-right").max_rect(bar.with_max_x(end - 6.0)).layout(Layout::right_to_left(Align::Center)));
            right.spacing_mut().item_spacing.x = 2.0;
            let on = self.page == Page::Settings;
            if flat(&mut right, Icon::Gear, "Settings", on, true).clicked() {
                self.go_to(if on { Page::List } else { Page::Settings });
            }
            let tools = flat(&mut right, Icon::Tools, "Tools", false, true);
            self.tools_menu(&tools, p, v);
            self.update_button(&mut right, p);
            let end = right.cursor().right();
            let mut left = ui.new_child(egui::UiBuilder::new().id_salt("top-left").max_rect(Rect::from_min_max(pos2(bar.left() + 37.0, bar.top()), pos2(end - 4.0, bar.bottom()))).layout(Layout::left_to_right(Align::Center)));
            left.spacing_mut().item_spacing.x = 0.0;
            let tabs = [(Filter::All, "All"), (Filter::Active, "In progress"), (Filter::Waiting, "Waiting"), (Filter::Done, "Finished"), (Filter::Failed, "Failed")];
            let tabs = tabs.map(|(f, name)| (f, name, Some(lines.iter().filter(|l| l.is_in(f)).count()).filter(|n| *n > 0)));
            // In a narrow window only the current one keeps its number.
            let fits = tabs.iter().map(|t| w::tab_width(&left, t.1, t.2)).sum::<f32>() <= left.available_width();
            for (f, name, n) in tabs {
                let now = !on && self.list.filter == f;
                if w::tab(&mut left, name, n.filter(|_| fits || now), now).clicked() {
                    self.go_to(Page::List);
                    self.list.filter = f;
                }
            }
        });
    }

    /// Shows what was just added.
    pub(super) fn show_new(&mut self) {
        self.go_to(Page::List);
        (self.list.filter, self.list.kind) = (Filter::All, None);
        self.list.find.clear();
        self.list.selected.clear();
    }

    pub(super) fn table(&mut self, ui: &mut Ui, p: &Palette, v: &View, all: &[cards::Cards; 4], mut lines: Vec<Line>) {
        let find = self.list.find.trim().to_lowercase();
        let has = |s: &str| s.to_lowercase().contains(&find);
        lines.retain(|l| self.list.kind.is_none_or(|k| k == l.side()) && l.is_in(self.list.filter));
        // While searching, what's found inside of something is listed below it.
        let mut inside: Vec<(usize, &cards::Card)> = vec![];
        if !find.is_empty() {
            lines.retain(|l| has(l.name) || matches!(l.key, Key::Set(..)) && l.rows.iter().any(|r| has(&r.name)));
        }
        cards::sort(&mut lines, all, v.settings.sort);
        if !find.is_empty() {
            for (i, l) in lines.iter().enumerate().filter(|(_, l)| matches!(l.key, Key::Set(..))) {
                inside.extend(l.rows.iter().filter(|r| has(&r.name)).map(|r| (i, *r)));
            }
        }
        let mut shown: Vec<Line> = Vec::with_capacity(lines.len() + inside.len());
        let mut child = HashSet::new();
        let mut inside = inside.into_iter().peekable();
        for (i, l) in lines.into_iter().enumerate() {
            shown.push(l);
            while let Some((_, r)) = inside.next_if(|x| x.0 == i) {
                child.insert(shown.len());
                shown.push(Line { key: Key::One(r.side, r.id), name: &r.name, rows: vec![r] });
            }
        }

        // Nothing is selected out of sight.
        let keys: HashSet<Key> = shown.iter().map(|l| l.key).collect();
        self.list.selected.retain(|k| keys.contains(k));
        self.list_keys(ui, all, &shown);
        self.buttons(ui, p, all, &shown);

        let head = ui.allocate_exact_size(vec2(ui.available_width(), HEAD), Sense::hover()).0;
        let area = ui.available_rect_before_wrap();
        self.columns(ui, p, v, head);
        self.blank(ui, all, area, &shown);
        if shown.is_empty() {
            self.empty(ui, p, all, area, !find.is_empty());
        }
        let mut hit = None;
        let cols = Cols::new(area);
        let mut inner = ui.new_child(egui::UiBuilder::new().id_salt("table").max_rect(area));
        inner.spacing_mut().item_spacing.y = 0.0;
        let mut scroll = egui::ScrollArea::vertical().id_salt("table-scroll").auto_shrink(false).max_height(area.height());
        if let Some(i) = self.list.show.take().and_then(|k| shown.iter().position(|l| l.key == k)) {
            let (y, id) = (i as f32 * ROW, egui::Id::new("table-offset"));
            let now: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
            if y < now || y + ROW > now + area.height() {
                scroll = scroll.vertical_scroll_offset(if y < now { y } else { y + ROW - area.height() });
            }
        }
        let out = scroll.show_rows(&mut inner, ROW, shown.len(), |ui, range| {
            for i in range {
                let l = &shown[i];
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                let look = cards::look(p, &all[l.side() as usize], l.name, &l.rows);
                let indent = if child.contains(&i) { 22.0 } else { 0.0 };
                hit = hit.take().or(row(ui, p, &cols, rect, l.key, &look, self.list.selected.contains(&l.key), indent));
            }
        });
        ui.data_mut(|d| d.insert_temp(egui::Id::new("table-offset"), out.state.offset.y));

        let right = matches!(hit, Some(Hit::Menu(..)));
        let of = |k: Key| shown.iter().find(|l| l.key == k);
        match hit {
            Some(Hit::Click(k)) => self.select(ui.input(|i| i.modifiers), k, &shown),
            Some(Hit::Menu(k, at)) => {
                // Inside the selection it's about all of that.
                if !self.list.selected.contains(&k) {
                    self.list.selected = HashSet::from([k]);
                    self.list.anchor = Some(k);
                }
                self.list.menu = Some(at);
            }
            Some(Hit::Open(k)) => if let Some(l) = of(k) {
                let whole = l.rows.len() == 1 && l.finished();
                self.act(ui.ctx(), all, &l.rows, if whole { Do::Open } else { Do::Folder });
            },
            Some(Hit::Extract(k)) => if let Some(l) = of(k) {
                self.act(ui.ctx(), all, &l.rows, Do::Extract);
            },
            Some(Hit::Turn(k, t)) => if let Some(l) = of(k) {
                self.act(ui.ctx(), all, &l.rows, t.does());
            },
            None => {}
        }
        let mut at = self.list.menu;
        w::menu_at(ui.ctx(), "row-menu", &mut at, right, 190.0, |ui| {
            let rows = self.chosen(&shown);
            self.menu(ui, all, &rows);
        });
        self.list.menu = at;
    }

    /// The right-click menu of these.
    pub(super) fn menu(&mut self, ui: &mut Ui, all: &[cards::Cards; 4], rows: &[&cards::Card]) {
        for (name, act, key) in doable(all, rows) {
            if matches!(act, Do::High(_) | Do::Remove) || act == Do::CopyLink || act == Do::CopyName {
                w::menu_line(ui);
            }
            if w::menu_item(ui, name, key) {
                self.act(ui.ctx(), all, rows, act);
            }
        }
    }

    /// Every download that's selected, by itself or with others.
    pub(super) fn chosen<'a>(&self, shown: &[Line<'a>]) -> Vec<&'a cards::Card> {
        let mut seen = HashSet::new();
        shown.iter().filter(|l| self.list.selected.contains(&l.key)).flat_map(|l| l.rows.iter().copied()).filter(|r| seen.insert((r.side, r.id))).collect()
    }

    fn select(&mut self, keys: egui::Modifiers, k: Key, shown: &[Line]) {
        self.pane.drop_keys();
        let at = |k: Key| shown.iter().position(|l| l.key == k);
        let l = &mut self.list;
        match l.anchor.and_then(at).zip(at(k)) {
            Some((a, b)) if keys.shift => {
                if !keys.command {
                    l.selected.clear();
                }
                l.selected.extend(shown[a.min(b)..=a.max(b)].iter().map(|l| l.key));
                return;
            }
            _ if keys.command => {
                if !l.selected.remove(&k) {
                    l.selected.insert(k);
                }
            }
            _ => l.selected = HashSet::from([k]),
        }
        l.anchor = Some(k);
    }

    fn list_keys(&mut self, ui: &Ui, all: &[cards::Cards; 4], shown: &[Line]) {
        let ctx = ui.ctx();
        // Not while typing, or with a menu or a question open.
        let menu = self.list.menu.is_some() || self.list.blank_menu.is_some() || egui::Popup::is_any_open(ctx);
        if menu || self.covered() || self.pane.has_keys() {
            return;
        }
        let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if key(egui::Modifiers::COMMAND, egui::Key::F) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("search")));
        }
        if ctx.memory(|m| m.focused()).is_some() {
            return;
        }
        let none = egui::Modifiers::NONE;
        if key(egui::Modifiers::COMMAND, egui::Key::A) {
            self.list.selected = shown.iter().map(|l| l.key).collect();
        }
        if key(none, egui::Key::Escape) {
            if self.list.selected.is_empty() { self.list.find.clear() } else { self.list.selected.clear() }
        }
        for (k, by) in [(egui::Key::ArrowDown, 1), (egui::Key::ArrowUp, -1)] {
            if key(none, k) && !shown.is_empty() {
                let now = self.list.anchor.and_then(|a| shown.iter().position(|l| l.key == a)).filter(|_| !self.list.selected.is_empty());
                let to = now.map_or(0, |n| (n as i64 + by).clamp(0, shown.len() as i64 - 1) as usize);
                let k = shown[to].key;
                (self.list.selected, self.list.anchor, self.list.show) = (HashSet::from([k]), Some(k), Some(k));
            }
        }
        let rows = self.chosen(shown);
        for (k, act) in [(egui::Key::Delete, Do::Remove), (egui::Key::Enter, if rows.len() == 1 && rows[0].is(Status::Done) { Do::Open } else { Do::Folder })] {
            if key(none, k) {
                self.act(ctx, all, &rows, act);
            }
        }
        if key(none, egui::Key::Space) && !rows.is_empty() {
            let (_, pause) = App::can(all, &rows);
            self.act(ctx, all, &rows, if pause { Do::Pause } else { Do::Resume });
        }
    }

    /// Adding, and what can be done with what's selected, or with everything.
    fn buttons(&mut self, ui: &mut Ui, p: &Palette, all: &[cards::Cards; 4], shown: &[Line]) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 39.0), Sense::hover());
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("buttons").max_rect(bar.shrink2(vec2(9.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
        slot.spacing_mut().item_spacing.x = 2.0;
        let ui = &mut slot;
        if primary(ui, Icon::Plus, "Add").on_hover_text("Any link, or a torrent file. Ctrl+V works everywhere").clicked() {
            self.start_adding(ui.ctx());
        }
        ui.add_space(8.0);
        ui.painter().vline(ui.cursor().left(), bar.center().y - 8.0..=bar.center().y + 8.0, Stroke::new(1.0, p.line));
        ui.add_space(8.0);
        let rows = self.chosen(shown);
        let some = !rows.is_empty();
        let (start, pause) = if some { App::can(all, &rows) } else {
            let every: Vec<&cards::Card> = all.iter().flat_map(|c| &c.rows).filter(|r| r.open()).collect();
            App::can(all, &every)
        };
        let tip = |one: &str, every: &'static str| if some { one.to_string() } else { every.into() };
        if flat(ui, Icon::Play, "Start", false, start).on_hover_text(tip("Starts what's selected", "Starts everything")).clicked() && start {
            if some { self.start(all, &rows) } else { all.iter().filter(|c| c.coming() || c.paused).for_each(|c| self.keeper(c.side).pause_all(false)) }
        }
        if flat(ui, Icon::Pause, "Pause", false, pause).on_hover_text(tip("Pauses what's selected", "Pauses everything")).clicked() && pause {
            if some { self.act(ui.ctx(), all, &rows, Do::Pause) } else { all.iter().filter(|c| c.coming()).for_each(|c| self.keeper(c.side).pause_all(true)) }
        }
        if flat(ui, Icon::Trash, "Remove", false, some).on_hover_text("Finished files stay on the disk").clicked() && some {
            self.act(ui.ctx(), all, &rows, Do::Remove);
        }
        if flat(ui, Icon::Folder, "Folder", false, true).on_hover_text("Opens the folder").clicked() {
            if some { self.act(ui.ctx(), all, &rows, Do::Folder) } else { open_path(&self.eng.with_settings(|s| s.file_dest.clone())) }
        }
        let left = ui.cursor().left();
        let room = bar.right() - 9.0 - left - 8.0;
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("find").max_rect(Rect::from_min_max(pos2(left + 8.0, bar.top()), pos2(bar.right() - 9.0, bar.bottom()))).layout(Layout::right_to_left(Align::Center)));
        slot.spacing_mut().item_spacing.x = 5.0;
        let r = w::field(&mut slot, "search", &mut self.list.find, "Search", (room - 117.0).clamp(80.0, 190.0));
        if r.lost_focus() && r.ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.list.find.clear();
        }
        let kinds = [(None, "All types"), (Some(Side::Files), "Files"), (Some(Side::Torrents), "Torrents"), (Some(Side::Videos), "Videos"), (Some(Side::Mega), "MEGA")];
        let r = w::drop_down(&mut slot, kinds.iter().find(|k| k.0 == self.list.kind).map_or("", |k| k.1), 112.0);
        w::menu(&r, 130.0, false, |ui| {
            for (k, name) in kinds {
                if w::menu_item(ui, name, if k == self.list.kind { Mark::Tick } else { Mark::None }) {
                    self.list.kind = k;
                }
            }
        });
        // What's usually wanted in these two.
        let (word, tip) = match self.list.filter {
            _ if some || shown.is_empty() => return,
            Filter::Done => ("Clear list", "Takes finished downloads off the list; the files stay"),
            Filter::Failed => ("Retry all", ""),
            _ => return,
        };
        slot.add_space(6.0);
        let mut r = if slot.available_width() > 60.0 { w::button(&mut slot, word, Kind::Quiet, true) } else { return };
        if !tip.is_empty() {
            r = r.on_hover_text(tip);
        }
        if r.clicked() {
            for c in all {
                if self.list.filter == Filter::Done { self.keeper(c.side).clear_done() } else { self.keeper(c.side).retry_failed() }
            }
        }
    }

    /// The names of the columns, which sort by them.
    fn columns(&mut self, ui: &mut Ui, p: &Palette, v: &View, rect: Rect) {
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        let c = Cols::new(rect);
        let mut all = vec![
            (Column::Name, "Name", c.left, Align2::LEFT_CENTER),
            (Column::Size, "Size", c.size, Align2::RIGHT_CENTER),
            (Column::Status, "Status", c.stat.0, Align2::LEFT_CENTER),
            (Column::Speed, "Speed", c.speed, Align2::RIGHT_CENTER),
            (Column::Left, "Left", c.time, Align2::RIGHT_CENTER),
        ];
        all.extend(c.added.map(|x| (Column::Added, "Added", x, Align2::RIGHT_CENTER)));
        let now = v.settings.sort;
        for (by, name, x, a) in all {
            let g = ui.painter().layout_no_wrap(name.into(), theme::medium(12.0), Color32::PLACEHOLDER);
            let left = if a == Align2::LEFT_CENTER { x } else { x - g.size().x };
            let spot = Rect::from_min_max(pos2(left - 14.0, rect.top()), pos2(left + g.size().x + 14.0, rect.bottom() - 1.0));
            let r = ui.interact(spot, egui::Id::new(("column", name)), Sense::click());
            let t = w::hover_t(ui, &r, true);
            let ink = mix(p.sub, p.ink, if now.by == by { 1.0 } else { t });
            let wide = g.size().x;
            ui.painter().galley(pos2(left, rect.center().y - g.size().y / 2.0), g, ink);
            if now.by == by {
                let at = pos2(if a == Align2::LEFT_CENTER { left + wide + 9.0 } else { left - 9.0 }, rect.center().y + 0.5);
                icons::paint_large(ui.painter(), at, if now.desc { Icon::Down } else { Icon::Up }, 0.8, p.sub);
            }
            if r.clicked() {
                self.eng.set(|s| s.sort.pick(by));
            }
        }
    }

    /// Clicks beside the downloads: a left one selects nothing, a right one
    /// opens a menu about the list.
    fn blank(&mut self, ui: &mut Ui, all: &[cards::Cards; 4], area: Rect, shown: &[Line]) {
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
                self.list.selected = shown.iter().map(|l| l.key).collect();
            }
            let has = |s: Status| all.iter().any(|c| c.rows.iter().any(|r| r.is(s)));
            let (failed, done) = (has(Status::Failed), has(Status::Done));
            if failed || done {
                w::menu_line(ui);
            }
            if failed && w::menu_item(ui, "Retry failed", Mark::None) {
                all.iter().for_each(|c| self.keeper(c.side).retry_failed());
            }
            if done && w::menu_item(ui, "Clear finished", Mark::None) {
                all.iter().for_each(|c| self.keeper(c.side).clear_done());
            }
        });
        self.list.blank_menu = at;
    }

    /// The empty list: where links go.
    fn invite(&mut self, ui: &mut Ui, p: &Palette, area: Rect) {
        let rect = Rect::from_center_size(area.center(), vec2(400.0, 132.0).min(area.size() - vec2(24.0, 20.0)));
        let r = ui.interact(rect, egui::Id::new("invite"), Sense::click());
        let t = w::hover_t(ui, &r, true);
        ui.painter().rect_filled(rect, 12, p.boxed().gamma_multiply(0.55 + 0.45 * t));
        dashes(ui, rect, 12.0, mix(mix(p.track, p.faint, 0.35), p.accent, t));
        let c = rect.center();
        // In a low window, only the words.
        let low = rect.height() < 110.0;
        if !low {
            ui.painter().circle_filled(c - vec2(0.0, 31.0), 17.0, mix(p.card, p.accent, 0.2));
            icons::paint_large(ui.painter(), c - vec2(0.0, 31.0), Icon::Link, 1.1, p.accent);
        }
        let y = if low { c.y - 10.0 } else { c.y + 7.0 };
        ui.painter().text(pos2(c.x, y), Align2::CENTER_CENTER, "Paste a link", theme::semibold(14.0), p.ink);
        ui.painter().text(pos2(c.x, y + 21.0), Align2::CENTER_CENTER, "Ctrl+V works anywhere: files, torrents, videos, MEGA", theme::sans(12.5), p.sub);
        if r.clicked() {
            self.start_adding(ui.ctx());
        }
    }

    fn empty(&mut self, ui: &mut Ui, p: &Palette, all: &[cards::Cards; 4], area: Rect, find: bool) {
        let c = area.center();
        let none = all.iter().all(|c| c.rows.is_empty());
        let text = match self.list.filter {
            _ if find => "Nothing matches",
            Filter::All => "None of this type",
            Filter::Active => "Nothing in progress",
            Filter::Waiting => "Nothing is waiting",
            Filter::Done => "Nothing has finished yet",
            Filter::Failed => "Nothing has failed",
        };
        if none && !find && area.height() > 90.0 {
            self.invite(ui, p, area);
        } else {
            ui.painter().text(c, Align2::CENTER_CENTER, text, theme::sans(12.5), p.sub);
        }
    }
}

/// A line of dashes along a box with round corners.
fn dashes(ui: &Ui, rect: Rect, round: f32, color: Color32) {
    let mut line: Vec<egui::Pos2> = vec![];
    for (c, from) in [(rect.right_top() + vec2(-round, round), -90.0f32), (rect.right_bottom() - vec2(round, round), 0.0), (rect.left_bottom() + vec2(round, -round), 90.0), (rect.left_top() + vec2(round, round), 180.0)] {
        line.extend((0..=8).map(|i| { let a = (from + i as f32 * 11.25).to_radians(); c + vec2(a.cos(), a.sin()) * round }));
    }
    line.push(line[0]);
    ui.painter().extend(egui::Shape::dashed_line(&line, Stroke::new(1.2, color), 5.0, 4.0));
}

/// One line of a table.
#[allow(clippy::too_many_arguments)]
pub fn row<K: Hash + Copy>(ui: &mut Ui, p: &Palette, c: &Cols, rect: Rect, key: K, l: &Look, selected: bool, indent: f32) -> Option<Hit<K>> {
    let resp = ui.interact(rect, egui::Id::new(("row", id_of(&key))), Sense::click());
    let over = resp.hovered() || resp.contains_pointer();
    backdrop(ui, p, rect.shrink2(vec2(4.0, 0.5)), over, selected);
    let mid = rect.center().y;
    let mut hit = None;
    if let Some(x) = c.added {
        figure(ui, pos2(x, mid), l.added.clone(), p.faint);
    }
    if l.extract {
        if pill(ui, p, pos2(c.time, mid), "Extract", ("extract", id_of(&key))) {
            hit = Some(Hit::Extract(key));
        }
    } else {
        figure(ui, pos2(c.time, mid), l.left.clone(), p.ink);
    }
    figure(ui, pos2(c.speed, mid), l.speed.0.clone(), l.speed.1);
    match &l.stat {
        Stat::Bar(part, color) => {
            let bar = Rect::from_min_max(pos2(c.stat.0, mid - 3.5), pos2(c.stat.1 - 40.0, mid + 3.5));
            progress_bar(ui, p, bar, *part, *color);
            ui.painter().text(pos2(bar.right() + 8.0, mid), Align2::LEFT_CENTER, whole_percent(*part), theme::sans(12.5), p.ink);
        }
        Stat::Word(s, color) => _ = write(ui, pos2(c.stat.0, mid), c.stat.1, s, theme::sans(12.5), *color),
    }
    figure(ui, pos2(c.size, mid), l.size.clone(), p.sub);

    let mut x = c.left + indent;
    let at = pos2(x + 9.0, mid);
    match l.turn {
        Some(t) => if turn(ui, p, at, l.icon, t, over, id_of(&key)) {
            hit = Some(Hit::Turn(key, t));
        },
        None => icons::tile(ui.painter(), p, at, l.icon),
    }
    x += 26.0;
    if l.high {
        icons::paint(ui.painter(), pos2(x + 4.0, mid), Icon::High, p.accent);
        x += 14.0;
    }
    let room = c.name - x;
    // The name goes first, but what's to be said has a place as well.
    let note = l.note.as_ref().map(|n| (ui.painter().layout_no_wrap(n.0.clone(), theme::sans(12.0), n.1).size().x + 10.0).min(room * 0.45));
    let (mut cut, end) = write(ui, pos2(x, mid), c.name - note.unwrap_or(0.0), &l.name, theme::medium(13.0), p.ink);
    if let Some((s, color)) = &l.note {
        cut |= write(ui, pos2(end + 9.0, mid), c.name, s, theme::sans(12.0), *color).0;
    }
    if hit.is_none() {
        hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Menu(key, at)),
            _ if resp.double_clicked() => Some(Hit::Open(key)),
            _ => resp.clicked().then_some(Hit::Click(key)),
        };
    }
    if cut {
        resp.on_hover_text(l.note.as_ref().map_or(l.name.clone(), |n| format!("{}\n{}", l.name, n.0)));
    }
    hit
}

fn id_of(k: &impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    k.hash(&mut h);
    std::hash::Hasher::finish(&h)
}

/// "45%", rounded down, so it only says 100% when that's true.
fn whole_percent(part: f64) -> String {
    format!("{}%", (part.clamp(0.0, 1.0) * 100.0 + 1e-9).floor())
}

pub(super) fn progress_bar(ui: &Ui, p: &Palette, bar: Rect, part: f64, color: Color32) {
    let round = bar.height() / 2.0;
    ui.painter().rect_filled(bar, round, p.track);
    if part > 0.0 {
        // Never narrower than its round ends.
        ui.painter().rect_filled(bar.with_max_x(bar.left() + (bar.width() * part.min(1.0) as f32).max(bar.height())), round, color);
    }
}

/// A button with an icon that only shows its edges under the pointer.
pub(super) fn flat(ui: &mut Ui, icon: Icon, text: &str, on: bool, enabled: bool) -> egui::Response {
    let p = w::pal(ui);
    let g = ui.painter().layout_no_wrap(text.into(), theme::medium(12.5), Color32::PLACEHOLDER);
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 37.0, 26.0), Sense::click());
    let t = w::hover_t(ui, &r, enabled);
    ui.painter().rect_filled(rect, w::ROUND, if on { p.pill } else { p.pill.gamma_multiply(t) });
    let ink = if enabled { p.ink } else { p.faint.gamma_multiply(0.45) };
    icons::paint_large(ui.painter(), pos2(rect.left() + 15.0, rect.center().y), icon, match icon { Icon::Gear => 0.78, Icon::Play => 0.8, Icon::Pause => 1.0, _ => 0.9 }, if enabled { mix(p.sub, p.ink, t) } else { ink });
    ui.painter().galley(pos2(rect.left() + 27.0, rect.center().y - g.size().y / 2.0), g, ink);
    r
}

fn primary(ui: &mut Ui, icon: Icon, text: &str) -> egui::Response {
    let p = w::pal(ui);
    let g = ui.painter().layout_no_wrap(text.into(), theme::medium(12.5), Color32::WHITE);
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 40.0, 26.0), Sense::click());
    let t = w::hover_t(ui, &r, true);
    ui.painter().rect_filled(rect, w::ROUND, mix(p.accent, p.ink, t * 0.12));
    icons::paint_large(ui.painter(), pos2(rect.left() + 17.0, rect.center().y), icon, 0.95, Color32::WHITE);
    ui.painter().galley(pos2(rect.left() + 29.0, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
    r
}

/// A row's icon, which turns into a round button while the pointer is over the
/// row; whether that was clicked.
fn turn(ui: &Ui, p: &Palette, at: egui::Pos2, icon: Icon, turn: cards::Turn, over: bool, id: u64) -> bool {
    let id = egui::Id::new(("turn", id));
    let t = ui.ctx().animate_bool_with_time(id.with("over"), over, 0.1);
    if t < 1.0 {
        let mut under = ui.painter().clone();
        under.set_opacity(1.0 - t);
        icons::tile(&under, p, at, icon);
    }
    if !over && t == 0.0 {
        return false;
    }
    // A little larger than it looks, so that it's easy to hit.
    let r = ui.interact(Rect::from_center_size(at, egui::Vec2::splat(ROW - 2.0)), id, Sense::click());
    let h = w::hover_t(ui, &r, true);
    let mut on = ui.painter().clone();
    on.set_opacity(t);
    on.circle_filled(at, 10.0, mix(p.accent, p.ink, h * 0.15));
    let (by, k) = match turn {
        cards::Turn::Pause => (0.0, 0.72),
        cards::Turn::Again => (0.0, 0.9),
        _ => (0.2, 0.8),
    };
    icons::paint_large(&on, at + vec2(by, 0.0), turn.icon(), k, Color32::WHITE);
    let clicked = r.clicked();
    r.on_hover_text(turn.name());
    clicked && over
}

/// A small button in a row, ending at `at`; whether it was clicked.
fn pill(ui: &Ui, p: &Palette, at: egui::Pos2, text: &str, id: impl Hash + std::fmt::Debug) -> bool {
    let g = ui.painter().layout_no_wrap(text.into(), theme::medium(12.0), Color32::PLACEHOLDER);
    let rect = Rect::from_min_max(pos2(at.x - g.size().x - 16.0, at.y - 10.0), pos2(at.x, at.y + 10.0));
    let r = ui.interact(rect, egui::Id::new(id), Sense::click());
    let t = w::hover_t(ui, &r, true);
    ui.painter().rect(rect, 5, mix(p.card, p.accent, t), Stroke::new(1.0, mix(p.track, p.accent, t)), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, mix(p.ink, Color32::WHITE, t));
    r.clicked()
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

/// What's behind a row.
pub(super) fn backdrop(ui: &Ui, p: &Palette, rect: Rect, over: bool, selected: bool) {
    if selected {
        ui.painter().rect_filled(rect, 6, p.chosen(over));
    } else if over {
        ui.painter().rect_filled(rect, 6, mix(p.card, p.pill, 0.5));
    }
}

/// Writes a figure that ends at `at`; returns where it starts.
pub(super) fn figure(ui: &Ui, at: egui::Pos2, text: String, color: Color32) -> f32 {
    ui.painter().text(at, Align2::RIGHT_CENTER, text, theme::sans(12.5), color).left()
}

/// Text without what the fonts can't show, such as the latest emoji, which
/// would only be boxes.
pub(super) fn legible<'a>(ui: &Ui, text: &'a str, font: &egui::FontId) -> std::borrow::Cow<'a, str> {
    if text.is_ascii() {
        return text.into();
    }
    if ui.fonts_mut(|f| f.has_glyphs(font, text)) {
        return theme::in_order(text);
    }
    let known: String = ui.fonts_mut(|f| text.chars().map(|c| if c.is_ascii() || f.has_glyph(font, c) { c } else { ' ' }).collect());
    let s = known.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { text.into() } else { theme::in_order(&s).into_owned().into() }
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

pub(super) fn thousands(n: usize) -> String {
    if n < 1000 { n.to_string() } else { format!("{},{:03}", n / 1000, n % 1000) }
}

/// Opens a file or folder with whatever the desktop uses for it.
pub(super) fn open_path(path: &Path) {
    crate::sys::open(path);
}

/// Opens the folder that these files are in, with them highlighted. False if
/// they aren't all there, in the same one.
pub(super) fn show_files(files: Vec<PathBuf>) -> bool {
    let Some(dir) = files.first().and_then(|f| f.parent()) else { return false };
    if !files.iter().all(|f| f.parent() == Some(dir) && f.is_file()) {
        return false;
    }
    crate::sys::show(files);
    true
}
