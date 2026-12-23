//! The videos page: what's downloading, waiting and finished.

use super::list::{name, open_path, so_far, under};
use super::thumbs::Key;
use super::vpicker::stamp;
use super::*;
use crate::video::{open, Row, View as Videos};
use std::collections::{HashMap, HashSet};

const ROW: f32 = 56.0;
const HEAD: f32 = 34.0;
const PIC: egui::Vec2 = vec2(80.0, 45.0);
/// Room for a row's buttons.
const ACTS: f32 = 76.0;

/// What the page keeps between frames.
#[derive(Default)]
pub struct VList {
    selected: HashSet<u64>,
    anchor: Option<u64>,
    /// Playlists opened or closed by hand; the others are open until finished.
    opened: HashMap<u64, bool>,
    search: Option<String>,
    menu: Option<egui::Pos2>,
    blank_menu: Option<egui::Pos2>,
}

/// A playlist's videos together.
struct Set<'a> {
    id: u64,
    name: &'a str,
    rows: Vec<&'a Row>,
}

enum Line<'a> {
    Set(usize),
    Video(&'a Row, bool),
}

#[derive(Clone, Copy)]
enum Do {
    Open,
    Folder,
    Pause,
    Resume,
    Retry,
    High(bool),
    Next,
    CopyLink,
    Remove,
}

enum Hit {
    Click(u64),
    Menu(Vec<u64>, egui::Pos2),
    Show(u64, bool),
}

/// Unfinished ones first, in the order they'll run; then failed ones, then
/// finished ones, the latest first.
fn place(r: &Row, n: usize) -> (u8, i64) {
    match r.j.status {
        Status::Failed => (1, -(r.j.id as i64)),
        Status::Done => (2, -(r.j.id as i64)),
        _ => (0, n as i64),
    }
}

/// Everything in order, a playlist where the first of its videos belongs.
fn arrange(v: &Videos) -> Vec<(Option<(u64, &str)>, Vec<&Row>)> {
    let mut at: HashMap<u64, usize> = HashMap::new();
    let mut out: Vec<((u8, i64), Option<(u64, &str)>, Vec<&Row>)> = vec![];
    for (n, r) in v.rows.iter().enumerate() {
        let key = place(r, n);
        match &r.j.set {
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
    pub(super) fn videos(&mut self, ui: &mut Ui, p: &Palette, v: &View, vv: &Videos) {
        header(ui, p, "Videos", "");
        self.link_box(ui, "Paste a video link: YouTube, Instagram, Reddit and many more");
        // Pictures of pages that are closed, and of videos that are gone.
        self.thumbs.keep(|k| matches!(k, Key::Job(id) if vv.rows.iter().any(|r| r.j.id == *id)));
        let missing = self.missing_tools();
        if !missing.is_empty() {
            self.install_hint(ui, p, &missing);
        }
        if vv.rows.is_empty() {
            let rect = ui.available_rect_before_wrap();
            let c = rect.center() - vec2(0.0, 16.0);
            icons::paint_large(ui.painter(), c - vec2(0.0, 34.0), Icon::Video, 2.4, p.faint);
            ui.painter().text(c + vec2(0.0, 4.0), Align2::CENTER_CENTER, "No videos yet", theme::medium(14.0), p.ink);
            ui.painter().text(c + vec2(0.0, 26.0), Align2::CENTER_CENTER, "Copy a video's link, then press Ctrl+V anywhere in this window", theme::sans(12.5), p.sub);
            self.blank_videos(ui, vv, rect, &[]);
            return;
        }
        let paused = v.settings.videos_paused;
        // Videos come in bursts, with the site being asked in between, so only
        // the moments that data came count.
        let lately: Vec<f32> = vv.history.iter().rev().take(40).copied().filter(|s| *s > 2048.0).collect();
        self.figures(ui, p, v, &Figures { speed: vv.speed, average: average(&lately), history: &vv.history, left: if paused { 0 } else { vv.left() } });

        let find = self.vlist.search.as_deref().unwrap_or("").trim().to_lowercase();
        let filter = self.filter_videos;
        let shows = |r: &&Row| filter.shows(r.j.status) && (find.is_empty() || [&r.j.title, &r.j.by, &r.j.site].iter().any(|t| t.to_lowercase().contains(&find)) || r.j.set.as_ref().is_some_and(|s| s.1.to_lowercase().contains(&find)));
        let mut sets: Vec<Set> = vec![];
        let mut lines: Vec<Line> = vec![];
        for (set, rows) in arrange(vv) {
            let Some((id, name)) = set.filter(|_| rows.len() > 1) else {
                lines.extend(rows.into_iter().filter(shows).map(|r| Line::Video(r, false)));
                continue;
            };
            let shown: Vec<&Row> = rows.iter().copied().filter(|r| shows(&r)).collect();
            if shown.is_empty() {
                continue;
            }
            lines.push(Line::Set(sets.len()));
            sets.push(Set { id, name, rows });
            let set = sets.last().expect("just added");
            if !find.is_empty() || self.set_open(set) {
                lines.extend(shown.into_iter().map(|r| Line::Video(r, true)));
            }
        }
        let shown: Vec<&Row> = lines.iter().filter_map(|l| if let Line::Video(r, _) = l { Some(*r) } else { None }).collect();
        // Nothing is selected out of sight, except in a closed playlist.
        let mut ids: HashSet<u64> = shown.iter().map(|r| r.j.id).collect();
        ids.extend(sets.iter().filter(|s| !self.set_open(s)).flat_map(|s| s.rows.iter().map(|r| r.j.id)));
        self.vlist.selected.retain(|i| ids.contains(i));
        self.video_keys(ui, v, vv, &shown);

        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            if self.vlist.selected.len() > 1 { self.chosen_bar(ui, vv) } else { self.video_tabs(ui, v, vv) }
        });
        if let Some(mut s) = self.vlist.search.take() {
            ui.add_space(2.0);
            let r = w::field(ui, "video-search", &mut s, "Search titles, channels and playlists", ui.available_width());
            ui.add_space(4.0);
            if !(r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                self.vlist.search = Some(s);
            }
        }
        ui.add_space(4.0);
        w::hairline(ui);

        let area = ui.available_rect_before_wrap();
        if lines.is_empty() {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, if find.is_empty() { "Nothing here" } else { "No videos match" }, theme::sans(12.5), p.sub);
        }
        self.blank_videos(ui, vv, area, &shown);
        let tall = |l: &Line| if let Line::Set(_) = l { HEAD } else { ROW };
        let mut hit = None;
        egui::ScrollArea::vertical().id_salt("videos").auto_shrink(false).show(ui, |ui| {
            let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), lines.iter().map(tall).sum()), Sense::hover());
            let (mut y, seen) = (all.top(), ui.clip_rect());
            for l in &lines {
                let rect = Rect::from_min_size(pos2(all.left(), y), vec2(all.width(), tall(l)));
                y = rect.bottom();
                if !rect.intersects(seen) {
                    continue;
                }
                let h = match l {
                    Line::Set(i) => self.set_row(ui, p, &sets[*i], rect),
                    Line::Video(r, inside) => self.video_row(ui, p, v, vv, r, rect, *inside),
                };
                hit = hit.take().or(h);
            }
        });
        let right = matches!(hit, Some(Hit::Menu(..)));
        match hit {
            Some(Hit::Click(id)) => self.select_video(ui.input(|i| i.modifiers), id, &shown),
            Some(Hit::Menu(ids, at)) => {
                if !ids.iter().all(|i| self.vlist.selected.contains(i)) {
                    self.vlist.anchor = ids.first().copied();
                    self.vlist.selected = ids.into_iter().collect();
                }
                self.vlist.menu = Some(at);
            }
            Some(Hit::Show(id, open)) => _ = self.vlist.opened.insert(id, open),
            None => {}
        }
        let mut at = self.vlist.menu;
        w::menu_at(ui.ctx(), "video-menu", &mut at, right, 190.0, |ui| {
            let rows = self.chosen_videos(vv);
            for (name, act, key) in doable(&rows) {
                if matches!(act, Do::Remove) {
                    if rows.len() < shown.len() && w::menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
                        self.vlist.selected = shown.iter().map(|r| r.j.id).collect();
                    }
                    w::menu_line(ui);
                }
                if w::menu_item(ui, name, key) {
                    self.do_videos(ui.ctx(), &rows, act);
                }
            }
        });
        self.vlist.menu = at;
    }

    fn set_open(&self, s: &Set) -> bool {
        self.vlist.opened.get(&s.id).copied().unwrap_or(s.rows.iter().any(|r| r.j.status != Status::Done))
    }

    fn chosen_videos<'a>(&self, v: &'a Videos) -> Vec<&'a Row> {
        v.rows.iter().filter(|r| self.vlist.selected.contains(&r.j.id)).collect()
    }

    fn select_video(&mut self, keys: egui::Modifiers, id: u64, shown: &[&Row]) {
        let at = |id: u64| shown.iter().position(|r| r.j.id == id);
        let l = &mut self.vlist;
        match l.anchor.and_then(at).zip(at(id)) {
            Some((a, b)) if keys.shift => {
                if !keys.command {
                    l.selected.clear();
                }
                l.selected.extend(shown[a.min(b)..=a.max(b)].iter().map(|r| r.j.id));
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

    fn video_keys(&mut self, ui: &Ui, v: &View, vv: &Videos, shown: &[&Row]) {
        let ctx = ui.ctx();
        let menu = self.vlist.menu.is_some() || self.vlist.blank_menu.is_some() || egui::Popup::is_any_open(ctx);
        if ctx.memory(|m| m.focused()).is_some() || menu || self.removing.is_some() || v.power_in.is_some() || v.notice.is_some() {
            return;
        }
        let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if key(egui::Modifiers::COMMAND, egui::Key::F) {
            self.search_videos(ctx);
        }
        if key(egui::Modifiers::COMMAND, egui::Key::A) {
            self.vlist.selected = shown.iter().map(|r| r.j.id).collect();
        }
        if key(egui::Modifiers::NONE, egui::Key::Delete) {
            let rows = self.chosen_videos(vv);
            self.do_videos(ctx, &rows, Do::Remove);
        }
        if key(egui::Modifiers::NONE, egui::Key::Escape) {
            if self.vlist.selected.is_empty() { self.vlist.search = None } else { self.vlist.selected.clear() }
        }
    }

    fn search_videos(&mut self, ctx: &egui::Context) {
        self.vlist.search.get_or_insert_default();
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("video-search")));
    }

    fn video_tabs(&mut self, ui: &mut Ui, v: &View, vv: &Videos) {
        let count = |f: Filter| vv.rows.iter().filter(|r| f.shows(r.j.status)).count();
        ui.spacing_mut().item_spacing.x = 16.0;
        for (f, label) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Waiting, "Waiting"), (Filter::Done, "Done"), (Filter::Failed, "Failed")] {
            let c = count(f);
            if f != Filter::All && c == 0 && self.filter_videos != f {
                continue;
            }
            if w::tab(ui, &format!("{label} {c}"), self.filter_videos == f).clicked() {
                self.filter_videos = f;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let paused = v.settings.videos_paused;
            let coming = vv.rows.iter().any(|r| open(r.j.status));
            if paused || coming {
                let (label, kind) = if paused { ("Resume all", Kind::Primary) } else { ("Pause all", Kind::Soft) };
                if w::button(ui, label, kind, true).clicked() {
                    self.vids.pause_all(!paused);
                }
            }
            if coming || v.power.is_some() {
                self.after(ui, v);
            }
            if icons::toggle(ui, Icon::Search, "Search (Ctrl+F)", self.vlist.search.is_some()).clicked() && self.vlist.search.take().is_none() {
                self.search_videos(ui.ctx());
            }
            ui.add_space(4.0);
            if count(Filter::Failed) > 0 && self.filter_videos != Filter::Done && ui.available_width() > 80.0 {
                if w::button(ui, "Retry failed", Kind::Quiet, true).clicked() {
                    self.vids.retry_failed();
                }
            } else if count(Filter::Done) > 0 && ui.available_width() > 90.0 && w::button(ui, "Clear finished", Kind::Quiet, true).on_hover_text("Takes finished videos off this list; the files stay").clicked() {
                self.vids.clear_done();
            }
        });
    }

    fn chosen_bar(&mut self, ui: &mut Ui, vv: &Videos) {
        let rows = self.chosen_videos(vv);
        ui.label(RichText::new(format!("{} selected", rows.len())).font(theme::medium(12.5)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if icons::button(ui, Icon::Close, "Select nothing (Esc)").clicked() {
                self.vlist.selected.clear();
            }
            for (name, act, _) in doable(&rows).into_iter().rev() {
                if matches!(act, Do::Pause | Do::Resume | Do::Retry | Do::High(_) | Do::Remove) && w::button(ui, name, Kind::Quiet, true).clicked() {
                    self.do_videos(ui.ctx(), &rows, act);
                }
            }
        });
    }

    /// Clicks beside the videos.
    fn blank_videos(&mut self, ui: &mut Ui, vv: &Videos, area: Rect, shown: &[&Row]) {
        let r = ui.interact(area, egui::Id::new("videos-blank"), Sense::click());
        if r.clicked() {
            self.vlist.selected.clear();
        }
        let new = r.secondary_clicked();
        if new {
            self.vlist.blank_menu = r.interact_pointer_pos();
        }
        let mut at = self.vlist.blank_menu;
        w::menu_at(ui.ctx(), "videos-menu", &mut at, new, 190.0, |ui| {
            if w::menu_item(ui, "Paste link", Mark::Key("Ctrl+V")) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            if !shown.is_empty() && w::menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
                self.vlist.selected = shown.iter().map(|r| r.j.id).collect();
            }
            if vv.rows.iter().any(|r| r.j.status == Status::Done) {
                w::menu_line(ui);
                if w::menu_item(ui, "Clear finished", Mark::None) {
                    self.vids.clear_done();
                }
            }
        });
        self.vlist.blank_menu = at;
    }

    fn do_videos(&mut self, ctx: &egui::Context, rows: &[&Row], act: Do) {
        let Some(first) = rows.first() else { return };
        let ids: Vec<u64> = rows.iter().map(|r| r.j.id).collect();
        let only = |s: Status| rows.iter().filter(|r| r.j.status == s).map(|r| r.j.id).collect::<Vec<_>>();
        match act {
            Do::Open => first.j.target.iter().for_each(|t| open_path(t)),
            Do::Folder => open_path(first.j.target.as_deref().and_then(|t| t.parent()).unwrap_or(&first.j.dest)),
            Do::Pause => self.vids.pause(&ids),
            Do::Resume => self.vids.resume(&only(Status::Paused)),
            Do::Retry => self.vids.resume(&only(Status::Failed)),
            Do::High(on) => self.vids.set_high(&ids, on),
            Do::Next => self.vids.move_to_top(&ids),
            Do::CopyLink => ctx.copy_text(rows.iter().map(|r| r.j.url.as_str()).collect::<Vec<_>>().join("\n")),
            Do::Remove => {
                let left: Vec<_> = rows.iter().filter(|r| r.j.status != Status::Done).collect();
                let lost = left.iter().map(|r| r.j.done).sum();
                if lost > 20 << 20 || left.len() > 1 {
                    let (question, name) = if rows.len() == 1 { ("Remove this video?", first.j.title.clone()) } else { ("Remove these videos?", format!("{} videos", rows.len())) };
                    self.removing = Some(Removal { ids, question, name, lost, kept: rows.len() - left.len(), videos: true });
                } else {
                    self.vids.remove(&ids);
                }
            }
        }
    }

    /// A playlist's heading.
    fn set_row(&mut self, ui: &mut Ui, p: &Palette, s: &Set, rect: Rect) -> Option<Hit> {
        let resp = ui.interact(rect, egui::Id::new(("set", s.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        let has = |x: Status| s.rows.iter().any(|r| r.j.status == x);
        let selected = !self.vlist.selected.is_empty() && s.rows.iter().all(|r| self.vlist.selected.contains(&r.j.id));
        list::backdrop(ui, p, rect, true, over, selected);
        let (mid, is_open) = (rect.center().y - 1.0, self.set_open(s));
        icons::paint(ui.painter(), pos2(rect.left() + 9.0, mid), if is_open { Icon::Down } else { Icon::Right }, p.sub);
        let (n, done) = (s.rows.len(), s.rows.iter().filter(|r| r.j.status == Status::Done).count());
        let failed = s.rows.iter().filter(|r| r.j.status == Status::Failed).count();
        let mut text = if done == n { format!("{n} videos") } else { format!("{done} of {n} videos") };
        if failed > 0 {
            text += &format!(" · {failed} failed");
        }
        let end = ui.painter().text(pos2(rect.right() - ACTS - 8.0, mid), Align2::RIGHT_CENTER, text, theme::mono(11.0), p.sub).left();
        let cut = name(ui, pos2(rect.left() + 21.0, mid), end - 14.0, s.name, theme::semibold(13.0), p.ink);
        if done == n || done == 0 && !has(Status::Active) {
            ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        } else {
            // Counted by videos, as most of their sizes aren't known yet.
            let part = |r: &&Row| if r.j.status == Status::Done { 1000 } else { r.j.done * 1000 / r.j.size.max(r.j.done).max(1) };
            under(ui, p, rect, ("set-bar", s.id), s.rows.iter().map(part).sum(), n as u64 * 1000, if has(Status::Active) { p.accent } else { p.faint });
        }
        if over {
            let mut child = acts(ui, rect, ("set-acts", s.id));
            let ui = &mut child;
            if icons::button(ui, Icon::Close, if done == n { "Take off the list" } else { "Remove" }).clicked() {
                self.do_videos(ui.ctx(), &s.rows, Do::Remove);
            }
            if has(Status::Active) || has(Status::Queued) {
                if icons::button(ui, Icon::Pause, "Pause").clicked() {
                    self.do_videos(ui.ctx(), &s.rows, Do::Pause);
                }
            } else if has(Status::Paused) {
                if icons::button(ui, Icon::Play, "Resume").clicked() {
                    self.do_videos(ui.ctx(), &s.rows, Do::Resume);
                }
            } else if failed > 0 && icons::button(ui, Icon::Retry, "Try again").clicked() {
                self.do_videos(ui.ctx(), &s.rows, Do::Retry);
            }
            if done > 0 && icons::button(ui, Icon::Folder, "Open its folder").clicked() {
                self.do_videos(ui.ctx(), &s.rows, Do::Folder);
            }
        }
        let hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Menu(s.rows.iter().map(|r| r.j.id).collect(), at)),
            _ => resp.clicked().then_some(Hit::Show(s.id, !is_open)),
        };
        if cut {
            resp.on_hover_text(s.name);
        }
        hit
    }

    #[allow(clippy::too_many_arguments)]
    fn video_row(&mut self, ui: &mut Ui, p: &Palette, v: &View, vv: &Videos, r: &Row, full: Rect, inside: bool) -> Option<Hit> {
        let j = &r.j;
        let rect = if inside { full.with_min_x(full.left() + 15.0) } else { full };
        let resp = ui.interact(rect, egui::Id::new(("video", j.id)), Sense::click());
        let over = resp.hovered() || resp.contains_pointer();
        list::backdrop(ui, p, rect, false, over, self.vlist.selected.contains(&j.id));
        let pic = Rect::from_min_size(pos2(rect.left() + 6.0, rect.center().y - PIC.y / 2.0 - 0.5), PIC);
        ui.painter().rect_filled(pic, 6, p.sunken);
        if !self.thumbs.paint(ui, pic, Key::Job(j.id), j.thumb.as_deref(), 6) {
            icons::paint(ui.painter(), pic.center(), if j.quality.audio() { Icon::Sound } else { Icon::Video }, p.faint);
        }
        if let Some(s) = j.secs {
            stamp(ui, pic, &fmt::clock(s), 9.5);
        }
        let done = j.status == Status::Done;
        if done {
            let play = ui.interact(pic, egui::Id::new(("play", j.id)), Sense::click());
            let t = w::hover_t(ui, &play, true);
            if t > 0.0 {
                ui.painter().rect_filled(pic, 6, Color32::from_black_alpha((130.0 * t) as u8));
                icons::paint_large(ui.painter(), pic.center(), Icon::Play, 1.5, Color32::WHITE.gamma_multiply(t));
            }
            if play.clicked() {
                self.do_videos(ui.ctx(), &[r], Do::Open);
            }
        }

        let (up, low) = (rect.center().y - 9.5, rect.center().y + 9.5);
        let right = rect.right() - ACTS - 8.0;
        let put = |y: f32, s: String, c: Color32| ui.painter().text(pos2(right, y), Align2::RIGHT_CENTER, s, theme::mono(11.0), c).left();
        let paused = v.settings.videos_paused;
        let (word, color) = match j.status {
            Status::Active if r.speed > 512.0 && j.done > 0 => {
                // Its share of the figure above, so the two never disagree.
                let all: f64 = vv.rows.iter().map(|r| r.speed).sum();
                (fmt::speed(vv.speed * r.speed / all), p.ink)
            }
            Status::Active if j.done > 0 => ("Connecting".into(), p.sub),
            Status::Active => ("Starting".into(), p.sub),
            Status::Checking => ("Finishing".into(), p.sub),
            Status::Queued if paused => ("Paused".into(), p.sub),
            Status::Queued => (r.again.map_or("Waiting".into(), |s| format!("Again in {}", fmt::time(s))), p.sub),
            Status::Paused => ("Paused".into(), p.sub),
            Status::Done => ("Done".into(), p.sub),
            Status::Failed => ("Failed".into(), p.danger),
        };
        let mut size = if j.size == 0 { String::new() } else if done { fmt::size(j.size) } else { so_far(j.done, j.size) };
        if j.status == Status::Active && r.speed > 2048.0 && j.size > j.done && rect.width() > 560.0 {
            size = format!("{size} · {}", fmt::time(((j.size - j.done) as f64 / r.speed) as u64));
        }
        if j.status == Status::Failed {
            size.clear();
        }
        let (end_up, end_low) = (put(up, word, color), put(low, size, p.sub));
        if !over && !done && j.done > 0 && j.size > 0 && j.status != Status::Failed {
            ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, percent(j.done, j.size), theme::mono(11.0), p.sub);
        }
        let mut x = pic.right() + 12.0;
        if j.high && open(j.status) {
            icons::paint(ui.painter(), pos2(x + 4.5, up), Icon::High, p.accent);
            x += 16.0;
        }
        let cut = name(ui, pos2(x, up), end_up - 14.0, &j.title, theme::semibold(13.0), p.ink);
        let x = pic.right() + 12.0;
        let quality = j.kind();
        let trouble = j.error.as_ref().filter(|_| !done && matches!(j.status, Status::Failed | Status::Queued));
        let cut_low = match (trouble, &j.note) {
            (Some(e), _) => name(ui, pos2(x, low), end_low - 14.0, e, theme::sans(12.0), if j.status == Status::Failed { p.danger } else { p.warn }),
            (None, Some(n)) if done => name(ui, pos2(x, low), end_low - 14.0, n, theme::sans(12.0), p.warn),
            _ => {
                let about = [quality.as_str(), &j.site, &j.by].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                name(ui, pos2(x, low), end_low - 14.0, &about, theme::sans(12.0), p.sub)
            }
        };
        if j.done > 0 && !done {
            let color = match j.status {
                Status::Active | Status::Checking => p.accent,
                Status::Failed => p.danger,
                _ => p.faint,
            };
            under(ui, p, rect, ("video-bar", j.id), j.done, j.size, color);
        } else {
            ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        }

        if over {
            let mut child = acts(ui, rect, ("video-acts", j.id));
            let ui = &mut child;
            let mut act = None;
            if icons::button(ui, Icon::Close, if done { "Take off the list" } else { "Remove" }).clicked() {
                act = Some(Do::Remove);
            }
            let (icon, tip, does) = match j.status {
                Status::Active | Status::Queued => (Icon::Pause, "Pause", Some(Do::Pause)),
                Status::Paused => (Icon::Play, "Resume", Some(Do::Resume)),
                Status::Failed => (Icon::Retry, "Try again", Some(Do::Retry)),
                Status::Done => (Icon::Folder, "Open its folder", Some(Do::Folder)),
                Status::Checking => (Icon::Pause, "", None),
            };
            if does.is_some() && icons::button(ui, icon, tip).clicked() {
                act = does;
            }
            if done && icons::button(ui, Icon::Play, "Play").clicked() {
                act = Some(Do::Open);
            }
            if matches!(j.status, Status::Queued | Status::Paused | Status::Active) && icons::toggle(ui, Icon::High, if j.high { "Back to normal priority" } else { "High priority" }, j.high).clicked() {
                act = Some(Do::High(!j.high));
            }
            if let Some(a) = act {
                self.do_videos(ui.ctx(), &[r], a);
            }
        }
        if resp.double_clicked() && done {
            self.do_videos(ui.ctx(), &[r], Do::Open);
        }
        let hit = match resp.interact_pointer_pos() {
            Some(at) if resp.secondary_clicked() => Some(Hit::Menu(vec![j.id], at)),
            _ => resp.clicked().then_some(Hit::Click(j.id)),
        };
        if cut || cut_low {
            let more = trouble.or(j.note.as_ref()).map(|e| format!("\n{e}")).unwrap_or_default();
            resp.on_hover_text(format!("{}{more}", j.title));
        }
        hit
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

fn acts(ui: &mut Ui, rect: Rect, id: impl std::hash::Hash + std::fmt::Debug) -> Ui {
    let at = Rect::from_min_max(pos2(rect.right() - ACTS, rect.center().y - 13.0), pos2(rect.right() - 2.0, rect.center().y + 12.0));
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(at).layout(Layout::right_to_left(Align::Center)));
    child.spacing_mut().item_spacing.x = 1.0;
    child
}

/// What can be done with these videos, in the menu's order.
fn doable(rows: &[&Row]) -> Vec<(&'static str, Do, Mark<'static>)> {
    let any = |s: &[Status]| rows.iter().any(|r| s.contains(&r.j.status));
    let all_done = rows.iter().all(|r| r.j.status == Status::Done);
    let same = rows.windows(2).all(|r| r[0].j.dest == r[1].j.dest);
    let coming: Vec<_> = rows.iter().filter(|r| open(r.j.status) && r.j.status != Status::Checking).collect();
    let high = coming.iter().all(|r| r.j.high);
    let one = rows.len() == 1;
    [
        (one && all_done, "Play", Do::Open, Mark::None),
        (same && any(&[Status::Done]), "Open its folder", Do::Folder, Mark::None),
        (any(&[Status::Active, Status::Queued]), "Pause", Do::Pause, Mark::None),
        (any(&[Status::Paused]), "Resume", Do::Resume, Mark::None),
        (any(&[Status::Failed]), "Try again", Do::Retry, Mark::None),
        (!coming.is_empty(), if high { "Normal priority" } else { "High priority" }, Do::High(!high), Mark::None),
        (any(&[Status::Queued, Status::Paused]), "Download next", Do::Next, Mark::None),
        (true, if one { "Copy link" } else { "Copy links" }, Do::CopyLink, Mark::None),
        (true, if all_done { "Take off the list" } else { "Remove" }, Do::Remove, Mark::Key("Del")),
    ].into_iter().filter(|x| x.0).map(|x| (x.1, x.2, x.3)).collect()
}
