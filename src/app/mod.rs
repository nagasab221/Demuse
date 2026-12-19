//! The window. It holds no download state of its own: every frame draws a
//! fresh [`View`] from the engine, and clicks call the engine back.

mod chrome;
mod list;
mod panels;
mod picker;
#[cfg(debug_assertions)]
mod testing;
pub mod tray;

use crate::engine::store::Status;
use crate::engine::{average, Engine, OpRow, RouteView, View};
use crate::power::Power;
use crate::ui::icons::{self, Icon};
use crate::ui::theme::{self, mix, Palette, ThemeChoice};
use crate::ui::widgets::{self as w, Kind, Mark};
use crate::fmt;
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Rect, RichText, Sense, Stroke, Ui};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KB: u64 = 1024;
/// The rail's width, and the margin beside every page.
const RAIL: f32 = 54.0;
const SIDE: f32 = 20.0;
const PRESETS: [u64; 5] = [0, 256 * KB, 512 * KB, 1024 * KB, 2048 * KB];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Active,
    Waiting,
    Done,
    Failed,
}

impl Filter {
    fn shows(self, s: Status) -> bool {
        match self {
            Filter::All => true,
            Filter::Active => matches!(s, Status::Active | Status::Checking),
            Filter::Waiting => matches!(s, Status::Queued | Status::Paused),
            Filter::Done => s == Status::Done,
            Filter::Failed => s == Status::Failed,
        }
    }

    /// Whether a download belongs here; of its files only those that
    /// [`shows`](Self::shows) agrees to are listed.
    fn has(self, o: &OpRow) -> bool {
        match self {
            Filter::All => true,
            Filter::Active => o.active,
            Filter::Waiting => o.left > 0 && !o.active,
            Filter::Done => o.complete(),
            Filter::Failed => o.failed > 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Downloads,
    /// Choosing files from a link; `App::picker` holds it.
    Picker,
    Proxies,
    Settings,
}

/// Files waiting for a yes before they're removed.
#[derive(Clone)]
struct Removal {
    ids: Vec<u64>,
    question: &'static str,
    name: String,
    /// Unfinished data that would be deleted, and finished files that stay.
    lost: u64,
    kept: usize,
}

pub struct App {
    eng: Arc<Engine>,
    applied: Option<Palette>,
    link: String,
    picker: Option<picker::Picker>,
    filter: Filter,
    page: Page,
    /// The custom limit while it's being typed.
    custom: Option<String>,
    removing: Option<Removal>,
    list: list::List,
    folder_choice: Option<(bool, Receiver<Option<std::path::PathBuf>>)>,
    inbox: Receiver<tray::Msg>,
    /// The open window, for waking it from elsewhere.
    window: Arc<Mutex<Option<egui::Context>>>,
    tray_shown: Arc<AtomicBool>,
    /// Why the window is closing, if not for its X.
    next: Option<tray::Next>,
    #[cfg(debug_assertions)]
    script: Option<testing::Script>,
}

impl App {
    fn new(eng: Arc<Engine>, link: Option<String>, inbox: Receiver<tray::Msg>, window: Arc<Mutex<Option<egui::Context>>>, tray_shown: Arc<AtomicBool>) -> App {
        let mut app = App {
            eng,
            applied: None,
            link: String::new(),
            picker: None,
            filter: Filter::All,
            page: Page::Downloads,
            custom: None,
            removing: None,
            list: Default::default(),
            folder_choice: None,
            inbox,
            window,
            tray_shown,
            next: None,
            #[cfg(debug_assertions)]
            script: testing::Script::from_env(),
        };
        if let Some(l) = link {
            app.open_link(&l);
        }
        #[cfg(debug_assertions)]
        if std::env::var("DEMUSE_DEMO").is_ok_and(|d| d == "pick") {
            (app.page, app.picker) = (Page::Picker, Some(picker::Picker::demo(&app.eng)));
        }
        app
    }

    fn open_link(&mut self, text: &str) {
        self.link = text.trim().to_string();
        if !self.link.is_empty() {
            self.page = Page::Picker;
            self.picker = Some(picker::Picker::open(&self.eng, &self.link));
        }
    }

    fn view(&self) -> View {
        #[cfg(debug_assertions)]
        if std::env::var_os("DEMUSE_DEMO").is_some() {
            return testing::demo(self.eng.view());
        }
        self.eng.view()
    }

    // ── Around the pages ─────────────────────────────────────────────────────

    /// The icons down the left; a pill slides to the current one.
    fn rail(&mut self, ui: &mut Ui, p: &Palette) {
        egui::Panel::left("rail").exact_size(RAIL).resizable(false).frame(egui::Frame::NONE.fill(p.sunken)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            let x = bar.center().x;
            chrome::drag_region(ui, bar, "rail-drag");
            icons::mark(ui.painter(), pos2(x, bar.top() + 25.0), 22.0, p.accent, p.sunken);
            let spots = [
                (Page::Downloads, Icon::Download, "Downloads", bar.top() + 70.0),
                (Page::Proxies, Icon::Relay, "Smart proxy", bar.top() + 114.0),
                (Page::Settings, Icon::Gear, "Settings", bar.bottom() - 30.0),
            ];
            let now = if self.page == Page::Picker { Page::Downloads } else { self.page };
            // Measured from the nearer end, so resizing the window doesn't set it sliding.
            let at = spots.iter().position(|s| s.0 == now).unwrap_or(0);
            let t = ui.ctx().animate_value_with_time(egui::Id::new("rail-pill"), at as f32, 0.18);
            let (i, f) = (t.floor() as usize, t.fract());
            let y = egui::lerp(spots[i].3..=spots[(i + 1).min(2)].3, f);
            ui.painter().rect_filled(Rect::from_center_size(pos2(x, y), vec2(38.0, 38.0)), 11, p.pill);
            for (page, icon, tip, y) in spots {
                let rect = Rect::from_center_size(pos2(x, y), vec2(38.0, 38.0));
                let r = ui.interact(rect, egui::Id::new(tip), Sense::click());
                let t = w::hover_t(ui, &r, true);
                icons::paint(ui.painter(), rect.center(), icon, if page == now { p.ink } else { mix(p.faint, p.ink, t) });
                if r.on_hover_text(tip).clicked() {
                    self.page = if page == Page::Downloads && self.picker.is_some() { Page::Picker } else { page };
                }
            }
            ui.painter().vline(bar.right() - 0.5, bar.y_range(), Stroke::new(1.0, p.line));
        });
    }

    /// The line at the bottom: where the data comes from, and the totals.
    fn footer(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        egui::Panel::bottom("footer").exact_size(34.0).frame(egui::Frame::NONE.fill(p.card)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect().shrink2(vec2(SIDE, 0.0));
            ui.painter().hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, p.line));
            let (good, text) = self.route_text(v);
            let dot = match good {
                Some(true) => p.ok,
                Some(false) => p.warn,
                None => p.faint,
            };
            let galley = ui.painter().layout_no_wrap(text, theme::mono(11.0), Color32::PLACEHOLDER);
            let rect = Rect::from_min_size(bar.min, vec2(galley.size().x + 14.0, bar.height()));
            let r = ui.interact(rect, egui::Id::new("route"), Sense::click());
            let t = w::hover_t(ui, &r, true);
            ui.painter().circle_filled(pos2(rect.left() + 3.5, rect.center().y + 0.5), 3.2, dot);
            ui.painter().galley(pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0), galley, mix(p.faint, p.ink, t));
            if r.clicked() {
                self.page = Page::Proxies;
            }
            let (done, size) = v.current().map_or((0, 0), |o| (o.done, o.size));
            if size > 0 && self.page != Page::Downloads {
                let s = if done == size { format!("{} downloaded", fmt::size(size)) } else { format!("{} of {}", fmt::size(done), fmt::size(size)) };
                ui.painter().text(pos2(bar.right(), bar.center().y), Align2::RIGHT_CENTER, s, theme::mono(11.0), p.faint);
            }
        });
    }

    // ── The downloads page ───────────────────────────────────────────────────

    fn downloads(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        header(ui, p, "Downloads", "");
        ui.horizontal(|ui| {
            let some = !self.link.trim().is_empty();
            let room = ui.available_width() - if some { 62.0 } else { 0.0 };
            let before = self.link.len();
            let r = w::field(ui, "link", &mut self.link, "Paste a MEGA file or folder link", room);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            // A whole link arriving at once was pasted: open it right away.
            let pasted = r.changed() && self.link.len() > before + 20 && !crate::mega::link::find_all(&self.link).is_empty();
            if (some && w::button(ui, "Add", Kind::Primary, true).clicked()) || enter || pasted {
                let t = self.link.clone();
                self.open_link(&t);
            }
        });
        self.figures(ui, p, v);
        self.overall(ui, p, v);
        self.files(ui, p, v);
    }

    /// Speed with its limiter, time left, and the last minute as a graph.
    fn figures(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 82.0), Sense::hover());
        let painter = ui.painter().clone();
        let base = rect.top() + 46.0;
        let cap = rect.top() + 65.0;
        let big = || theme::semibold(34.0);
        let live = |on: bool| if on { p.ink } else { p.faint };

        let (num, unit) = fmt::speed_parts(v.speed);
        let x = w::on_baseline(&painter, pos2(rect.left() - 1.0, base), &num, big(), live(v.speed >= 1024.0));
        w::on_baseline(&painter, pos2(x + 5.0, base), &unit, theme::sans(15.0), p.sub);
        w::on_baseline(&painter, pos2(rect.left(), cap), "Speed", theme::sans(12.5), p.sub);
        let at = Rect::from_min_size(pos2(rect.left() + 126.0, rect.top() + 20.0), vec2(130.0, 28.0));
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(Layout::left_to_right(Align::Center)));
        self.limiter(&mut slot, p, v);

        let (done, size) = v.current().map_or((0, 0), |o| (o.done, o.size));
        let average = typical(v);
        let mut x = rect.left() + 274.0;
        if done < size && average > 2048.0 && !v.settings.paused {
            for (i, word) in fmt::time(((size - done) as f64 / average) as u64).split(' ').enumerate() {
                let number = word.starts_with(|c: char| c.is_ascii_digit());
                x += if i == 0 { 0.0 } else if number { 7.0 } else { 4.0 };
                x = w::on_baseline(&painter, pos2(x, base), word, if number { big() } else { theme::sans(15.0) }, if number { p.ink } else { p.sub });
            }
        } else {
            x = w::on_baseline(&painter, pos2(x, base), "–", big(), p.faint);
        }
        w::on_baseline(&painter, pos2(rect.left() + 274.0, cap), "Time left", theme::sans(12.5), p.sub);

        let graph = Rect::from_min_max(pos2((x + 24.0).max(rect.left() + 420.0), rect.top() + 16.0), pos2(rect.right(), cap + 2.0));
        if graph.width() > 60.0 {
            sparkline(ui, p, graph, &v.history);
        }
    }

    /// How far the current download is, and what comes after it. Every link
    /// starts this from nothing.
    fn overall(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let Some(op) = v.current().filter(|o| o.size > 0) else { return };
        let (done, size, files) = (op.done, op.size, op.left);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        let y = rect.top() + 8.0;
        let part = done as f64 / size as f64;
        let percent = percent(done, size);
        let name = ui.painter().text(pos2(rect.left(), y), Align2::LEFT_CENTER, percent, theme::semibold(13.0), p.ink);
        let small = || theme::mono(11.0);
        ui.painter().text(pos2(name.right() + 9.0, y), Align2::LEFT_CENTER, format!("{} of {}", fmt::size(done), fmt::size(size)), small(), p.sub);
        let left = match files {
            0 if op.failed > 0 => format!("{} failed", op.failed),
            0 => "Finished".into(),
            1 => format!("{} left · 1 file", fmt::size(size - done)),
            _ => format!("{} left · {files} files", fmt::size(size - done)),
        };
        let mut right = rect.right();
        if files > 0 || v.power.is_some() {
            self.after(ui, v, pos2(right - 9.0, y));
            right -= 25.0;
        }
        let more = v.ops.iter().filter(|o| o.left > 0 && o.id != op.id).count();
        let left = match more {
            0 => left,
            1 => format!("{left}, then 1 more download"),
            _ => format!("{left}, then {more} more downloads"),
        } + match v.power {
            Some(Power::Sleep) => ", then sleep",
            Some(Power::ShutDown) => ", then shut down",
            None => "",
        };
        ui.painter().text(pos2(right, y), Align2::RIGHT_CENTER, left, small(), p.sub);
        let bar = Rect::from_min_max(pos2(rect.left(), rect.top() + 19.0), pos2(rect.right(), rect.top() + 25.0));
        ui.painter().rect_filled(bar, 3, p.track);
        let part = ui.ctx().animate_value_with_time(egui::Id::new(("overall", op.id)), part as f32, 0.25);
        if part > 0.0 {
            let end = bar.left() + (bar.width() * part.min(1.0)).max(bar.height());
            ui.painter().rect_filled(bar.with_max_x(end), 3, if v.settings.paused { p.faint } else { p.accent });
        }
    }

    /// The button for what to do once everything has finished.
    fn after(&mut self, ui: &mut Ui, v: &View, at: egui::Pos2) {
        let spot = Rect::from_center_size(at, vec2(22.0, 22.0));
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("after").max_rect(spot));
        let r = icons::toggle(&mut slot, Icon::Power, "When everything has finished", v.power.is_some());
        w::menu(&r, 200.0, false, |ui| {
            for (to, name) in [(None, "Do nothing"), (Some(Power::Sleep), "Sleep"), (Some(Power::ShutDown), "Shut down")] {
                if w::menu_item(ui, name, if v.power == to { Mark::Tick } else { Mark::None }) {
                    self.eng.set_power(to);
                }
            }
            w::menu_line(ui);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            ui.painter().text(pos2(rect.left() + 9.0, rect.center().y - 1.0), Align2::LEFT_CENTER, "Only once, when all is finished", theme::sans(11.5), w::pal(ui).sub);
        });
    }

    /// One button with the current limit; the choices are in its menu.
    fn limiter(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let now = v.settings.limit;
        let on = now > 0;
        let label = if on { format!("Max {}", limit_name(now)) } else { "No limit".into() };
        let galley = ui.painter().layout_no_wrap(label, theme::medium(12.5), Color32::PLACEHOLDER);
        let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 34.0, 28.0), Sense::click());
        let t = w::hover_t(ui, &resp, true);
        ui.painter().rect_filled(rect, 8, mix(p.sunken, p.pill, t));
        ui.painter().galley(pos2(rect.left() + 11.0, rect.center().y - galley.size().y / 2.0), galley, if on { p.accent } else { p.ink });
        let c = pos2(rect.right() - 13.0, rect.center().y + 0.5);
        ui.painter().add(egui::Shape::line(vec![c + vec2(-3.5, -1.8), c + vec2(0.0, 1.8), c + vec2(3.5, -1.8)], Stroke::new(1.4, p.sub)));

        let open = w::menu(&resp, 146.0, true, |ui| {
            for n in PRESETS {
                let name = if n == 0 { "No limit".into() } else { limit_name(n) };
                if w::menu_item(ui, &name, if n == now { Mark::Tick } else { Mark::None }) {
                    self.custom = None;
                    self.eng.set(|s| s.limit = n);
                    ui.close();
                }
            }
            w::menu_line(ui);
            self.custom_limit(ui, p, v);
        });
        if !open {
            self.custom = None;
        }
    }

    /// The menu's last line: your own number, used on Enter or on leaving it.
    fn custom_limit(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(9.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.label(RichText::new("Custom").size(12.5));
        let on = !PRESETS.contains(&v.settings.limit);
        let mut text = self.custom.clone().unwrap_or_else(|| (v.settings.custom_limit / KB).to_string());
        let r = ui.add(
            egui::TextEdit::singleline(&mut text)
                .id(egui::Id::new("custom-limit"))
                .frame(egui::Frame::NONE.fill(p.sunken).corner_radius(5).inner_margin(egui::Margin::symmetric(5, 3)))
                .desired_width(34.0)
                .horizontal_align(Align::Max)
                .text_color(if on { p.accent } else { p.ink })
                .font(theme::mono(12.0)),
        );
        ui.label(RichText::new("KB/s").size(12.0).color(p.sub));
        w::select_all_on_focus(&ui, &r, &text);
        if r.changed() {
            text.retain(|c| c.is_ascii_digit());
            text.truncate(6);
            self.custom = Some(text.clone());
        }
        if r.lost_focus() {
            let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
            let typed = self.custom.take().or(enter.then_some(text));
            if let Some(n) = typed.and_then(|t| t.parse::<u64>().ok()).filter(|n| *n > 0 && !esc) {
                self.eng.set(|s| {
                    s.custom_limit = n * KB;
                    s.limit = n * KB;
                });
            }
            if enter {
                ui.close();
            }
        }
    }

    /// The status bar's wording, and whether things are fine (`None`: idle).
    fn route_text(&self, v: &View) -> (Option<bool>, String) {
        use crate::engine::pool::State;
        let good = v.proxies.iter().filter(|x| x.state == State::Good).count();
        let resets = |r: Option<u64>| r.filter(|s| *s > 0).map(|s| format!(" · your MEGA limit resets in {}", fmt::time(s))).unwrap_or_default();
        match v.route {
            RouteView::Offline => (Some(false), "No internet connection, retrying".into()),
            RouteView::Idle if v.settings.paused => (None, "Paused".into()),
            RouteView::Idle => (None, "Idle".into()),
            RouteView::Direct => (Some(true), "Your connection".into()),
            RouteView::Both => (Some(true), format!("Your connection and {good} {}", if good == 1 { "proxy" } else { "proxies" })),
            RouteView::Limited { resets_in } => (Some(false), format!("MEGA limit reached, proxies are off{}", resets(resets_in))),
            RouteView::Proxies { resets_in } if good > 0 => {
                (Some(true), format!("{good} {}{}", if good == 1 { "proxy" } else { "proxies" }, resets(resets_in)))
            }
            RouteView::Proxies { resets_in } => (Some(false), format!("Looking for proxies{}", resets(resets_in))),
        }
    }

    fn poll_folder(&mut self) {
        let Some((for_picker, rx)) = &self.folder_choice else { return };
        match rx.try_recv() {
            Ok(choice) => {
                if let Some(dir) = choice {
                    if let (true, Some(pk)) = (*for_picker, &mut self.picker) {
                        pk.set_dest(&dir);
                    }
                    self.eng.set(|s| s.dest = dir);
                }
                self.folder_choice = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.folder_choice = None,
            Err(_) => {}
        }
    }

    /// Opens the system's folder dialog without freezing the window.
    fn choose_folder(&mut self, ctx: &egui::Context, start: &std::path::Path, for_picker: bool) {
        if self.folder_choice.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (start, ctx) = (start.to_path_buf(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(rfd::FileDialog::new().set_directory(start).set_title("Download to").pick_folder());
            ctx.request_repaint();
        });
        self.folder_choice = Some((for_picker, rx));
    }
}

/// "512 KB/s", "1 MB/s", "1.5 MB/s": without needless decimals.
fn limit_name(n: u64) -> String {
    match n / KB {
        k if k >= 1024 && k % 1024 == 0 => format!("{} MB/s", k / 1024),
        k if k >= 1024 && k % 512 == 0 => format!("{:.1} MB/s", k as f64 / 1024.0),
        k => format!("{k} KB/s"),
    }
}

fn sparkline(ui: &Ui, p: &Palette, rect: Rect, history: &[f32]) {
    let painter = ui.painter();
    for i in 0..4 {
        let y = egui::lerp(rect.y_range(), i as f32 / 3.0);
        painter.hline(rect.x_range(), y, Stroke::new(1.0, p.line));
    }
    let top = history.iter().copied().fold(64.0 * 1024.0, f32::max) * 1.08;
    let step = rect.width() / 119.0;
    let x0 = rect.right() - step * history.len().saturating_sub(1) as f32;
    let pts: Vec<_> = history.iter().enumerate().map(|(i, s)| pos2(x0 + i as f32 * step, rect.bottom() - s / top * rect.height())).collect();
    let tint = p.accent.gamma_multiply(0.13);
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
        painter.add(egui::Shape::line(pts, Stroke::new(1.8, p.accent)));
    }
}

/// A page's first line: its name, a note in small type, the window buttons.
fn header(ui: &mut Ui, p: &Palette, title: &str, note: &str) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    let bar = Rect::from_min_max(pos2(row.left() - SIDE, row.top()), pos2(row.right() + 9.0, row.top() + 48.0));
    chrome::drag_region(ui, bar, "titlebar");
    let end = chrome::window_buttons(ui, p, bar);
    let y = row.top() + 24.0;
    let note = ui.painter().text(pos2(end - 12.0, y), Align2::RIGHT_CENTER, note, theme::mono(11.0), p.faint);
    let mut job = egui::text::LayoutJob::simple_singleline(title.into(), theme::semibold(15.0), p.ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width((note.left() - 16.0 - row.left()).max(40.0));
    let g = ui.painter().layout_job(job);
    ui.painter().galley(pos2(row.left(), y - g.size().y / 2.0), g, p.ink);
}

impl App {
    #[cfg(debug_assertions)]
    fn scripted(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.script.as_mut().is_some_and(|s| s.step(ctx, raw)) {
            self.leave(ctx, tray::Next::Quit);
        }
    }

    fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let v = self.view();
        let choice = ThemeChoice::from_key(&v.settings.theme);
        let p = theme::palette(&v.settings.skin, choice.is_dark(&ctx));
        if self.applied != Some(p) {
            theme::apply(&ctx, &p);
            w::set_pal(&ctx, p);
            self.applied = Some(p);
            ui.set_style(ctx.global_style());
        }
        self.poll_inbox(&ctx);
        // A link pasted anywhere counts, not just into the box.
        if self.picker.is_none() && ctx.memory(|m| m.focused()).is_none() {
            let pasted = ctx.input(|i| i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None }));
            if let Some(t) = pasted.filter(|t| !crate::mega::link::find_all(t).is_empty()) {
                self.open_link(&t);
            }
        }
        self.poll_folder();

        self.rail(ui, &p);
        self.footer(ui, &p, &v);
        let page = egui::Frame::NONE.fill(p.card).inner_margin(egui::Margin { left: SIDE as i8, right: SIDE as i8, top: 0, bottom: 0 });
        egui::CentralPanel::default().frame(page).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match self.page {
                Page::Downloads => self.downloads(ui, &p, &v),
                Page::Picker => self.pick(ui, &p),
                Page::Proxies => self.proxies(ui, &p, &v),
                Page::Settings => self.settings(ui, &p, &v),
            }
        });
        self.questions(&ctx, &p, &v);
        chrome::window_edges(&ctx, &p);

        let busy = v.route != RouteView::Idle || v.finder.running || self.picker.is_some() || v.rows.iter().any(|r| r.status == Status::Checking);
        ctx.request_repaint_after(Duration::from_millis(if busy { 250 } else { 1000 }));
    }
}

/// The speed lately, for steady estimates.
fn typical(v: &View) -> f64 {
    average(&v.history[v.history.len().saturating_sub(60)..])
}

/// Rounded down, so it only says 100% when that's true.
fn percent(done: u64, size: u64) -> String {
    if done >= size { "100%".into() } else { format!("{:.1}%", (done as f64 / size as f64 * 1000.0).floor() / 10.0) }
}
