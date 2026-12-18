//! The window. It holds no download state of its own: every frame draws a
//! fresh [`View`] from the engine, and clicks call the engine back.

mod chrome;
mod list;
mod panels;
mod picker;
#[cfg(debug_assertions)]
mod testing;

use crate::engine::store::Status;
use crate::engine::{totals, Engine, RouteView, View};
use crate::ui::icons::{self, Icon};
use crate::ui::theme::{self, Palette, Skin, ThemeChoice};
use crate::ui::widgets::{self as w, Btn, Kind};
use crate::{fmt, single};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, Ui};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

const KB: u64 = 1024;
const PRESETS: [(u64, &str); 5] = [(0, "Off"), (256 * KB, "256 KB/s"), (512 * KB, "512 KB/s"), (1024 * KB, "1 MB/s"), (2048 * KB, "2 MB/s")];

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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    None,
    Proxies,
    Settings,
}

pub struct App {
    eng: Arc<Engine>,
    applied: Option<Palette>,
    link: String,
    picker: Option<picker::Picker>,
    filter: Filter,
    panel: Panel,
    /// The custom limit while it's being typed.
    custom: Option<String>,
    /// A file waiting for "delete what's downloaded?".
    removing: Option<(u64, String, u64)>,
    folder_choice: Option<(bool, Receiver<Option<std::path::PathBuf>>)>,
    inbox: Receiver<String>,
    #[cfg(debug_assertions)]
    script: Option<testing::Script>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext, eng: Arc<Engine>, link: Option<String>, inbox: single::Inbox) -> App {
        theme::install_fonts(&cc.egui_ctx);
        let mut app = App {
            eng,
            applied: None,
            link: String::new(),
            picker: None,
            filter: Filter::All,
            panel: Panel::None,
            custom: None,
            removing: None,
            folder_choice: None,
            inbox: inbox.listen(cc.egui_ctx.clone()),
            #[cfg(debug_assertions)]
            script: testing::Script::from_env(),
        };
        if let Some(l) = link {
            app.open_link(&l);
        }
        app
    }

    fn open_link(&mut self, text: &str) {
        self.link = text.trim().to_string();
        if !self.link.is_empty() {
            self.panel = Panel::None;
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

    // ── Top: link and window buttons ─────────────────────────────────────────

    fn top(&mut self, ui: &mut Ui, p: &Palette) {
        egui::Panel::top("top").exact_size(38.0).frame(egui::Frame::NONE.fill(p.tray())).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            chrome::drag_region(ui, bar);
            let right = chrome::window_buttons(ui, p, bar);
            icons::mark(ui.painter(), pos2(bar.left() + 20.0, bar.center().y), 15.0, p.accent, p.on_accent);
            ui.painter().text(pos2(bar.left() + 34.0, bar.center().y), Align2::LEFT_CENTER, "Demuse", FontId::new(15.0, theme::serif()), p.ink);
            let room = Rect::from_min_max(pos2(bar.left() + 98.0, bar.top()), pos2(right - 4.0, bar.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(room).layout(Layout::right_to_left(Align::Center)), |ui| {
                if icons::button(ui, Icon::Gear, "Settings").clicked() {
                    self.panel = if self.panel == Panel::Settings { Panel::None } else { Panel::Settings };
                }
                let add = w::primary_button(ui, "Add", !self.link.trim().is_empty()).clicked();
                let before = self.link.len();
                let room = Rect::from_center_size(ui.available_rect_before_wrap().center(), vec2(ui.available_width(), 26.0));
                let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(Layout::left_to_right(Align::Center)));
                let r = w::field(&mut slot, &mut self.link, "Paste a MEGA link", false, room.width() - 18.0);
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                // A whole link arriving at once was pasted: open it right away.
                let pasted = r.changed() && self.link.len() > before + 20 && !crate::mega::link::find_all(&self.link).is_empty();
                if add || enter || pasted {
                    let t = self.link.clone();
                    self.open_link(&t);
                }
            });
            ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, p.hairline));
        });
    }

    // ── Speed, limiter, pause ────────────────────────────────────────────────

    fn speed_bar(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        egui::Panel::top("speed").exact_size(46.0).frame(egui::Frame::NONE.fill(p.background)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            let mid = bar.center().y;
            let (num, unit) = fmt::speed_parts(v.speed);
            let painter = ui.painter().clone();
            let live = v.speed >= 1024.0;
            let r = painter.text(pos2(bar.left() + 14.0, mid + 16.0), Align2::LEFT_BOTTOM, num, FontId::new(25.0, theme::medium()), if live { p.accent } else { p.muted });
            painter.text(pos2(r.right() + 5.0, mid + 10.5), Align2::LEFT_BOTTOM, unit, FontId::new(12.0, theme::medium()), p.muted);

            let all_paused = v.settings.paused;
            let work = v.rows.iter().any(|r| !matches!(r.status, Status::Done | Status::Failed));
            let room = Rect::from_min_max(pos2(bar.left() + 128.0, bar.top()), pos2(bar.right() - 10.0, bar.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(room).layout(Layout::right_to_left(Align::Center)), |ui| {
                let label = if all_paused { "Resume all" } else { "Pause all" };
                let kind = if all_paused { Kind::Primary } else { Kind::Outlined };
                if w::button(ui, RichText::new(label).family(theme::medium()), Btn::new(kind).enabled(work || all_paused).min(76.0, 26.0)).clicked() {
                    self.eng.pause_all(!all_paused);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    // The graph gives way first when the window is narrow.
                    let graph = (ui.available_width() - 432.0).min(150.0);
                    if graph > 40.0 {
                        let (rect, _) = ui.allocate_exact_size(vec2(graph, 26.0), Sense::hover());
                        sparkline(ui, p, rect, &v.history);
                        ui.add_space(8.0);
                    }
                    self.limiter(ui, p, v);
                });
            });
            ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, p.hairline));
        });
    }

    fn limiter(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.label(RichText::new("Limit").small().color(p.muted));
        ui.add_space(2.0);
        let now = v.settings.limit;
        let preset = PRESETS.iter().any(|(n, _)| *n == now);
        for (n, label) in PRESETS {
            let kind = if n == now { Kind::Selected } else { Kind::Quiet };
            if w::button(ui, RichText::new(label).size(12.0), Btn::new(kind).min(0.0, 24.0)).clicked() {
                self.custom = None;
                self.eng.set(|s| s.limit = n);
            }
        }
        // The custom preset: click to use it, type to change it.
        let on = !preset;
        let frame = egui::Frame::NONE
            .fill(if on { p.accent_wash() } else { p.surface })
            .stroke(Stroke::new(1.0, if on { p.accent } else { p.hairline }))
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(6, 2));
        let at = ui.available_rect_before_wrap();
        let slot = Rect::from_min_size(pos2(at.left() + 3.0, at.center().y - 12.0), vec2(82.0, 24.0));
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(slot).layout(Layout::left_to_right(Align::Center)));
        let r = frame
            .show(&mut slot, |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let mut text = self.custom.clone().unwrap_or_else(|| (v.settings.custom_limit / KB).to_string());
                let color = if on { p.accent } else { p.ink };
                let r = ui.add(
                    egui::TextEdit::singleline(&mut text)
                        .id(egui::Id::new("custom-limit"))
                        .frame(egui::Frame::NONE)
                        .desired_width(34.0)
                        .horizontal_align(Align::Max)
                        .text_color(color)
                        .font(FontId::new(12.0, egui::FontFamily::Proportional)),
                );
                ui.label(RichText::new("KB/s").size(12.0).color(if on { p.accent } else { p.muted }));
                w::select_all_on_focus(ui, &r, &text);
                if r.gained_focus() {
                    // Clicking it already turns it on, at the number shown.
                    self.eng.set(|s| s.limit = s.custom_limit);
                }
                if r.changed() {
                    text.retain(|c| c.is_ascii_digit());
                    text.truncate(6);
                    self.custom = Some(text.clone());
                }
                if r.lost_focus() {
                    if let Some(n) = self.custom.take().and_then(|t| t.parse::<u64>().ok()).filter(|n| *n > 0) {
                        self.eng.set(|s| {
                            s.custom_limit = n * KB;
                            s.limit = n * KB;
                        });
                    }
                }
                r
            })
            .inner;
        r.on_hover_text("Your own limit: type a number and press Enter");
    }

    // ── Bottom: where the data comes from, and the totals ────────────────────

    fn status_bar(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        egui::Panel::bottom("status").exact_size(27.0).frame(egui::Frame::NONE.fill(p.tray())).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            ui.painter().hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, p.hairline));
            let (good, text) = self.route_text(v);
            let font = FontId::new(11.5, egui::FontFamily::Proportional);
            let galley = ui.painter().layout_no_wrap(text, font.clone(), p.ink);
            let rect = Rect::from_min_size(bar.min + vec2(4.0, 3.0), vec2(galley.size().x + 28.0, 21.0));
            let r = ui.interact(rect, egui::Id::new("route"), Sense::click());
            let t = w::hover_t(ui, &r, true);
            ui.painter().rect_filled(rect, 4, p.hover().gamma_multiply(t));
            let dot = match good {
                Some(true) => if p.dark { Color32::from_rgb(0x7C, 0xC0, 0x7A) } else { Color32::from_rgb(0x3E, 0x8E, 0x41) },
                Some(false) => ui.visuals().warn_fg_color,
                None => p.muted,
            };
            ui.painter().circle_filled(pos2(rect.left() + 10.0, rect.center().y), 3.5, dot);
            ui.painter().galley(pos2(rect.left() + 19.0, rect.center().y - galley.size().y / 2.0), galley, p.ink);
            if r.on_hover_text("Connection and proxies").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.panel = if self.panel == Panel::Proxies { Panel::None } else { Panel::Proxies };
            }

            let (done, size, _) = totals(&v.rows);
            if size > 0 {
                let mut s = if done == size { format!("{} downloaded", fmt::size(size)) } else { format!("{} of {}", fmt::size(done), fmt::size(size)) };
                let average = average(&v.history);
                if done < size && average > 2048.0 && !v.settings.paused {
                    s += &format!("  ·  {} left", fmt::time(((size - done) as f64 / average) as u64));
                }
                ui.painter().text(pos2(bar.right() - 12.0, bar.center().y), Align2::RIGHT_CENTER, s, font, p.muted);
            }
        });
    }

    /// The status bar's wording, and whether things are fine (`None`: idle).
    fn route_text(&self, v: &View) -> (Option<bool>, String) {
        use crate::engine::pool::State;
        let good = v.proxies.iter().filter(|x| x.state == State::Good).count();
        let resets = |r: Option<u64>| r.filter(|s| *s > 0).map(|s| format!("  ·  your MEGA limit resets in {}", fmt::time(s))).unwrap_or_default();
        match v.route {
            RouteView::Offline => (Some(false), "No internet connection, retrying".into()),
            RouteView::Idle if v.settings.paused => (None, "Paused".into()),
            RouteView::Idle => (None, "Idle".into()),
            RouteView::Direct => (Some(true), "Your connection".into()),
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

/// Bytes per second over the last half minute or so, for steady estimates.
fn average(history: &[f32]) -> f64 {
    let recent = &history[history.len().saturating_sub(60)..];
    if recent.is_empty() { 0.0 } else { recent.iter().map(|s| *s as f64).sum::<f64>() / recent.len() as f64 }
}

fn sparkline(ui: &Ui, p: &Palette, rect: Rect, history: &[f32]) {
    let top = history.iter().copied().fold(64.0 * 1024.0, f32::max);
    let step = rect.width() / 119.0;
    let x0 = rect.right() - step * history.len().saturating_sub(1) as f32;
    let pts: Vec<_> = history.iter().enumerate().map(|(i, s)| pos2(x0 + i as f32 * step, rect.bottom() - 1.0 - s / top * (rect.height() - 3.0))).collect();
    let painter = ui.painter_at(rect);
    let mut fill = egui::Mesh::default();
    for (i, pt) in pts.iter().enumerate() {
        fill.colored_vertex(*pt, p.accent_wash());
        fill.colored_vertex(pos2(pt.x, rect.bottom()), p.accent_wash());
        if i > 0 {
            let n = i as u32 * 2;
            fill.add_triangle(n - 2, n - 1, n);
            fill.add_triangle(n - 1, n, n + 1);
        }
    }
    painter.add(fill);
    painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.hairline));
    painter.add(egui::Shape::line(pts, Stroke::new(1.3, p.accent)));
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, _raw: &mut egui::RawInput) {
        #[cfg(debug_assertions)]
        if let Some(s) = &mut self.script {
            s.step(_ctx, _raw);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let v = self.view();
        let choice = ThemeChoice::from_key(&v.settings.theme);
        let p = theme::palette(Skin::from_key(&v.settings.skin), choice.is_dark(&ctx));
        if self.applied != Some(p) {
            theme::apply(&ctx, &p);
            w::set_pal(&ctx, p);
            self.applied = Some(p);
            ui.set_style(ctx.global_style());
        }
        while let Ok(text) = self.inbox.try_recv() {
            if !text.trim().is_empty() {
                self.open_link(&text);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // A link pasted anywhere counts, not just into the box.
        if self.picker.is_none() && ctx.memory(|m| m.focused()).is_none() {
            let pasted = ctx.input(|i| i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None }));
            if let Some(t) = pasted.filter(|t| !crate::mega::link::find_all(t).is_empty()) {
                self.open_link(&t);
            }
        }
        self.poll_folder();

        self.top(ui, &p);
        self.speed_bar(ui, &p, &v);
        self.status_bar(ui, &p, &v);
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(p.background)).show(ui, |ui| self.files(ui, &p, &v));
        self.dialogs(&ctx, &p, &v);
        chrome::window_edges(&ctx, &p);

        let busy = v.route != RouteView::Idle || v.finder.running || self.picker.is_some() || v.rows.iter().any(|r| r.status == Status::Checking);
        ctx.request_repaint_after(Duration::from_millis(if busy { 250 } else { 1000 }));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.eng.shutdown();
    }
}
