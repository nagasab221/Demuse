//! The window. It holds no download state of its own: every frame draws a
//! fresh [`View`] from the engine, and clicks call the engine back.

mod cards;
mod chrome;
mod dpicker;
mod list;
mod panels;
mod picker;
mod relink;
#[cfg(debug_assertions)]
mod testing;
mod thumbs;
mod torrents;
mod tpicker;
pub mod tray;
mod vpicker;

use crate::engine::store::Status;
use crate::engine::{average, Engine, OpRow, RouteView, View};
use crate::power::Power;
use crate::ui::icons::{self, Icon};
use crate::ui::theme::{self, mix, Palette, ThemeChoice};
use crate::ui::widgets::{self as w, Kind, Mark};
use crate::fmt;
use crate::torrent::Torrents;
use crate::unpack::{self, Unpacker};
use crate::video::{self, Videos};
use crate::web::Files;
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Rect, RichText, Sense, Stroke, Ui};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KB: u64 = 1024;
/// The rail's width, and the margin beside every page.
const RAIL: f32 = 68.0;
const SIDE: f32 = 20.0;
const INSTALL: &str = "sudo pacman -S --needed yt-dlp ffmpeg deno python-curl_cffi";
const PRESETS: [u64; 5] = [0, 256 * KB, 512 * KB, 1024 * KB, 2048 * KB];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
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
    /// Ordinary downloads, or while `App::dpicker` is there, choosing from a
    /// link.
    Downloads,
    /// The same for torrents, with `App::tpicker`.
    Torrents,
    /// The same for videos, with `App::vpicker`.
    Videos,
    /// The same for MEGA, with `App::picker`.
    Mega,
    Proxies,
    Settings,
}

/// The lists of downloads.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Side {
    Files = 0,
    Videos = 1,
    Mega = 2,
    Torrents = 3,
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
    side: Side,
    /// They're begun anew instead.
    anew: bool,
    /// Whether what's on the disk goes too, where that's a choice.
    files: Option<bool>,
}

/// What a folder is being chosen for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Folder {
    File,
    FilePicker,
    Mega,
    MegaPicker,
    Video,
    VideoPicker,
    Torrent,
    TorrentPicker,
    /// Where these torrents are to be moved.
    Move,
    Watch,
}

/// The numbers at the top of a page.
struct Figures<'a> {
    speed: f64,
    /// The speed to count on.
    average: f64,
    history: &'a [f32],
    /// Bytes to come; 0 to give no time.
    left: u64,
    /// The speed of uploads, where there are any.
    up: Option<f64>,
}

/// What the window looks after.
#[derive(Clone)]
pub struct Parts {
    pub eng: Arc<Engine>,
    pub vids: Arc<Videos>,
    pub files: Arc<Files>,
    pub torrents: Arc<Torrents>,
    pub unpacker: Arc<Unpacker>,
}

pub struct App {
    eng: Arc<Engine>,
    vids: Arc<Videos>,
    files: Arc<Files>,
    torrents: Arc<Torrents>,
    unpacker: Arc<Unpacker>,
    dpicker: Option<dpicker::DPicker>,
    tpicker: Option<tpicker::TPicker>,
    /// What each list keeps between frames, by [`Side`]; MEGA's has its own.
    cards: [cards::CardList; 4],
    /// The details under the list of torrents.
    panel: torrents::Panel,
    /// Something that's asked for in words.
    prompt: Option<torrents::Prompt>,
    /// Whether torrents open here, once that was looked up.
    default: torrents::Default,
    ask: Option<relink::Ask>,
    relink: Option<relink::Relink>,
    /// The browsers that logins can come from, once that was looked up.
    browsers: Option<Vec<crate::login::Browser>>,
    vpicker: Option<vpicker::VPicker>,
    thumbs: thumbs::Thumbs,
    /// What's not installed, and when that was looked up.
    missing: (Vec<&'static str>, Option<std::time::Instant>),
    applied: Option<Palette>,
    link: String,
    picker: Option<picker::Picker>,
    filter: Filter,
    page: Page,
    /// The custom limit while it's being typed.
    custom: Option<String>,
    removing: Option<Removal>,
    list: list::List,
    folder_choice: Option<(Folder, Receiver<Option<std::path::PathBuf>>)>,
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
    fn new(parts: Parts, link: Option<String>, inbox: Receiver<tray::Msg>, window: Arc<Mutex<Option<egui::Context>>>, tray_shown: Arc<AtomicBool>) -> App {
        let Parts { eng, vids, files, torrents, unpacker } = parts;
        let mut app = App {
            page: Page::Downloads,
            thumbs: thumbs::Thumbs::new(vids.clone(), window.clone()),
            eng,
            vids,
            files,
            torrents,
            unpacker,
            dpicker: None,
            tpicker: None,
            panel: torrents::Panel::new(),
            prompt: None,
            default: torrents::Default::look(&window),
            cards: Default::default(),
            ask: None,
            relink: None,
            browsers: None,
            vpicker: None,
            missing: (vec![], None),
            applied: None,
            link: String::new(),
            picker: None,
            filter: Filter::All,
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
            (app.page, app.picker) = (Page::Mega, Some(picker::Picker::demo(&app.eng)));
        }
        app
    }

    fn open_link(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.link.clear();
        self.ask = None;
        let mega = video::link::mega(text);
        let (torrents, rest) = tpicker::sources(text);
        let mut all = video::link::find_all(&rest);
        let word = rest.trim();
        if !torrents.is_empty() {
            let old = self.tpicker.take().map(|t| t.rest()).unwrap_or_default();
            self.tpicker = Some(tpicker::TPicker::open(&self.eng, &self.torrents, &self.files, torrents.into_iter().chain(old).collect(), self.window.clone()));
            self.go_to(Page::Torrents);
        }
        if !mega && all.is_empty() && torrents_only(word, self.tpicker.is_some()) {
            return;
        }
        if !mega && all.is_empty() {
            if ["ftp:", "sftp:"].iter().any(|s| word.contains(s)) {
                self.eng.notify("Demuse can't open FTP links. Your file manager can.".into());
                return;
            }
            // Typed by hand, most likely.
            all = video::link::find_all(&format!("https://{word}"));
            if word.contains(char::is_whitespace) || all.is_empty() {
                self.eng.notify("That isn't a link.".into());
                return;
            }
        }
        let (videos, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|l| video::link::known(l));
        // What came last is shown in the end, so MEGA's come first.
        if !others.is_empty() {
            self.dpicker = Some(dpicker::DPicker::open(&self.eng, &self.files, others, self.window.clone()));
            self.go_to(Page::Downloads);
        }
        if !videos.is_empty() {
            self.vpicker = Some(vpicker::VPicker::open(&self.eng, &self.vids, videos, self.window.clone()));
            self.go_to(Page::Videos);
        }
        if mega {
            self.picker = Some(picker::Picker::open(&self.eng, word));
            self.go_to(Page::Mega);
        }
    }

    /// Where links are waiting for a choice.
    fn picking(&self) -> [bool; 4] {
        [self.dpicker.is_some(), self.vpicker.is_some(), self.picker.is_some(), self.tpicker.is_some()]
    }

    fn go_to(&mut self, page: Page) {
        self.page = page;
        self.browsers = None;
    }

    /// The browser that logins come from, by name.
    fn browser_name(&mut self, key: &str) -> String {
        let all = self.browsers.get_or_insert_with(crate::login::browsers);
        all.iter().find(|b| b.key == key).or(all.first()).map_or("your browser".into(), |b| b.name.into())
    }

    /// The box for links, the same on every page. What's pasted decides where
    /// it leads.
    fn link_box(&mut self, ui: &mut Ui, hint: &str) {
        ui.horizontal(|ui| {
            let some = !self.link.trim().is_empty();
            let room = ui.available_width() - if some { 62.0 } else { 0.0 };
            let before = self.link.len();
            let r = w::field(ui, "link", &mut self.link, hint, room);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            // A whole link arriving at once was pasted: open it right away.
            let pasted = r.changed() && self.link.len() > before + 12 && has_link(&self.link);
            if (some && w::button(ui, "Add", Kind::Primary, true).clicked()) || enter || pasted {
                let t = self.link.clone();
                self.open_link(&t);
            }
        });
    }

    fn missing_tools(&mut self) -> Vec<&'static str> {
        if self.missing.1.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            self.missing = (self.vids.tools().missing(), Some(std::time::Instant::now()));
        }
        self.missing.0.clone()
    }

    /// The lists of ordinary downloads, of videos and of torrents.
    fn lists(&self, v: &View) -> [cards::Cards; 3] {
        let (files, videos, torrents) = (v.settings.downloads_paused, v.settings.videos_paused, v.settings.torrents_paused);
        let busy = self.unpacker.view();
        #[cfg(debug_assertions)]
        if std::env::var_os("DEMUSE_DEMO").is_some() {
            return [cards::Cards::files(testing::demo_files(), files, 60, &testing::demo_unpacking()), cards::Cards::videos(testing::demo_videos(), videos, 60), cards::Cards::torrents(testing::demo_torrents(), torrents, 60, &busy)];
        }
        let n = self.eng.limiter().telling(60);
        [cards::Cards::files(self.files.view(), files, n, &busy), cards::Cards::videos(self.vids.view(), videos, n), cards::Cards::torrents(self.torrents.view(), torrents, n, &busy)]
    }

    /// The speed lately, for steady estimates.
    fn typical(&self, v: &View) -> f64 {
        average(&v.history[v.history.len().saturating_sub(self.eng.limiter().telling(60))..])
    }

    fn view(&self) -> View {
        #[cfg(debug_assertions)]
        if std::env::var_os("DEMUSE_DEMO").is_some() {
            return testing::demo(self.eng.view());
        }
        self.eng.view()
    }

    // ── Around the pages ─────────────────────────────────────────────────────

    /// The pages down the left; a pill slides to the current one.
    fn rail(&mut self, ui: &mut Ui, p: &Palette, v: &View, lists: &[cards::Cards; 3]) {
        egui::Panel::left("rail").exact_size(RAIL).resizable(false).frame(egui::Frame::NONE.fill(p.sunken)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            let x = bar.center().x;
            chrome::drag_region(ui, bar, "rail-drag");
            icons::mark(ui.painter(), pos2(x, bar.top() + 25.0), 23.0, p.accent, Color32::WHITE);
            let spots = [
                (Page::Downloads, Icon::Download, "Downloads", bar.top() + 76.0),
                (Page::Torrents, Icon::Magnet, "Torrents", bar.top() + 127.0),
                (Page::Videos, Icon::Video, "Videos", bar.top() + 178.0),
                (Page::Mega, Icon::Mega, "MEGA", bar.top() + 229.0),
                (Page::Proxies, Icon::Relay, "Proxies", bar.top() + 280.0),
                (Page::Settings, Icon::Gear, "Settings", bar.bottom() - 34.0),
            ];
            let size = vec2(60.0, 47.0);
            // Measured from the nearer end, so resizing the window doesn't set it sliding.
            let at = spots.iter().position(|s| s.0 == self.page).unwrap_or(0);
            let t = ui.ctx().animate_value_with_time(egui::Id::new("rail-pill"), at as f32, 0.18);
            let (i, f) = (t.floor() as usize, t.fract());
            let y = egui::lerp(spots[i].3..=spots[(i + 1).min(spots.len() - 1)].3, f);
            ui.painter().rect_filled(Rect::from_center_size(pos2(x, y), size), 11, p.pill);
            for (page, icon, name, y) in spots {
                let rect = Rect::from_center_size(pos2(x, y), size);
                let r = ui.interact(rect, egui::Id::new(name), Sense::click());
                let t = w::hover_t(ui, &r, true);
                let ink = if page == self.page { p.ink } else { mix(p.faint, p.ink, t) };
                icons::paint(ui.painter(), rect.center() - vec2(0.0, 7.5), icon, ink);
                ui.painter().text(rect.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, name, theme::sans(10.5), ink);
                // Something is going on there.
                let busy = match page {
                    Page::Downloads => lists[0].active(),
                    Page::Videos => lists[1].active(),
                    Page::Torrents => lists[2].active(),
                    Page::Mega => v.rows.iter().any(|r| matches!(r.status, Status::Active | Status::Checking)),
                    _ => false,
                };
                if busy && page != self.page {
                    ui.painter().circle_filled(rect.center() + vec2(15.0, -16.0), 3.2, p.accent);
                }
                if r.clicked() {
                    self.go_to(page);
                }
            }
            ui.painter().vline(bar.right() - 0.5, bar.y_range(), Stroke::new(1.0, p.line));
        });
    }

    /// The line at the bottom: the limit for everything, where data comes from
    /// or goes to, and the totals.
    fn footer(&mut self, ui: &mut Ui, p: &Palette, v: &View, speeds: [f64; 4]) {
        egui::Panel::bottom("footer").exact_size(38.0).frame(egui::Frame::NONE.fill(p.card)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect().shrink2(vec2(SIDE, 0.0));
            ui.painter().hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, p.line));
            let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("limits").max_rect(bar).layout(Layout::left_to_right(Align::Center)));
            slot.spacing_mut().item_spacing.x = 5.0;
            self.limiter(&mut slot, p, v);
            self.snail(&mut slot, p, v);
            let left = slot.min_rect().right() + 16.0;
            let mut right = bar.right();
            if speeds.iter().filter(|s| **s > 512.0).count() > 1 {
                right = ui.painter().text(pos2(bar.right(), bar.center().y), Align2::RIGHT_CENTER, format!("{} in all", fmt::speed(speeds.iter().sum())), theme::sans(12.0), p.sub).left() - 14.0;
            }
            let bar = bar.with_min_x(left).with_max_x(right.max(left + 40.0));
            let fits = |ui: &Ui, text: String| {
                let mut job = egui::text::LayoutJob::simple_singleline(text, theme::sans(12.0), Color32::PLACEHOLDER);
                job.wrap = egui::text::TextWrapping::truncate_at_width(bar.width() - 14.0);
                ui.painter().layout_job(job)
            };
            ui.painter().vline(left - 9.0, bar.center().y - 7.0..=bar.center().y + 7.0, Stroke::new(1.0, p.line));
            if self.page == Page::Settings {
                ui.painter().text(pos2(left, bar.center().y), Align2::LEFT_CENTER, "These limits are for everything", theme::sans(12.0), p.faint);
                return;
            }
            if matches!(self.page, Page::Videos | Page::Downloads | Page::Torrents) {
                let dest = match self.page {
                    Page::Videos => &v.settings.video_dest,
                    Page::Torrents => &v.settings.torrent_dest,
                    _ => &v.settings.file_dest,
                };
                let free = crate::engine::free_space(dest).map(|n| format!(" · {} free", fmt::size(n))).unwrap_or_default();
                let g = fits(ui, format!("Saves to {}{free}", short_path(dest)));
                let rect = Rect::from_min_size(bar.min, vec2(g.size().x, bar.height()));
                let r = ui.interact(rect, egui::Id::new("folder"), Sense::click());
                let t = w::hover_t(ui, &r, true);
                ui.painter().galley(pos2(rect.left(), rect.center().y - g.size().y / 2.0), g, mix(p.faint, p.ink, t));
                if r.on_hover_text("Open the folder").clicked() {
                    list::open_path(dest);
                }
                return;
            }
            let (good, text) = self.route_text(v);
            let dot = match good {
                Some(true) => p.ok,
                Some(false) => p.warn,
                None => p.faint,
            };
            let galley = fits(ui, text);
            let rect = Rect::from_min_size(bar.min, vec2(galley.size().x + 14.0, bar.height()));
            let r = ui.interact(rect, egui::Id::new("route"), Sense::click());
            let t = w::hover_t(ui, &r, true);
            ui.painter().circle_filled(pos2(rect.left() + 3.5, rect.center().y + 0.5), 3.2, dot);
            ui.painter().galley(pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0), galley, mix(p.faint, p.ink, t));
            if r.clicked() {
                self.go_to(Page::Proxies);
            }
        });
    }

    // ── MEGA's page ─────────────────────────────────────────────────────

    fn mega(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        header(ui, p, "MEGA", "");
        self.link_box(ui, "Paste a MEGA file or folder link");
        let (done, size) = v.current().map_or((0, 0), |o| (o.done, o.size));
        self.figures(ui, p, &Figures { speed: v.speed, average: self.typical(v), history: &v.history, left: if v.settings.paused { 0 } else { size - done.min(size) }, up: None });
        self.overall(ui, p, v);
        self.files(ui, p, v);
    }

    /// Speed, time left, and the last minute as a graph.
    fn figures(&mut self, ui: &mut Ui, p: &Palette, f: &Figures) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 82.0), Sense::hover());
        let painter = ui.painter().clone();
        let base = rect.top() + 46.0;
        let cap = rect.top() + 65.0;
        let big = || theme::semibold(34.0);
        let live = |on: bool| if on { p.ink } else { p.faint };

        let (num, unit) = fmt::speed_parts(f.speed);
        let x = w::on_baseline(&painter, pos2(rect.left() - 1.0, base), &num, big(), live(f.speed >= 1024.0));
        w::on_baseline(&painter, pos2(x + 5.0, base), &unit, theme::sans(15.0), p.sub);
        w::on_baseline(&painter, pos2(rect.left(), cap), "Speed", theme::sans(12.5), p.sub);

        let mut x = rect.left() + 156.0;
        if f.left > 0 && f.average > 2048.0 {
            for (i, word) in fmt::time((f.left as f64 / f.average) as u64).split(' ').enumerate() {
                let number = word.starts_with(|c: char| c.is_ascii_digit());
                x += if i == 0 { 0.0 } else if number { 7.0 } else { 4.0 };
                x = w::on_baseline(&painter, pos2(x, base), word, if number { big() } else { theme::sans(15.0) }, if number { p.ink } else { p.sub });
            }
        } else {
            x = w::on_baseline(&painter, pos2(x, base), "–", big(), p.faint);
        }
        w::on_baseline(&painter, pos2(rect.left() + 156.0, cap), "Time left", theme::sans(12.5), p.sub);
        let mut from = (x + 24.0).max(rect.left() + 310.0);
        if let Some(up) = f.up {
            let (num, unit) = fmt::speed_parts(up);
            let at = from - 10.0;
            let x = w::on_baseline(&painter, pos2(at, base), &num, big(), live(up >= 1024.0));
            let x = w::on_baseline(&painter, pos2(x + 5.0, base), unit, theme::sans(15.0), p.sub);
            w::on_baseline(&painter, pos2(at, cap), "Upload", theme::sans(12.5), p.sub);
            from = (x + 24.0).max(at + 146.0);
        }

        let graph = Rect::from_min_max(pos2(from, rect.top() + 16.0), pos2(rect.right(), cap + 2.0));
        if graph.width() > 60.0 {
            sparkline(ui, p, graph, f.history);
        }
    }

    /// How far the current download is, and what comes after it. Every link
    /// starts this from nothing.
    fn overall(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        // Once all is done, the list says so.
        let Some(op) = v.current().filter(|o| o.size > 0 && (o.left > 0 || v.power.is_some())) else { return };
        let (done, size, files) = (op.done, op.size, op.left);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        let y = rect.top() + 8.0;
        let part = done as f64 / size as f64;
        let percent = percent(done, size);
        let name = ui.painter().text(pos2(rect.left(), y), Align2::LEFT_CENTER, percent, theme::semibold(13.0), p.ink);
        let small = || theme::sans(12.0);
        ui.painter().text(pos2(name.right() + 9.0, y), Align2::LEFT_CENTER, format!("{} of {}", fmt::size(done), fmt::size(size)), small(), p.sub);
        let left = match files {
            0 if op.failed > 0 => format!("{} failed", op.failed),
            0 => "Finished".into(),
            1 => format!("{} left · 1 file", fmt::size(size - done)),
            _ => format!("{} left · {files} files", fmt::size(size - done)),
        };
        let mut right = rect.right();
        if files > 0 || v.power.is_some() {
            let spot = Rect::from_center_size(pos2(right - 9.0, y), vec2(22.0, 22.0));
            let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("after").max_rect(spot));
            self.after(&mut slot, v);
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
    fn after(&mut self, ui: &mut Ui, v: &View) {
        let r = icons::toggle(ui, Icon::Power, "When everything has finished", v.power.is_some());
        w::menu(&r, 210.0, false, |ui| {
            for (to, name) in [(None, "Do nothing"), (Some(Power::Sleep), "Sleep"), (Some(Power::ShutDown), "Shut down")] {
                if w::menu_item(ui, name, if v.power == to { Mark::Tick } else { Mark::None }) {
                    self.eng.set_power(to);
                }
            }
            w::menu_line(ui);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            ui.painter().text(pos2(rect.left() + 9.0, rect.center().y - 1.0), Align2::LEFT_CENTER, "Once, when every list is done", theme::sans(11.5), w::pal(ui).sub);
        });
    }

    /// Everything crawls, without anything being cut off.
    fn snail(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let on = v.settings.snail;
        let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 26.0), Sense::click());
        let t = w::hover_t(ui, &resp, true);
        let k = ui.ctx().animate_bool_with_time(resp.id.with("on"), on, 0.12);
        ui.painter().rect_filled(rect, 8, mix(mix(p.sunken, p.pill, t), p.accent, k));
        icons::paint(ui.painter(), rect.center() + vec2(0.0, 0.5), Icon::Snail, mix(mix(p.sub, p.ink, t), Color32::WHITE, k));
        let tip = if on { "Snail mode is on. Click for full speed" } else { "Snail mode: everything slows down to 30 KB/s together, but stays connected" };
        if resp.on_hover_text(tip).clicked() {
            self.eng.set(|s| s.snail = !on);
        }
    }

    /// One button with the current limit; the choices are in its menu.
    fn limiter(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let now = v.settings.limit;
        let snail = v.settings.snail;
        let on = now > 0 || snail;
        let label = if snail { limit_name(crate::engine::limiter::SNAIL) } else if on { format!("Max {}", limit_name(now)) } else { "No limit".into() };
        let galley = ui.painter().layout_no_wrap(label, theme::medium(12.5), Color32::PLACEHOLDER);
        let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 34.0, 26.0), Sense::click());
        let t = w::hover_t(ui, &resp, true);
        ui.painter().rect_filled(rect, 8, mix(p.sunken, p.pill, t));
        ui.painter().galley(pos2(rect.left() + 11.0, rect.center().y - galley.size().y / 2.0), galley, if on { p.accent } else { p.ink });
        let c = pos2(rect.right() - 13.0, rect.center().y + 0.5);
        ui.painter().add(egui::Shape::line(vec![c + vec2(-3.5, 1.8), c + vec2(0.0, -1.8), c + vec2(3.5, 1.8)], Stroke::new(1.4, p.sub)));

        let open = w::menu(&resp, 146.0, true, |ui| {
            for n in PRESETS {
                let name = if n == 0 { "No limit".into() } else { limit_name(n) };
                if w::menu_item(ui, &name, if n == now && !snail { Mark::Tick } else { Mark::None }) {
                    self.custom = None;
                    self.eng.set(|s| (s.limit, s.snail) = (n, false));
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
                .font(theme::sans(12.5)),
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
                    s.snail = false;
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
        let Some((what, rx)) = &self.folder_choice else { return };
        match rx.try_recv() {
            Ok(choice) => {
                if let Some(dir) = choice {
                    match what {
                        Folder::VideoPicker => {
                            // Only this once; the usual one is in the settings.
                            if let Some(pk) = &mut self.vpicker {
                                pk.set_dest(&dir, &self.vids);
                            }
                        }
                        Folder::FilePicker => {
                            if let Some(pk) = &mut self.dpicker {
                                pk.set_dest(&dir);
                            }
                        }
                        Folder::TorrentPicker => {
                            if let Some(pk) = &mut self.tpicker {
                                pk.set_dest(&dir);
                            }
                        }
                        Folder::Move => self.torrents.move_to(&self.panel.moving, &dir),
                        Folder::Watch => self.eng.set(|s| s.watch_folder = Some(dir)),
                        Folder::Torrent => self.eng.set(|s| s.torrent_dest = dir),
                        Folder::File => self.eng.set(|s| s.file_dest = dir),
                        Folder::Video => self.eng.set(|s| s.video_dest = dir),
                        Folder::Mega | Folder::MegaPicker => {
                            if let (Folder::MegaPicker, Some(pk)) = (what, &mut self.picker) {
                                pk.set_dest(&dir);
                            }
                            self.eng.set(|s| s.dest = dir);
                        }
                    }
                }
                self.folder_choice = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.folder_choice = None,
            Err(_) => {}
        }
    }

    /// Opens the system's folder dialog without freezing the window.
    fn choose_folder(&mut self, ctx: &egui::Context, start: &std::path::Path, what: Folder) {
        if self.folder_choice.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (start, ctx) = (start.to_path_buf(), ctx.clone());
        let title = match what {
            Folder::Move => "Move to",
            Folder::Watch => "Folder to watch for torrent files",
            _ => "Download to",
        };
        std::thread::spawn(move || {
            let _ = tx.send(rfd::FileDialog::new().set_directory(start).set_title(title).pick_folder());
            ctx.request_repaint();
        });
        self.folder_choice = Some((what, rx));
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
    let note = ui.painter().text(pos2(end - 12.0, y), Align2::RIGHT_CENTER, note, theme::sans(12.0), p.faint);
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
        let choosing = self.page == Page::Mega && self.picker.is_some();
        if !choosing && !self.asking() && ctx.memory(|m| m.focused()).is_none() {
            let pasted = ctx.input(|i| i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None }));
            if let Some(t) = pasted.filter(|t| has_link(t)) {
                self.open_link(&t);
            }
        }
        // Files dropped onto the window, where the system passes them on.
        let dropped: Vec<String> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.as_ref()).map(|p| p.display().to_string()).collect());
        if !dropped.is_empty() && !self.asking() {
            self.open_link(&dropped.join("\n"));
        }
        self.poll_folder();
        self.poll_torrent_files();

        let lists = self.lists(&v);
        let picking = self.picking();
        self.rail(ui, &p, &v, &lists);
        self.footer(ui, &p, &v, [lists[0].speed(), lists[1].speed(), lists[2].speed(), v.speed]);
        let page = egui::Frame::NONE.fill(p.card).inner_margin(egui::Margin { left: SIDE as i8, right: SIDE as i8, top: 0, bottom: 0 });
        egui::CentralPanel::default().frame(page).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match self.page {
                Page::Downloads if self.dpicker.is_some() => self.pick_download(ui, &p),
                Page::Downloads => self.cards(ui, &p, &v, &lists[0]),
                Page::Torrents if self.tpicker.is_some() => self.pick_torrent(ui, &p),
                Page::Torrents => self.cards(ui, &p, &v, &lists[2]),
                Page::Videos if self.vpicker.is_some() => self.pick_video(ui, &p),
                Page::Videos => self.cards(ui, &p, &v, &lists[1]),
                Page::Mega if self.picker.is_some() => self.pick(ui, &p),
                Page::Mega => self.mega(ui, &p, &v),
                Page::Proxies => self.proxies(ui, &p, &v),
                Page::Settings => self.settings(ui, &p, &v),
            }
        });
        self.questions(&ctx, &p, &v, &lists);
        self.continue_question(&ctx, &p);
        self.relink_question(&ctx, &p);
        self.prompt_question(&ctx, &p);
        self.default_question(&ctx, &p, &v);
        // Links of several kinds came together: on to the next page of them.
        let now = self.picking();
        if (0..4).any(|i| picking[i] && !now[i]) {
            if let Some(i) = (0..4).find(|i| now[*i]) {
                self.go_to([Page::Downloads, Page::Videos, Page::Mega, Page::Torrents][i]);
            }
        }
        chrome::window_edges(&ctx, &p);

        let busy = v.route != RouteView::Idle || v.finder.running || now.contains(&true) || lists.iter().any(|b| b.coming()) || v.rows.iter().any(|r| r.status == Status::Checking);
        ctx.request_repaint_after(Duration::from_millis(if busy { 250 } else { 1000 }));
    }
}

/// Whether there's a link in this that can be opened.
fn has_link(text: &str) -> bool {
    !crate::mega::link::find_all(text).is_empty() || !video::link::find_all(text).is_empty() || !tpicker::sources(text).0.is_empty()
}

/// Whether nothing else than torrents was given.
fn torrents_only(rest: &str, torrents: bool) -> bool {
    torrents && rest.is_empty()
}

/// A path as people write it, with ~ for home.
fn short_path(p: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    match home.and_then(|h| p.strip_prefix(h).ok().map(|r| r.display().to_string())) {
        Some(r) if r.is_empty() => "~".into(),
        Some(r) => format!("~/{r}"),
        None => p.display().to_string(),
    }
}

/// Rounded down, so it only says 100% when that's true.
fn percent(done: u64, size: u64) -> String {
    if done >= size { "100%".into() } else { format!("{:.1}%", (done as f64 / size as f64 * 1000.0).floor() / 10.0) }
}
