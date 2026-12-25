//! The details below the list: how fast the selected download is and has
//! been, what's known about it, and its files.

use super::cards::{Card, Cards, Do, Key, Line};
use super::list::{figure, open_path, row, thousands, write, Cols, Hit, ROW};
use super::thumbs;
use super::*;
use crate::torrent::Part;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::Instant;

const TABS: f32 = 27.0;

/// What the details keep between frames.
#[derive(Default)]
pub struct Pane {
    pub part: Option<Part>,
    /// Speeds lately, of everything that's running.
    past: HashMap<Key, VecDeque<f32>>,
    at: Option<Instant>,
    /// The height while it's being dragged.
    drag: Option<f32>,
    files: Inside,
}

/// The files of what came together.
#[derive(Default)]
struct Inside {
    of: Option<Key>,
    find: String,
    selected: HashSet<u64>,
    anchor: Option<u64>,
    menu: Option<egui::Pos2>,
    folded: HashSet<PathBuf>,
    /// Whether keys are meant for these files, because one was clicked last.
    keys: bool,
    /// Their order, and what that was worked out from.
    sorted: Vec<usize>,
    from: u64,
}

/// Everything there is to say on the first page.
#[derive(Default)]
struct About {
    title: String,
    place: String,
    folder: Option<PathBuf>,
    part: Option<f64>,
    moving: bool,
    speed: f64,
    left: Option<u64>,
    up: Option<f64>,
    history: Vec<f32>,
    /// Whether there are figures to show at all.
    live: bool,
    trouble: Option<(String, Color32)>,
    /// The large figures of what has finished.
    big: Vec<(String, &'static str)>,
    facts: Vec<(&'static str, String)>,
}

impl Pane {
    /// Whether keys belong to the files that are shown, not to the list.
    pub fn has_keys(&self) -> bool {
        self.files.keys || self.files.menu.is_some()
    }

    pub fn drop_keys(&mut self) {
        self.files.keys = false;
    }
}

impl App {
    /// Notes how fast everything is, for the graphs.
    pub(super) fn sample(&mut self, all: &[Cards; 4], lines: &[Line]) {
        let since = self.pane.at.map(|t| t.elapsed().as_secs_f64());
        if since.is_some_and(|s| s < 0.5) {
            return;
        }
        // The window was closed meanwhile.
        if since.is_none_or(|s| s > 4.0) {
            self.pane.past.clear();
        }
        self.pane.at = Some(Instant::now());
        for l in lines {
            if !l.busy() && !self.pane.past.contains_key(&l.key) {
                continue;
            }
            let h = self.pane.past.entry(l.key).or_default();
            h.push_back(all[l.side() as usize].speed_of(&l.rows) as f32);
            while h.len() > 120 {
                h.pop_front();
            }
        }
        // Forgets what has stopped long ago.
        self.pane.past.retain(|k, h| h.iter().any(|s| *s > 0.0) || lines.iter().any(|l| l.key == *k && l.busy()));
    }

    /// What's selected, as lines; one that was found inside of another is a
    /// line of its own.
    fn picked<'a>(&self, lines: &[Line<'a>]) -> Vec<Line<'a>> {
        let sel = &self.list.selected;
        if sel.is_empty() {
            return vec![];
        }
        let mut out: Vec<Line> = vec![];
        for l in lines {
            if sel.contains(&l.key) {
                out.push(Line { key: l.key, name: l.name, rows: l.rows.clone() });
            } else if matches!(l.key, Key::Set(..)) {
                out.extend(l.rows.iter().filter(|r| sel.contains(&Key::One(r.side, r.id))).map(|r| Line { key: Key::One(r.side, r.id), name: &r.name, rows: vec![r] }));
            }
        }
        out
    }

    pub(super) fn details(&mut self, ui: &mut Ui, p: &Palette, v: &View, all: &[Cards; 4], lines: &[Line]) {
        self.sample(all, lines);
        let room = ui.available_height();
        let most = room - 39.0 - 24.0 - ROW * 4.0;
        let fits = most > 100.0;
        let open = v.settings.pane_open && fits;
        let tall = if open { self.pane.drag.unwrap_or(v.settings.pane as f32).clamp(100.0, most) } else { TABS };
        egui::Panel::bottom("pane").exact_size(tall).frame(egui::Frame::NONE.fill(p.card)).show_separator_line(false).show(ui, |ui| {
            let rect = ui.max_rect();
            let head = rect.with_max_y(rect.top() + TABS);
            ui.painter().rect_filled(head, 0, p.bar);
            ui.painter().hline(head.x_range(), head.top() + 0.5, Stroke::new(1.0, p.line));
            let picked = self.picked(lines);
            let torrent = match &picked[..] {
                [l] => l.rows[0].torrent.as_deref().filter(|_| l.rows.len() == 1),
                _ => None,
            };
            let set = matches!(&picked[..], [l] if matches!(l.key, Key::Set(..)));
            let parts: &[(Part, &str)] = match () {
                _ if torrent.is_some() => &[(Part::General, "General"), (Part::Files, "Files"), (Part::Peers, "Peers"), (Part::Trackers, "Trackers"), (Part::Pieces, "Progress")],
                _ if set => &[(Part::General, "General"), (Part::Files, "Files")],
                _ => &[(Part::General, "General")],
            };
            if !open || !set || self.pane.part != Some(Part::Files) {
                self.pane.drop_keys();
            }
            let part = self.pane.part.filter(|x| parts.iter().any(|y| y.0 == *x)).unwrap_or(Part::General);
            let mut tabs = ui.new_child(egui::UiBuilder::new().id_salt("pane-tabs").max_rect(head.with_min_x(head.left() + 4.0)).layout(Layout::left_to_right(Align::Center)));
            tabs.spacing_mut().item_spacing.x = 0.0;
            for (x, name) in parts {
                if w::tab(&mut tabs, name, None, open && *x == part).clicked() {
                    self.pane.part = Some(*x);
                    self.eng.set(|s| s.pane_open = true);
                }
            }
            let mut end = ui.new_child(egui::UiBuilder::new().id_salt("pane-end").max_rect(Rect::from_min_max(pos2(tabs.min_rect().right() + 10.0, head.top()), pos2(head.right() - 6.0, head.bottom()))).layout(Layout::right_to_left(Align::Center)));
            end.spacing_mut().item_spacing.x = 6.0;
            if fits && icons::button(&mut end, if open { Icon::Down } else { Icon::Up }, if open { "Hide the details" } else { "Show the details" }).clicked() {
                self.eng.set(|s| s.pane_open = !open);
            }
            if !open {
                return;
            }
            // Its upper edge can be dragged.
            let grip = ui.interact(Rect::from_min_max(pos2(rect.left(), rect.top() - 3.0), pos2(rect.right(), rect.top() + 4.0)), egui::Id::new("pane-grip"), Sense::drag());
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if let Some(at) = grip.interact_pointer_pos().filter(|_| grip.dragged()) {
                self.pane.drag = Some((rect.bottom() - at.y).clamp(100.0, most));
            }
            if let Some(h) = self.pane.drag.take_if(|_| grip.drag_stopped()) {
                self.eng.set(|s| s.pane = h as u32);
            }
            let body = Rect::from_min_max(pos2(rect.left() + 15.0, head.bottom()), pos2(rect.right() - 15.0, rect.bottom()));
            ui.set_clip_rect(rect.intersect(ui.clip_rect()));
            match (part, torrent, &picked[..]) {
                (Part::General, _, _) => {
                    let about = self.about(p, v, all, lines, &picked);
                    self.general(ui, p, all, &picked, about, body);
                }
                (x, Some(r), _) => self.torrent_part(ui, &mut end, p, r, x, body.with_min_y(body.top() + 6.0).expand2(vec2(if x == Part::Pieces { 0.0 } else { 9.0 }, 0.0))),
                (_, None, [l]) => self.set_files(ui, &mut end, p, v, all, l, rect.with_min_y(head.bottom())),
                _ => {}
            }
        });
    }

    fn about(&self, p: &Palette, v: &View, all: &[Cards; 4], lines: &[Line], picked: &[Line]) -> About {
        let every: Vec<&Line> = lines.iter().collect();
        let these: Vec<&Line> = if picked.is_empty() { every } else { picked.iter().collect() };
        let coming: Vec<&Card> = these.iter().filter(|l| !l.finished()).flat_map(|l| &l.rows).filter(|r| picked.len() == 1 || !r.is(Status::Failed)).copied().collect();
        let by_side = |f: &dyn Fn(&Cards, &[&Card]) -> f64| all.iter().map(|c| {
            let rows: Vec<&Card> = these.iter().filter(|l| l.side() == c.side).flat_map(|l| l.rows.iter().copied()).collect();
            if rows.is_empty() { 0.0 } else { f(c, &rows) }
        }).sum::<f64>();
        let (speed, average) = (by_side(&|c, r| c.speed_of(r)), by_side(&|c, r| c.average_of(r)));
        let left: u64 = coming.iter().filter(|r| r.open() && !r.is(Status::Paused) && !all[r.side as usize].paused).map(|r| r.size.saturating_sub(r.done.min(r.size))).sum();
        let mut a = About {
            speed,
            left: (left > 0 && average > 2048.0).then(|| (left as f64 / average) as u64),
            part: (!coming.is_empty()).then(|| cards::part(&coming)),
            moving: these.iter().any(|l| l.busy()),
            live: !coming.is_empty(),
            ..About::default()
        };
        let torrents = || these.iter().flat_map(|l| &l.rows).filter_map(|r| r.torrent.as_deref());
        if torrents().any(|t| t.running) {
            a.up = Some(torrents().map(|t| t.up).sum());
        }
        let known = coming.iter().all(|r| r.size > 0);
        let (got, whole) = (coming.iter().map(|r| if r.is(Status::Done) { r.size } else { r.done }).sum::<u64>(), coming.iter().map(|r| r.size).sum::<u64>());
        let received = match () {
            _ if coming.is_empty() => String::new(),
            _ if known => format!("{} of {}", fmt::size(got), fmt::size(whole)),
            _ if got > 0 => fmt::size(got),
            _ => String::new(),
        };
        a.facts.push(("Received", received));
        let mega = these.iter().any(|l| l.side() == Side::Mega && l.busy());
        let route = if mega { self.route_text(v).1 } else { String::new() };
        let [one] = picked else {
            let n = |f| these.iter().filter(|l| l.is_in(f)).count();
            let (busy, waits, done, failed) = (n(cards::Filter::Active), n(cards::Filter::Waiting), n(cards::Filter::Done), n(cards::Filter::Failed));
            let words = [(busy, "in progress"), (waits, "waiting"), (failed, "failed"), (done, "finished")];
            a.place = words.iter().filter(|w| w.0 > 0 && (w.1 != "finished" || a.part.is_none())).map(|w| format!("{} {}", w.0, w.1)).collect::<Vec<_>>().join(", ");
            a.facts.push(("Still to come", if whole > got && known { fmt::size(whole - got) } else { String::new() }));
            a.facts.push(("MEGA connection", route));
            if picked.is_empty() {
                a.title = "Everything".into();
                a.history = together(all);
                a.facts.push(("Saves to", short_path(&v.settings.file_dest)));
                if done > 0 {
                    a.big = vec![(thousands(done), "Finished"), (sizes(&these.iter().copied().filter(|l| l.finished()).collect::<Vec<_>>()), "Size")];
                }
                // The graph stays, so that the end of it can be seen.
                a.live |= a.history.iter().any(|s| *s > 512.0);
            } else {
                a.title = format!("{} selected", picked.len());
                if a.live { a.facts.push(("Size", sizes(&these))) } else { a.big.push((sizes(&these), "Size")) }
                let each: Vec<Vec<f32>> = picked.iter().map(|l| self.past(l, all)).collect();
                a.history = add_up(&each.iter().map(|h| &h[..]).collect::<Vec<_>>());
            }
            return a;
        };
        a.title = one.name.into();
        a.history = self.past(one, all);
        let r = one.rows[0];
        let single = one.rows.len() == 1;
        if one.finished() {
            a.big.extend(one.size().map(|n| (fmt::size(n), "Size")));
            // Of what was downloaded before this was noted, it isn't known.
            if single && r.took >= 1000 {
                a.big.push((fmt::time(r.took / 1000), "Took"));
                let got = r.torrent.as_ref().map(|t| t.j.got).filter(|n| *n > 0).unwrap_or(r.size);
                a.big.push((fmt::speed(got as f64 * 1000.0 / r.took as f64), "Average speed"));
            } else if !single {
                a.big.push((thousands(one.rows.len()), if r.side == Side::Videos { "Videos" } else { "Files" }));
            }
        }
        if single {
            a.trouble = match (&r.error, &r.note) {
                (Some(e), _) if r.is(Status::Failed) => Some((e.clone(), p.danger)),
                (Some(e), _) if r.open() => Some((e.clone(), p.warn)),
                _ if r.gone => Some(("It isn't here any more: moved, renamed or deleted".into(), p.warn)),
                (_, Some(n)) if r.is(Status::Done) => Some((n.clone(), p.warn)),
                _ => None,
            };
            if r.is(Status::Failed) {
                (a.live, a.part) = (false, None);
                a.facts[0].1 = if r.done > 0 { format!("{} of {}", fmt::size(r.done), if r.size > 0 { fmt::size(r.size) } else { "an unknown size".into() }) } else { String::new() };
            }
        }
        if let (true, Some((name, n))) = (single, r.task) {
            a.part = Some(n as f64 / 100.0);
            a.facts.insert(0, ("Now", name.into()));
        }
        if let Some(x) = r.extracting().filter(|x| single && x.size > 0) {
            (a.live, a.moving, a.part) = (true, true, Some(x.done as f64 / x.size as f64));
            (a.speed, a.left) = (x.speed, x.left);
            a.trouble = None;
            a.facts = vec![("Extracted", format!("{} of {}", fmt::size(x.done), fmt::size(x.size)))];
            a.facts.push(("Files", if x.files.1 > 0 { format!("{} of {}", thousands(x.files.0 as usize), thousands(x.files.1 as usize)) } else { String::new() }));
        }
        let to = if r.extracted && single { r.target.clone() } else { None };
        let folder = to.unwrap_or_else(|| match (&r.target, single) {
            (Some(t), true) if r.is(Status::Done) => t.parent().unwrap_or(t).to_path_buf(),
            _ => common(&one.rows),
        });
        a.place = short_path(&folder);
        a.folder = Some(folder);
        if !single {
            let done = one.rows.iter().filter(|r| r.is(Status::Done)).count();
            let failed = one.rows.iter().filter(|r| r.is(Status::Failed)).count();
            if !one.finished() { a.facts.push((if r.side == Side::Videos { "Videos" } else { "Files" }, if done == one.rows.len() || done == 0 { thousands(one.rows.len()) } else { format!("{} of {}", thousands(done), thousands(one.rows.len())) })) }
            a.facts.push(("Failed", if failed > 0 { thousands(failed) } else { String::new() }));
        }
        let finished = one.rows.iter().map(|r| r.finished).max().unwrap_or(0);
        if let Some(t) = r.torrent.as_deref() {
            a.facts.extend(self.torrent_facts(t));
        } else {
            match (&r.video, r.side) {
                (Some(j), _) => {
                    if single {
                        a.facts.push(("Quality", j.kind()));
                        a.facts.push(("Length", j.length().map(fmt::clock).unwrap_or_default()));
                    }
                    a.facts.push(("From", [j.by.as_str(), j.site.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")));
                    if single {
                        a.facts.push(("Language", j.extra.voice.as_ref().map(|v| v.name.clone()).unwrap_or_default()));
                        a.facts.push(("Subtitles", j.subs.as_ref().map(|s| s.name.clone()).unwrap_or_default()));
                        a.facts.push(("Done to it", j.info.clone().unwrap_or_default()));
                    }
                }
                (_, Side::Mega) => {
                    a.facts.push(("From", "MEGA".into()));
                    a.facts.push(("Connection", route));
                }
                _ => {
                    a.facts.push(("Type", if single { cards::kind_of(&r.name) } else { String::new() }));
                    a.facts.push(("From", crate::web::site(&r.url)));
                }
            }
            // The list says so already.
            a.facts.push(("Added", if one.finished() { String::new() } else { fmt::day(one.added()) }));
            a.facts.push(("Finished", if one.finished() { fmt::day(finished) } else { String::new() }));
            if single && !r.url.is_empty() {
                a.facts.push(("Link", r.url.clone()));
            }
        }
        a
    }

    /// A download's speed lately. One that has its kind to itself was
    /// measured all along, even while the window was closed.
    fn past(&self, l: &Line, all: &[Cards; 4]) -> Vec<f32> {
        let c = &all[l.side() as usize];
        let alone = l.busy() && c.rows.iter().all(|r| !r.is(Status::Active) || l.rows.iter().any(|x| x.id == r.id));
        if alone { c.history.clone() } else { self.pane.past.get(&l.key).map(|h| h.iter().copied().collect()).unwrap_or_default() }
    }

    fn general(&mut self, ui: &mut Ui, p: &Palette, all: &[Cards; 4], picked: &[Line], a: About, body: Rect) {
        let painter = ui.painter().clone();
        let row0 = body.top() + 20.0;
        let end = match a.part {
            Some(x) => painter.text(pos2(body.right(), row0), Align2::RIGHT_CENTER, percent((x * 1e6) as u64, 1_000_000), theme::semibold(13.0), p.ink).left() - 14.0,
            None => self.do_next(ui, all, picked, body, row0),
        };
        let (cut, x) = write(ui, pos2(body.left(), row0), (end - 90.0).max(body.left() + body.width() * 0.6), &a.title, theme::semibold(13.5), p.ink);
        if cut {
            ui.interact(Rect::from_min_max(pos2(body.left(), row0 - 9.0), pos2(x, row0 + 9.0)), egui::Id::new("pane-title"), Sense::hover()).on_hover_text(&a.title);
        }
        if x + 60.0 < end {
            let (_, right) = write(ui, pos2(x + 10.0, row0), end, &a.place, theme::sans(12.5), p.sub);
            if let Some(f) = &a.folder {
                let r = ui.interact(Rect::from_min_max(pos2(x + 8.0, row0 - 9.0), pos2(right + 2.0, row0 + 9.0)), egui::Id::new("pane-place"), Sense::click());
                if w::hover_t(ui, &r, true) > 0.0 {
                    painter.hline(x + 10.0..=right, row0 + 8.0, Stroke::new(1.0, p.sub));
                }
                if r.on_hover_text("Open the folder").clicked() {
                    match picked {
                        [l] => self.act(ui.ctx(), all, &l.rows, Do::Folder),
                        _ => open_path(f),
                    }
                }
            }
        }
        let mut y = row0 + 18.0;
        if let Some(part) = a.part {
            list::progress_bar(ui, p, Rect::from_min_max(pos2(body.left(), y), pos2(body.right(), y + 5.0)), part, if a.moving { p.accent } else { p.sub });
            y += 5.0;
        }
        let mut left = body.left();
        if a.live {
            self::figures(ui, p, &a, Rect::from_min_max(pos2(body.left(), y + 4.0), pos2(body.right(), y + 74.0)));
            y += 74.0;
        } else if let ([l], true) = (picked, body.height() > 100.0) {
            // A video's picture, which plays it once it's there.
            if let Some(j) = l.rows[0].video.as_ref().filter(|j| l.rows.len() == 1 && j.thumb.is_some()) {
                let pic = Rect::from_min_size(pos2(body.left(), y), vec2(160.0, 90.0));
                ui.painter().rect_filled(pic, 4, p.sunken);
                if !self.thumbs.paint(ui, pic, thumbs::Key::Job(j.id), j.thumb.as_deref(), 4) {
                    icons::paint(ui.painter(), pic.center(), Icon::Video, p.faint);
                }
                if l.finished() {
                    let r = ui.interact(pic, egui::Id::new("pane-play"), Sense::click());
                    let t = w::hover_t(ui, &r, true);
                    if t > 0.0 {
                        ui.painter().rect_filled(pic, 4, Color32::from_black_alpha((110.0 * t) as u8));
                        icons::paint_large(ui.painter(), pic.center(), Icon::Play, 1.6, Color32::WHITE.gamma_multiply(t));
                    }
                    if r.clicked() {
                        self.act(ui.ctx(), all, &l.rows, Do::Open);
                    }
                }
                left = pic.right() + 18.0;
            }
        }
        if !a.live && !a.big.is_empty() {
            let mut x = left;
            for (text, name) in &a.big {
                x = number(ui, p, pos2(x, y + 25.0), &split(text), name, true, 100.0);
            }
            y += 51.0;
        }
        if let Some((text, color)) = &a.trouble {
            y += if a.live { 8.0 } else { 0.0 };
            let g = painter.layout(text.clone(), theme::sans(12.5), *color, body.right() - left);
            let tall = g.size().y;
            painter.galley(pos2(left, y), g, *color);
            y += tall + 6.0;
            if let ([l], false) = (picked, a.live) {
                let r = l.rows[0];
                if r.is(Status::Failed) {
                    let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("trouble").max_rect(Rect::from_min_size(pos2(left, y + 2.0), vec2(body.right() - left, 26.0))).layout(Layout::left_to_right(Align::Center)));
                    if w::button(&mut slot, "Try again", if r.stale { Kind::Soft } else { Kind::Primary }, true).clicked() {
                        self.act(ui.ctx(), all, &l.rows, Do::Resume);
                    }
                    if r.side != Side::Torrents && w::button(&mut slot, "Change link", if r.stale { Kind::Primary } else { Kind::Soft }, true).clicked() {
                        self.act(ui.ctx(), all, &l.rows, Do::Relink);
                    }
                    if r.caught && w::button(&mut slot, super::dpicker::IN_FIREFOX, Kind::Soft, true).clicked() {
                        self.act(ui.ctx(), all, &l.rows, Do::Firefox);
                    }
                    y += 34.0;
                } else if matches!(r.unpack, Some(crate::unpack::State::Password(_))) {
                    let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("trouble").max_rect(Rect::from_min_size(pos2(left, y + 2.0), vec2(body.right() - left, 26.0))).layout(Layout::left_to_right(Align::Center)));
                    if w::button(&mut slot, "Enter password", Kind::Primary, true).clicked() {
                        self.act(ui.ctx(), all, &l.rows, Do::Extract);
                    }
                    y += 34.0;
                }
            } else if let Some(r) = picked.first().filter(|l| picked.len() == 1 && l.rows.len() == 1).map(|l| l.rows[0]).filter(|r| r.caught && r.open()) {
                // It's tried again and again, which nobody has to wait for.
                let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("trouble").max_rect(Rect::from_min_size(pos2(left, y + 2.0), vec2(body.right() - left, 26.0))).layout(Layout::left_to_right(Align::Center)));
                if w::button(&mut slot, super::dpicker::IN_FIREFOX, Kind::Soft, true).clicked() {
                    self.act(ui.ctx(), all, &[r], Do::Firefox);
                }
                y += 34.0;
            }
        }
        // The rest in columns, as many as there's room for.
        let facts: Vec<_> = a.facts.iter().filter(|f| !f.1.is_empty()).collect();
        let wide = body.right() - left;
        let across = ((wide / 180.0) as usize).clamp(1, 6);
        for (i, (name, text)) in facts.iter().enumerate() {
            let at = pos2(left + (i % across) as f32 * (wide / across as f32), y + 11.0 + (i / across) as f32 * 37.0);
            if at.y + 24.0 > body.bottom() {
                break;
            }
            write(ui, at, at.x + wide / across as f32 - 14.0, name, theme::sans(11.5), p.sub);
            let low = at + vec2(0.0, 15.5);
            let (cut, right) = write(ui, low, at.x + wide / across as f32 - 14.0, text, theme::sans(12.5), p.ink);
            if cut {
                ui.interact(Rect::from_min_max(low - vec2(0.0, 9.0), pos2(right, low.y + 9.0)), egui::Id::new(("fact", *name)), Sense::hover()).on_hover_text(text);
            }
        }
    }

    /// What's usually done with something that has finished, at the right end
    /// of its title. Returns where that starts.
    fn do_next(&mut self, ui: &mut Ui, all: &[Cards; 4], picked: &[Line], body: Rect, y: f32) -> f32 {
        let [l] = picked else { return body.right() };
        if !l.finished() {
            return body.right();
        }
        let r = l.rows[0];
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("do-next").max_rect(Rect::from_min_max(pos2(body.left(), y - 12.0), pos2(body.right(), y + 12.0))).layout(Layout::right_to_left(Align::Center)));
        slot.spacing_mut().item_spacing.x = 6.0;
        let mut act = None;
        for (can, icon, name, what) in [
            (l.rows.iter().any(|r| r.can_extract()), Icon::Extract, "Extract", Do::Extract),
            (!l.rows.iter().all(|r| r.gone), Icon::Folder, "Folder", Do::Folder),
            (l.rows.len() == 1 && !r.gone && !r.extracted && r.extracting().is_none(), if r.side == Side::Videos { Icon::Play } else { Icon::File }, if r.side == Side::Videos { "Play" } else { "Open" }, Do::Open),
        ] {
            if can && list::flat(&mut slot, icon, name, true, true).clicked() {
                act = Some(what);
            }
        }
        if let Some(a) = act {
            self.act(ui.ctx(), all, &l.rows, a);
        }
        slot.min_rect().left() - 14.0
    }

    /// What came together, one by one.
    #[allow(clippy::too_many_arguments)]
    fn set_files(&mut self, ui: &mut Ui, head: &mut Ui, p: &Palette, v: &View, all: &[Cards; 4], l: &Line, area: Rect) {
        let mut f = std::mem::take(&mut self.pane.files);
        if f.of != Some(l.key) {
            f = Inside { of: Some(l.key), ..Inside::default() };
        }
        let r = icons::button(head, Icon::Sort, "Sort and group");
        w::menu(&r, 190.0, false, |ui| {
            if let Some(o) = list::order_menu(ui, v.settings.order, Some("Order added")) {
                self.eng.set(|s| s.order = o);
            }
        });
        if l.rows.len() > 8 {
            // As high as the strip allows.
            head.scope(|ui| {
                ui.set_max_height(TABS);
                w::field(ui, "files-find", &mut f.find, "Filter by name", 170.0);
            });
        }
        // Sorted only when something about it has changed.
        let mut h = DefaultHasher::new();
        v.settings.order.hash(&mut h);
        l.rows.iter().for_each(|r| (r.id, r.time, r.size).hash(&mut h));
        let from = h.finish();
        let top = common(&l.rows);
        let folder = |r: &Card| r.dest.strip_prefix(&top).ok().map(|d| d.iter().map(|x| x.to_string_lossy()).collect::<Vec<_>>().join(" / ")).unwrap_or_default();
        if from != f.from || f.sorted.len() != l.rows.len() {
            let names: Vec<String> = l.rows.iter().map(|r| folder(r)).collect();
            f.sorted = v.settings.order.arrange(l.rows.len(), |i| (l.rows[i].name.as_str(), l.rows[i].size, l.rows[i].time), |i| &names[i]);
            f.from = from;
        }
        let find = f.find.trim().to_lowercase();
        let group = v.settings.order.group && l.rows.iter().any(|r| r.dest != top);
        let mut out: Vec<Result<&Card, (&PathBuf, usize)>> = vec![];
        let mut last: Option<&PathBuf> = None;
        for r in f.sorted.iter().map(|i| l.rows[*i]).filter(|r| find.is_empty() || r.name.to_lowercase().contains(&find)) {
            if group && last != Some(&r.dest) {
                out.push(Err((&r.dest, l.rows.iter().filter(|x| x.dest == r.dest).count())));
                last = Some(&r.dest);
            }
            if !group || !find.is_empty() || !f.folded.contains(&r.dest) {
                out.push(Ok(r));
            }
        }
        let shown: Vec<&Card> = out.iter().filter_map(|x| x.as_ref().ok().copied()).collect();
        let mut hit = None;
        let mut fold = None;
        let mut inner = ui.new_child(egui::UiBuilder::new().id_salt("set-files").max_rect(area));
        inner.spacing_mut().item_spacing.y = 0.0;
        let cols = Cols::new(area);
        egui::ScrollArea::vertical().id_salt(("set-scroll", l.key)).auto_shrink(false).max_height(area.height()).show_rows(&mut inner, ROW, out.len(), |ui, range| {
            for x in &out[range] {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                match x {
                    Ok(r) => {
                        let mut look = cards::look(p, &all[r.side as usize], &r.name, &[r]);
                        if v.settings.order.by == crate::order::SortBy::Date && r.time > 0 {
                            look.added = fmt::date(r.time);
                        }
                        hit = hit.take().or(row(ui, p, &cols, rect, r.id, &look, f.selected.contains(&r.id), if group { 16.0 } else { 0.0 }));
                    }
                    Err((dir, n)) => {
                        list::backdrop(ui, p, rect, resp.hovered(), false);
                        let mid = rect.center().y;
                        icons::paint(ui.painter(), pos2(rect.left() + 14.0, mid), if f.folded.contains(*dir) && find.is_empty() { Icon::Right } else { Icon::Down }, p.sub);
                        let name = dir.strip_prefix(&top).ok().filter(|d| !d.as_os_str().is_empty()).map_or_else(|| l.name.to_string(), |d| d.iter().map(|x| x.to_string_lossy()).collect::<Vec<_>>().join(" / "));
                        let end = figure(ui, pos2(rect.right() - 12.0, mid), if *n == 1 { "1 file".into() } else { format!("{} files", thousands(*n)) }, p.sub);
                        write(ui, pos2(rect.left() + 26.0, mid), end - 12.0, &name, theme::medium(12.5), p.ink);
                        if resp.clicked() {
                            fold = Some((*dir).clone());
                        }
                    }
                }
            }
        });
        if shown.is_empty() && !find.is_empty() {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, "No files match", theme::sans(12.5), p.sub);
        }
        if let Some(d) = fold {
            if !f.folded.remove(&d) {
                f.folded.insert(d);
            }
        }
        let new = matches!(hit, Some(Hit::Menu(..)));
        f.keys |= matches!(hit, Some(Hit::Click(_) | Hit::Menu(..)));
        let ctx = ui.ctx().clone();
        if f.keys && f.menu.is_none() && !self.covered() && !egui::Popup::is_any_open(&ctx) && ctx.memory(|m| m.focused()).is_none() {
            let rows: Vec<&Card> = shown.iter().filter(|r| f.selected.contains(&r.id)).copied().collect();
            let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
            let none = egui::Modifiers::NONE;
            if key(egui::Modifiers::COMMAND, egui::Key::A) {
                f.selected = shown.iter().map(|r| r.id).collect();
            } else if key(none, egui::Key::Escape) || rows.is_empty() && hit.is_none() {
                f.selected.clear();
                f.keys = false;
            } else if key(none, egui::Key::Delete) {
                self.act(&ctx, all, &rows, Do::Remove);
            } else if key(none, egui::Key::Enter) {
                self.act(&ctx, all, &rows, if rows.len() == 1 && rows[0].is(Status::Done) { Do::Open } else { Do::Folder });
            } else if key(none, egui::Key::Space) {
                let (_, pause) = App::can(all, &rows);
                self.act(&ctx, all, &rows, if pause { Do::Pause } else { Do::Resume });
            }
        }
        let of = |id: u64| shown.iter().find(|r| r.id == id);
        match hit {
            Some(Hit::Click(id)) => {
                let keys = ui.input(|i| i.modifiers);
                let at = |id: u64| shown.iter().position(|r| r.id == id);
                match f.anchor.and_then(at).zip(at(id)) {
                    Some((a, b)) if keys.shift => f.selected = shown[a.min(b)..=a.max(b)].iter().map(|r| r.id).collect(),
                    _ => {
                        if !keys.command {
                            f.selected = HashSet::from([id]);
                        } else if !f.selected.remove(&id) {
                            f.selected.insert(id);
                        }
                        f.anchor = Some(id);
                    }
                }
            }
            Some(Hit::Menu(id, at)) => {
                if !f.selected.contains(&id) {
                    (f.selected, f.anchor) = (HashSet::from([id]), Some(id));
                }
                f.menu = Some(at);
            }
            Some(Hit::Open(id)) => if let Some(r) = of(id) {
                self.act(ui.ctx(), all, &[r], if r.is(Status::Done) { Do::Open } else { Do::Folder });
            },
            Some(Hit::Extract(id)) => if let Some(r) = of(id) {
                self.act(ui.ctx(), all, &[r], Do::Extract);
            },
            Some(Hit::Turn(id, t)) => if let Some(r) = of(id) {
                self.act(ui.ctx(), all, &[r], t.does());
            },
            None => {}
        }
        w::menu_at(ui.ctx(), "file-menu", &mut f.menu, new, 190.0, |ui| {
            let rows: Vec<&Card> = shown.iter().filter(|r| f.selected.contains(&r.id)).copied().collect();
            self.menu(ui, all, &rows);
        });
        self.pane.files = f;
    }
}

/// "3 h 20 min" as its words, and which of them are figures.
fn split(text: &str) -> Vec<(String, bool)> {
    text.split(' ').map(|s| (s.to_string(), s.starts_with(|c: char| c.is_ascii_digit()))).collect()
}

/// How large all of these are together.
fn sizes(lines: &[&Line]) -> String {
    fmt::size(lines.iter().flat_map(|l| &l.rows).map(|r| r.size).sum())
}

/// A large figure standing on `at.y`, with its name below. Returns where the
/// next one goes, at least `least` further.
fn number(ui: &Ui, p: &Palette, at: egui::Pos2, parts: &[(String, bool)], name: &str, on: bool, least: f32) -> f32 {
    let painter = ui.painter();
    let mut x = at.x;
    for (i, (s, number)) in parts.iter().enumerate() {
        x += if i == 0 { 0.0 } else if *number { 6.0 } else { 3.5 };
        let (font, color) = if *number { (theme::semibold(25.0), if on { p.ink } else { p.faint }) } else { (theme::sans(13.0), p.sub) };
        x = w::on_baseline(painter, pos2(x, at.y), s, font, color);
    }
    let end = w::on_baseline(painter, at + vec2(0.5, 18.0), name, theme::sans(12.0), p.sub);
    (x.max(end) + 28.0).max(at.x + least)
}

/// Speed, time left, upload, and the last minute as a graph.
fn figures(ui: &Ui, p: &Palette, a: &About, rect: Rect) {
    let painter = ui.painter();
    let mut x = rect.left();
    let mut put = |parts: Vec<(String, bool)>, name: &str, on: bool, least: f32| x = number(ui, p, pos2(x, rect.top() + 40.0), &parts, name, on, least);
    let speed = |n: f64| split(&fmt::speed(n));
    put(speed(a.speed), "Speed", a.speed >= 1024.0, 118.0);
    let time = match a.left {
        Some(s) => split(&fmt::time(s)),
        None => vec![("–".to_string(), true)],
    };
    put(time, "Time left", a.left.is_some(), 88.0);
    if let Some(up) = a.up {
        put(speed(up), "Upload", up >= 1024.0, 96.0);
    }
    let graph = Rect::from_min_max(pos2(x + 4.0, rect.top() + 18.0), pos2(rect.right(), rect.top() + 66.0));
    if graph.width() > 80.0 {
        let top = a.history.iter().copied().fold(0.0, f32::max);
        if top > 1024.0 {
            painter.text(pos2(graph.right(), graph.top() - 8.0), Align2::RIGHT_CENTER, format!("Highest {}", fmt::speed(top as f64)), theme::sans(11.5), p.sub);
        }
        sparkline(ui, p, graph, &a.history);
    }
}

fn sparkline(ui: &Ui, p: &Palette, rect: Rect, history: &[f32]) {
    let painter = ui.painter();
    for i in 0..4 {
        let y = egui::lerp(rect.y_range(), i as f32 / 3.0);
        painter.hline(rect.x_range(), y.round() + 0.5, Stroke::new(1.0, p.line));
    }
    let top = history.iter().copied().fold(64.0 * 1024.0, f32::max) * 1.04;
    let step = rect.width() / 119.0;
    let x0 = rect.right() - step * history.len().saturating_sub(1) as f32;
    let pts: Vec<_> = history.iter().enumerate().map(|(i, s)| pos2(x0 + i as f32 * step, rect.bottom() - s / top * rect.height())).collect();
    let tint = p.accent.gamma_multiply(0.18);
    let mut fill = egui::Mesh::default();
    for (i, pt) in pts.iter().enumerate() {
        fill.colored_vertex(*pt, tint);
        fill.colored_vertex(pos2(pt.x, rect.bottom()), tint);
        if i > 0 {
            let n = i as u32 * 2;
            fill.add_triangle(n - 2, n - 1, n);
            fill.add_triangle(n - 1, n, n + 1);
        }
    }
    painter.add(fill);
    if history.iter().any(|s| *s > 0.0) {
        painter.add(egui::Shape::line(pts, Stroke::new(1.5, p.accent)));
    }
}

/// The speed of everything lately.
fn together(all: &[Cards; 4]) -> Vec<f32> {
    add_up(&all.iter().map(|c| &c.history[..]).collect::<Vec<_>>())
}

/// Adds these up from their ends, which are all now.
fn add_up(all: &[&[f32]]) -> Vec<f32> {
    let n = all.iter().map(|h| h.len()).max().unwrap_or(0);
    let mut out = vec![0.0; n];
    for h in all {
        h.iter().rev().zip(out.iter_mut().rev()).for_each(|(s, o)| *o += s);
    }
    out
}

/// The folder that all of these are in, or in folders of.
fn common(rows: &[&Card]) -> PathBuf {
    let mut all: Option<PathBuf> = None;
    for r in rows {
        match &mut all {
            Some(c) => while !r.dest.starts_with(&*c) && c.pop() {},
            None => all = Some(r.dest.clone()),
        }
    }
    all.unwrap_or_default()
}

/// "41 of 95", or only how many there are.
pub(super) fn peers(n: u64, all: i64) -> String {
    if all > n as i64 { format!("{n} of {all}") } else { n.to_string() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn graphs_add_up_from_now_backwards() {
        assert_eq!(super::add_up(&[&[1.0, 2.0, 3.0], &[10.0], &[]]), [1.0, 2.0, 13.0]);
    }
}
