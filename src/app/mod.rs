//! The window. It holds no download state of its own: every frame draws a
//! fresh [`View`] from the engine, and clicks call the engine back.

mod cards;
mod chrome;
mod convert;
mod dpicker;
mod hub;
mod list;
mod pane;
mod panels;
mod picker;
mod relink;
mod renew;
#[cfg(debug_assertions)]
mod testing;
mod thumbs;
mod torrents;
mod tpicker;
pub mod tray;
mod upkeep;
mod vpicker;

use crate::engine::store::{ProxyMode, Status};
use crate::engine::{average, Engine, OpRow, RouteView, View};
use crate::power::Power;
use crate::sys;
use crate::ui::icons::{self, Icon};
use crate::ui::theme::{self, mix, Palette, ThemeChoice};
use crate::ui::widgets::{self as w, Kind, Mark};
use crate::fmt;
use crate::torrent::Torrents;
use crate::convert::Converter;
use crate::unpack::Unpacker;
use crate::video::{self, Videos};
use crate::web::Files;
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Rect, RichText, Sense, Stroke, Ui};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KB: u64 = 1024;
/// The margins of a dialog.
const EDGE: f32 = 16.0;
/// A dialog's height when it's up to what's in it.
const FITS: f32 = 0.0;
/// How large everything can be, in percent.
const SIZES: [u32; 8] = [80, 90, 100, 110, 125, 150, 175, 200];

/// The smallest window that everything fits into.
const LEAST: egui::Vec2 = vec2(700.0, 400.0);

const PRESETS: [u64; 5] = [0, 256 * KB, 512 * KB, 1024 * KB, 2048 * KB];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    List,
    Settings,
}

/// What the tools menu opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Convert,
    Models,
    Proxies,
    After,
    /// Not in the menu: a new version has a button of its own.
    Update,
}

/// The kinds of downloads. They're all on one list, but looked after apart.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Side {
    #[default]
    Files = 0,
    Videos = 1,
    Mega = 2,
    Torrents = 3,
}

impl Side {
    const ALL: [Side; 4] = [Side::Files, Side::Videos, Side::Mega, Side::Torrents];
}

/// Downloads waiting for a yes before they're removed.
#[derive(Clone)]
struct Removal {
    gone: Vec<(Side, Vec<u64>)>,
    question: &'static str,
    name: String,
    /// Unfinished data that would be deleted, and finished files that stay.
    lost: u64,
    kept: usize,
    /// They're begun anew instead.
    anew: bool,
    /// Whether what's on the disk goes too, where that's a choice.
    files: Option<bool>,
    /// What's to be moved to the trash instead.
    trash: Vec<upkeep::Rubbish>,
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
    Models,
    /// Where these torrents are to be moved.
    Move,
    Watch,
}

/// What the window looks after.
#[derive(Clone)]
pub struct Parts {
    pub eng: Arc<Engine>,
    pub vids: Arc<Videos>,
    pub files: Arc<Files>,
    pub torrents: Arc<Torrents>,
    pub unpacker: Arc<Unpacker>,
    pub converter: Arc<Converter>,
}

impl Parts {
    fn keeper(&self, side: Side) -> &dyn cards::Keeper {
        match side {
            Side::Videos => &self.vids,
            Side::Torrents => &self.torrents,
            Side::Files => &self.files,
            Side::Mega => &self.eng,
        }
    }
}

pub struct App {
    eng: Arc<Engine>,
    vids: Arc<Videos>,
    files: Arc<Files>,
    torrents: Arc<Torrents>,
    unpacker: Arc<Unpacker>,
    converter: Arc<Converter>,
    /// Files being chosen for it.
    media: Option<Receiver<Option<Vec<std::path::PathBuf>>>>,
    hub: Option<hub::Hub>,
    dpicker: Option<dpicker::DPicker>,
    tpicker: Option<tpicker::TPicker>,
    /// The details below the list.
    pane: pane::Pane,
    /// What's special about those of torrents.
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
    /// The scale that the window's smallest size was set for.
    sized: f32,
    picker: Option<picker::Picker>,
    page: Page,
    /// The settings' section.
    section: usize,
    /// Which kind of link is asked about first, if there are several.
    front: Side,
    /// The box for links, while it's open.
    adding: Option<String>,
    /// For so many frames, what comes from the clipboard was asked for by the
    /// box itself.
    offer: u8,
    /// When the window was last the one in use.
    was_front: Option<std::time::Instant>,
    tool: Option<Tool>,
    /// The custom limit while it's being typed.
    custom: Option<String>,
    removing: Option<Removal>,
    list: list::List,
    renew: Arc<renew::Renew>,
    /// Which files are gone from where they were put.
    seen: upkeep::Seen,
    /// The user's own proxy while it's being typed, and how a test of it went.
    own_proxy: Option<crate::engine::store::OwnProxy>,
    proxy_test: Arc<Mutex<panels::Tried>>,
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
    fn new(parts: Parts, renew: Arc<renew::Renew>, link: Option<String>, inbox: Receiver<tray::Msg>, window: Arc<Mutex<Option<egui::Context>>>, tray_shown: Arc<AtomicBool>) -> App {
        let Parts { eng, vids, files, torrents, unpacker, converter } = parts;
        let mut app = App {
            page: Page::List,
            section: 0,
            front: Side::Files,
            adding: None,
            offer: 0,
            was_front: None,
            tool: None,
            thumbs: thumbs::Thumbs::new(vids.clone(), window.clone()),
            eng,
            vids,
            files,
            torrents,
            unpacker,
            converter,
            media: None,
            hub: None,
            dpicker: None,
            tpicker: None,
            panel: torrents::Panel::new(),
            prompt: None,
            default: torrents::Default::look(&window),
            pane: Default::default(),
            ask: None,
            relink: None,
            browsers: None,
            vpicker: None,
            missing: (vec![], None),
            applied: None,
            sized: 1.0,
            picker: None,
            custom: None,
            removing: None,
            list: Default::default(),
            renew,
            seen: Default::default(),
            own_proxy: None,
            proxy_test: Default::default(),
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
            (app.front, app.picker) = (Side::Mega, Some(picker::Picker::demo(&app.eng)));
        }
        app
    }

    fn open_link(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        (self.adding, self.ask, self.tool) = (None, None, None);
        let mega = video::link::mega(text);
        let (torrents, rest) = tpicker::sources(text);
        let mut all = video::link::find_all(&rest);
        let word = rest.trim();
        if !torrents.is_empty() {
            let old = self.tpicker.take().map(|t| t.rest()).unwrap_or_default();
            self.tpicker = Some(tpicker::TPicker::open(&self.eng, &self.torrents, &self.files, torrents.into_iter().chain(old).collect(), self.window.clone()));
            self.front = Side::Torrents;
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
        // One model alone has versions to pick from.
        if let ([l], [], false) = (&others[..], &videos[..], mega) {
            if let Some(r) = crate::web::hub::place(l) {
                self.open_hub(Some(r));
                return;
            }
        }
        // What came last is shown in the end, so MEGA's come first.
        if !others.is_empty() {
            self.dpicker = Some(dpicker::DPicker::open(&self.eng, &self.files, others, self.window.clone()));
            self.front = Side::Files;
        }
        if !videos.is_empty() {
            self.vpicker = Some(vpicker::VPicker::open(&self.eng, &self.vids, videos, self.window.clone()));
            self.front = Side::Videos;
        }
        if mega {
            self.picker = Some(picker::Picker::open(&self.eng, word));
            self.front = Side::Mega;
        }
    }

    /// Opens what the browser would have downloaded. What's still open from
    /// before stays, as the browser has let go of that too.
    fn open_caught(&mut self, c: crate::browser::Caught) {
        use crate::browser::Kind;
        if c.kind == Kind::Video {
            return self.open_link(&c.link);
        }
        (self.adding, self.ask, self.tool) = (None, None, None);
        self.files.trust(&c.link, c.pass);
        if c.kind == Kind::Torrent {
            let old = self.tpicker.take().map(|t| t.rest()).unwrap_or_default();
            self.tpicker = Some(tpicker::TPicker::open(&self.eng, &self.torrents, &self.files, old.into_iter().chain([tpicker::Src::Link(c.link)]).collect(), self.window.clone()));
            self.front = Side::Torrents;
            return;
        }
        let mut links = self.dpicker.take().map(|d| d.links().to_vec()).unwrap_or_default();
        links.retain(|l| *l != c.link);
        links.push(c.link);
        self.dpicker = Some(dpicker::DPicker::open(&self.eng, &self.files, links, self.window.clone()));
        self.front = Side::Files;
    }

    /// Those of these links that Firefox would take back.
    fn from_firefox(&self, links: &[String]) -> Vec<String> {
        links.iter().filter(|l| self.files.caught(l).is_some()).cloned().collect()
    }

    /// Has Firefox download these after all. Returns whether it does.
    fn to_firefox(&self, links: &[String]) -> bool {
        let tag = crate::single::tag();
        let all = links.iter().filter_map(|l| self.files.caught(l).map(|c| (l, c)));
        let ok = all.fold(true, |ok, (l, (n, referer))| crate::browser::give_back(&tag, n, l, &referer) && ok);
        if !ok {
            self.eng.notify("Firefox doesn't answer. It was closed since, or its Demuse extension is an older one".into());
        }
        ok
    }

    /// Where links are waiting for a choice, by [`Side`].
    fn picking(&self) -> [bool; 4] {
        [self.dpicker.is_some(), self.vpicker.is_some(), self.picker.is_some(), self.tpicker.is_some()]
    }

    fn go_to(&mut self, page: Page) {
        self.keep_proxy();
        self.page = page;
        self.browsers = None;
    }

    /// The browser that logins come from, by name.
    fn browser_name(&mut self, key: &str) -> String {
        let all = self.browsers.get_or_insert_with(crate::login::browsers);
        all.iter().find(|b| b.key == key).or(all.first()).map_or("your browser".into(), |b| b.name.into())
    }

    fn missing_tools(&mut self) -> Vec<&'static str> {
        if self.missing.1.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            self.missing = (self.vids.tools().missing(), Some(std::time::Instant::now()));
        }
        self.missing.0.clone()
    }

    /// Everything there is, by [`Side`]. MEGA's files are taken out of `v`.
    fn lists(&self, v: &mut View) -> [cards::Cards; 4] {
        let (files, videos, torrents) = (v.settings.downloads_paused, v.settings.videos_paused, v.settings.torrents_paused);
        let busy = self.unpacker.view();
        let mega = cards::Cards::mega(v, self.typical(v), &busy);
        #[cfg(debug_assertions)]
        if std::env::var_os("DEMUSE_DEMO").is_some() {
            return [cards::Cards::files(testing::demo_files(), files, 60, &testing::demo_unpacking()), cards::Cards::videos(testing::demo_videos(), videos, 60), mega, cards::Cards::torrents(testing::demo_torrents(), torrents, 60, &busy)];
        }
        let n = self.eng.limiter().telling(60);
        let mut all = [cards::Cards::files(self.files.view(), files, n, &busy), cards::Cards::videos(self.vids.view(), videos, n), mega, cards::Cards::torrents(self.torrents.view(), torrents, n, &busy)];
        self.seen.mark(&mut all, &self.torrents, &self.window);
        if v.settings.tidy_days > 0 {
            for r in all.iter_mut().flat_map(|c| &mut c.rows).filter(|r| r.is(Status::Done)) {
                r.kept = Some(v.settings.kept.contains(&r.tag()));
            }
        }
        all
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

    /// The menu of tools.
    fn tools_menu(&mut self, r: &egui::Response, p: &Palette, v: &View) {
        let good = v.proxies.iter().filter(|x| x.state == crate::engine::pool::State::Good).count();
        let after = match v.power {
            None => "Do nothing",
            Some(x) => x.name(),
        };
        w::menu(r, 220.0, false, |ui| {
            for (tool, icon, name, about) in [
                (Tool::Convert, Icon::Swap, "Convert", "Videos, sound and pictures".into()),
                (Tool::Models, Icon::Cube, "Hugging Face models", "Find one and pick a version".into()),
                (Tool::Proxies, Icon::Relay, "Proxies", match v.settings.smart() {
                    _ if v.settings.own_proxy.on => "Manual".into(),
                    ProxyMode::Off => "Off".into(),
                    _ if good > 0 => format!("Smart, {good} working"),
                    _ => "Smart".into(),
                }),
                (Tool::After, Icon::Power, "When everything has finished", after.into()),
            ] {
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                let t = w::hover_t(ui, &r, true);
                ui.painter().rect_filled(rect, 5, mix(p.bar, p.track, 0.8 * t));
                icons::paint(ui.painter(), pos2(rect.left() + 18.0, rect.center().y), icon, p.sub);
                list::write(ui, pos2(rect.left() + 36.0, rect.center().y - 8.0), rect.right(), name, theme::medium(12.5), p.ink);
                list::write(ui, pos2(rect.left() + 36.0, rect.center().y + 9.0), rect.right(), &about, theme::sans(12.0), p.sub);
                if r.clicked() {
                    if tool == Tool::Convert {
                        self.convert(&[]);
                    }
                    if tool == Tool::Proxies {
                        self.section = panels::PROXIES;
                        self.go_to(Page::Settings);
                        ui.close();
                        continue;
                    }
                    self.tool = Some(tool);
                }
            }
        });
    }

    /// The line at the bottom: the speed of everything and its limit, trouble
    /// with the connection, and how much room is left.
    fn footer(&mut self, ui: &mut Ui, p: &Palette, v: &View, all: &[cards::Cards; 4]) {
        egui::Panel::bottom("footer").exact_size(32.0).frame(egui::Frame::NONE.fill(p.bar)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            ui.painter().hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, p.line));
            let bar = bar.shrink2(vec2(12.0, 0.0));
            let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("limits").max_rect(bar).layout(Layout::left_to_right(Align::Center)));
            slot.spacing_mut().item_spacing.x = 7.0;
            self.snail(&mut slot, p, v);
            slot.add_space(7.0);
            let up: f64 = all.iter().map(|c| c.up).sum();
            for (icon, n) in [(Icon::Receive, all.iter().filter(|c| c.running()).map(|c| c.speed).sum()), (Icon::Send, up)] {
                let g = slot.painter().layout_no_wrap(fmt::speed(n), theme::sans(12.5), Color32::PLACEHOLDER);
                // Wide enough not to push the rest about.
                let (rect, _) = slot.allocate_exact_size(vec2(15.0 + g.size().x.max(66.0), 26.0), Sense::hover());
                icons::paint_large(slot.painter(), pos2(rect.left() + 5.0, rect.center().y), icon, 0.85, p.sub);
                slot.painter().galley(pos2(rect.left() + 15.0, rect.center().y - g.size().y / 2.0), g, if n >= 512.0 { p.ink } else { p.sub });
            }
            self.limiter(&mut slot, p, v);
            let left = slot.min_rect().right() + 16.0;
            let dest = &v.settings.file_dest;
            let free = crate::engine::free_space(dest).map(|n| format!("{} free", fmt::size(n))).unwrap_or_default();
            let g = ui.painter().layout_no_wrap(free, theme::sans(12.5), Color32::PLACEHOLDER);
            let rect = Rect::from_min_max(pos2(bar.right() - g.size().x, bar.top()), bar.max);
            let r = ui.interact(rect, egui::Id::new("folder"), Sense::click());
            let t = w::hover_t(ui, &r, true);
            ui.painter().galley(pos2(rect.left(), rect.center().y - g.size().y / 2.0), g, mix(p.sub, p.ink, t));
            if r.on_hover_text(format!("Open {}", short_path(dest))).clicked() {
                list::open_path(dest);
            }
            let mut right = rect.left() - 16.0;
            for (tool, text) in [(Tool::After, v.power.map(|x| format!("Then: {}", x.name().to_lowercase()))), (Tool::Convert, self.converting())] {
                let Some(text) = text else { continue };
                let g = ui.painter().layout_no_wrap(text, theme::sans(12.5), p.ink);
                let rect = Rect::from_min_max(pos2(right - g.size().x, bar.top()), pos2(right, bar.bottom()));
                ui.painter().galley(pos2(rect.left(), rect.center().y - g.size().y / 2.0), g, p.ink);
                let r = ui.interact(rect, egui::Id::new(("then", tool as usize)), Sense::click());
                if w::hover_t(ui, &r, true) > 0.0 {
                    ui.painter().hline(rect.x_range(), rect.center().y + 8.0, Stroke::new(1.0, p.sub));
                }
                if r.clicked() {
                    self.tool = Some(tool);
                }
                right = rect.left() - 16.0;
            }
            // Only what's wrong; the rest is with the downloads.
            let wrong = match self.route_text(v) {
                (Some(false), text) => Some(text),
                _ => v.peers_wait.then(|| "Looking for proxies for torrents".into()),
            };
            if let Some(text) = wrong {
                let g = ui.painter().layout_no_wrap(text, theme::sans(12.5), p.warn);
                if right - g.size().x > left {
                    ui.painter().galley(pos2(right - g.size().x, bar.center().y - g.size().y / 2.0), g, p.warn);
                }
            }
        });
    }

    /// Everything crawls, without anything being cut off.
    fn snail(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let on = v.settings.snail;
        let g = ui.painter().layout_no_wrap("Snail".into(), theme::sans(12.5), Color32::PLACEHOLDER);
        let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 19.0, 26.0), Sense::click());
        let t = w::hover_t(ui, &resp, true);
        let ink = if on { p.accent } else { mix(p.sub, p.ink, t) };
        icons::paint_large(ui.painter(), pos2(rect.left() + 7.0, rect.center().y), Icon::Snail, 0.85, ink);
        ui.painter().galley(pos2(rect.left() + 19.0, rect.center().y - g.size().y / 2.0), g, if on { p.ink } else { ink });
        let tip = if on { "Snail mode is on. Click for full speed" } else { "Snail mode: everything slows down to 30 KB/s together, but stays connected" };
        let r = w::switch(ui, on);
        if resp.on_hover_text(tip).clicked() | r.on_hover_text(tip).clicked() {
            self.eng.set(|s| s.snail = !on);
        }
    }

    /// The current limit; the choices are in its menu.
    fn limiter(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let now = v.settings.limit;
        let snail = v.settings.snail;
        let on = now > 0 || snail;
        let label = if snail { format!("Max {}", limit_name(crate::engine::limiter::SNAIL)) } else if on { format!("Max {}", limit_name(now)) } else { "No limit".into() };
        let g = ui.painter().layout_no_wrap(label, theme::sans(12.5), Color32::PLACEHOLDER);
        let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 30.0, 24.0), Sense::click());
        let t = w::hover_t(ui, &resp, true);
        ui.painter().rect_filled(rect, w::ROUND, p.pill.gamma_multiply(t));
        ui.painter().galley(pos2(rect.left() + 7.0, rect.center().y - g.size().y / 2.0), g, if on { p.accent } else { p.ink });
        icons::paint_large(ui.painter(), pos2(rect.right() - 11.0, rect.center().y), Icon::Down, 0.85, p.sub);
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
                .frame(egui::Frame::NONE.fill(p.field).stroke(Stroke::new(1.0, p.track)).corner_radius(5).inner_margin(egui::Margin::symmetric(5, 2)))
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
        let good = v.proxies.iter().filter(|x| x.mega && x.state == State::Good).count();
        let resets = |r: Option<u64>| r.filter(|s| *s > 0).map(|s| format!(" · your MEGA limit resets in {}", fmt::time(s))).unwrap_or_default();
        match v.route {
            RouteView::Offline => (Some(false), "No internet connection, retrying".into()),
            RouteView::Idle if v.settings.paused => (None, "Paused".into()),
            RouteView::Idle => (None, "Idle".into()),
            RouteView::Direct => (Some(true), "Your connection".into()),
            RouteView::Both => (Some(true), format!("Your connection and {good} {}", if good == 1 { "proxy" } else { "proxies" })),
            RouteView::Limited { resets_in } => (Some(false), format!("MEGA limit reached{}", resets(resets_in))),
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
                        Folder::Models => {
                            if let Some(h) = &mut self.hub {
                                h.dest = dir.display().to_string();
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

/// A dialog's first line: its title, a note in small type, a cross.
fn header(ui: &mut Ui, p: &Palette, title: &str, note: &str) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
    let mut end = ui.new_child(egui::UiBuilder::new().id_salt("dialog-end").max_rect(row.expand2(vec2(5.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
    if icons::button(&mut end, Icon::Close, "Close (Esc)").clicked() {
        ui.data_mut(|d| d.insert_temp(egui::Id::new("dialog-x"), true));
    }
    let y = row.center().y;
    let note = ui.painter().text(pos2(row.right() - 26.0, y), Align2::RIGHT_CENTER, note, theme::sans(12.0), p.sub);
    let (cut, x) = list::write(ui, pos2(row.left(), y), note.left() - 16.0, title, theme::semibold(14.0), p.ink);
    if cut {
        ui.interact(Rect::from_min_max(row.min, pos2(x, row.bottom())), egui::Id::new("dialog-title"), Sense::hover()).on_hover_text(title);
    }
    ui.add_space(4.0);
}

/// The buttons at the end of a dialog, the main one first.
fn ends<T>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> T) -> T {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        add(ui)
    })
    .inner
}

/// What the last line of a dialog was clicked for.
#[derive(Clone, Copy, PartialEq)]
enum Go {
    Now,
    Later,
}

/// A dialog's last line: what it comes to, and what can be done. More buttons
/// come from `more`, left of the usual ones.
fn foot(ui: &mut Ui, info: (&str, Color32), later: bool, can: bool, idle: bool, more: impl FnOnce(&mut Ui)) -> Option<Go> {
    ui.add_space(6.0);
    // With nothing being typed or open, Enter is enough.
    let enter = idle && ui.ctx().memory(|m| m.focused()).is_none() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let now = w::button(ui, "Download", Kind::Primary, can).clicked() || enter && can;
        if w::button(ui, "Cancel", Kind::Soft, true).clicked() {
            // The same as the cross.
            ui.data_mut(|d| d.insert_temp(egui::Id::new("dialog-x"), true));
        }
        let wait = later && w::button(ui, "Later", Kind::Soft, can).on_hover_text("Puts it on the list, paused").clicked();
        more(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(RichText::new(info.0).font(theme::sans(12.5)).color(info.1)));
        if now { Some(Go::Now) } else { wait.then_some(Go::Later) }
    })
    .inner
}

impl App {
    #[cfg(debug_assertions)]
    fn scripted(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.script.as_mut().is_some_and(|s| s.step(ctx, raw)) {
            self.leave(ctx, tray::Next::Quit);
        }
    }

    /// Keeps everything as large as the user wants it.
    fn zoom(&mut self, ctx: &egui::Context, percent: u32) {
        let by = |up: bool| if up { SIZES.into_iter().find(|s| *s > percent) } else { SIZES.into_iter().rev().find(|s| *s < percent) };
        let key = ctx.input_mut(|i| {
            use egui::{Key, Modifiers};
            let mut hit = |k: Key| i.consume_key(Modifiers::COMMAND, k) || i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, k);
            match () {
                _ if hit(Key::Plus) || hit(Key::Equals) => by(true),
                _ if hit(Key::Minus) => by(false),
                _ if hit(Key::Num0) => Some(100),
                _ => None,
            }
        });
        if let Some(n) = key {
            self.eng.set(|s| s.zoom = n);
        }
        let to = key.unwrap_or(percent).clamp(SIZES[0], SIZES[SIZES.len() - 1]) as f32 / 100.0;
        if (ctx.zoom_factor() - to).abs() > 0.001 {
            ctx.set_zoom_factor(to); // from the next picture on
            return;
        }
        if self.sized == to {
            return;
        }
        self.sized = to;
        // The smallest window still has to fit the screen.
        let least = ctx.input(|i| i.viewport().monitor_size).map_or(LEAST, |s| LEAST.min(s * 0.9));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(least));
        let now = ctx.content_rect().size();
        if now.x < least.x || now.y < least.y {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(now.max(least)));
        }
    }

    fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let v = self.view();
        self.zoom(&ctx, v.settings.zoom);
        let choice = ThemeChoice::from_key(&v.settings.theme);
        let p = theme::palette(&v.settings.skin, choice.is_dark(&ctx));
        if self.applied != Some(p) {
            theme::apply(&ctx, &p);
            w::set_pal(&ctx, p);
            self.applied = Some(p);
            ui.set_style(ctx.global_style());
        }
        self.poll_inbox(&ctx);
        self.take_offer(&ctx);
        // A link pasted anywhere counts, not just into the box.
        if self.picker.is_none() && !self.asking() && ctx.memory(|m| m.focused()).is_none() {
            let pasted = ctx.input(|i| i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None }));
            if let Some(t) = pasted.filter(|t| has_link(t)) {
                self.open_link(&t);
            }
        }
        // Files dropped onto the window, where the system passes them on.
        let dropped: Vec<String> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.as_ref()).map(|p| p.display().to_string()).collect());
        if !dropped.is_empty() && self.tool == Some(Tool::Convert) {
            self.converter.add(&dropped.iter().map(Into::into).collect::<Vec<_>>());
        } else if !dropped.is_empty() && !self.asking() {
            self.open_link(&dropped.join("\n"));
        }
        self.poll_folder();
        self.poll_torrent_files();

        let mut v = v;
        let all = self.lists(&mut v);
        let lines = cards::lines(&all);
        let picking = self.picking();
        self.top(ui, &p, &v, &lines);
        self.footer(ui, &p, &v, &all);
        if self.page == Page::List {
            self.details(ui, &p, &v, &all, &lines);
        } else {
            self.sample(&all, &lines);
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(p.card)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match self.page {
                Page::List => {
                    self.install_hint(ui, &p, &all);
                    self.table(ui, &p, &v, &all, lines);
                }
                Page::Settings => self.settings(ui, &p, &v),
            }
        });
        if self.vpicker.is_none() {
            // Pictures of dialogs that are closed, and of videos that are gone.
            let vids = &all[Side::Videos as usize].rows;
            self.thumbs.keep(|k| matches!(k, thumbs::Key::Job(id) if vids.iter().any(|r| r.id == *id)));
        }
        self.dialogs(&ctx, &p, &v);
        self.questions(&ctx, &p, &v, &all);
        self.continue_question(&ctx, &p);
        self.relink_question(&ctx, &p);
        self.prompt_question(&ctx, &p);
        self.default_question(&ctx, &p, &v);
        // Links of several kinds came together: on to the next of them.
        let now = self.picking();
        if (0..4).any(|i| picking[i] && !now[i]) {
            if let Some(i) = (0..4).find(|i| now[*i]) {
                self.front = Side::ALL[i];
            }
        }
        chrome::window_edges(&ctx, &p);

        let busy = v.route != RouteView::Idle || v.finder.running || now.contains(&true) || all.iter().any(|c| c.coming());
        ctx.request_repaint_after(Duration::from_millis(if busy { 250 } else { 1000 }));
    }
}

impl App {
    /// What's asked before something is added, and the tools.
    fn dialogs(&mut self, ctx: &egui::Context, p: &Palette, v: &View) {
        let picking = self.picking();
        let side = if picking[self.front as usize] { Some(self.front) } else { Side::ALL.into_iter().find(|s| picking[*s as usize]) };
        if let Some(side) = side {
            let size = match side {
                Side::Files => self.dpicker.as_ref().map(|k| k.size()),
                Side::Videos => self.vpicker.as_ref().map(|k| k.size()),
                Side::Mega => self.picker.as_ref().map(|k| k.size()),
                Side::Torrents => self.tpicker.as_ref().map(|k| k.size()),
            };
            let closed = self.dialog(ctx, p, "pick", size.unwrap_or(vec2(470.0, FITS)), |me, ui| match side {
                Side::Files => me.pick_download(ui, p),
                Side::Videos => me.pick_video(ui, p),
                Side::Mega => me.pick(ui, p),
                Side::Torrents => me.pick_torrent(ui, p),
            });
            if closed {
                self.close_picker(side);
            }
            return;
        }
        if let Some(text) = self.adding.take() {
            let mut text = text;
            let mut keep = true;
            let closed = self.dialog(ctx, p, "add", vec2(470.0, FITS), |me, ui| keep = me.add_box(ui, p, &mut text));
            if keep && !closed && self.picking() == [false; 4] {
                self.adding = Some(text);
            }
            return;
        }
        let Some(tool) = self.tool else { return };
        let size = match tool {
            Tool::Convert => vec2(620.0, if self.converter.view().is_empty() { 210.0 } else { 400.0 }),
            Tool::Models => vec2(620.0, 460.0),
            // It has a page in the settings.
            Tool::Proxies => vec2(0.0, 0.0),
            Tool::After => vec2(380.0, FITS),
            Tool::Update => vec2(430.0, FITS),
        };
        let mut done = false;
        let closed = self.dialog(ctx, p, "tool", size, |me, ui| match tool {
            Tool::Convert => me.converter(ui, p, v),
            Tool::Models => done = me.models(ui, p),
            Tool::Proxies => {}
            Tool::After => me.after(ui, p, v),
            Tool::Update => done = me.update_box(ui, p),
        });
        if closed || done || !self.asking() && !egui::Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            (self.tool, self.hub) = (None, None);
        }
    }

    /// A window inside the window, `size` large if there's room for it. With
    /// no height given, it's as high as what's in it. Returns whether its cross
    /// was clicked.
    fn dialog(&mut self, ctx: &egui::Context, p: &Palette, id: &str, size: egui::Vec2, add: impl FnOnce(&mut App, &mut Ui)) -> bool {
        let tall = egui::Id::new((id, "tall"));
        let known: Option<f32> = ctx.data(|d| d.get_temp(tall));
        let fits = size.y == FITS;
        let size = vec2(size.x, if fits { known.unwrap_or(150.0) } else { size.y }).min(ctx.content_rect().size() - vec2(20.0, 20.0));
        let frame = egui::Frame::NONE.fill(p.card).stroke(Stroke::new(1.0, p.track)).corner_radius(10);
        egui::Modal::new(egui::Id::new(id)).frame(frame).show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(rect.min + vec2(EDGE, 0.0), rect.max - vec2(EDGE, 12.0))));
            inner.spacing_mut().item_spacing.y = 0.0;
            add(self, &mut inner);
            let used = (inner.cursor().top() - rect.top() + EDGE).ceil();
            if fits && known != Some(used) {
                ctx.data_mut(|d| d.insert_temp(tall, used));
                ctx.request_repaint();
            }
        });
        ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new("dialog-x"))).is_some()
    }

    /// Opens the box for links, and looks whether there's one to put into it.
    fn start_adding(&mut self, ctx: &egui::Context) {
        (self.adding, self.offer) = (Some(String::new()), 3);
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        ctx.request_repaint();
    }

    /// Puts what was copied into the box if it's a link. It's selected, so that
    /// anything typed or pasted takes its place.
    fn take_offer(&mut self, ctx: &egui::Context) {
        if self.offer == 0 {
            return;
        }
        self.offer -= 1;
        ctx.request_repaint();
        let mut got = None;
        ctx.input_mut(|i| i.events.retain(|e| if let egui::Event::Paste(t) = e { got = Some(t.clone()); false } else { true }));
        let Some(text) = got else { return };
        self.offer = 0;
        if let (Some(t), Some(links)) = (&mut self.adding, only_links(&text)) {
            if t.is_empty() {
                w::select_all(ctx, egui::Id::new("link"), &links);
                *t = links;
            }
        }
    }

    /// The box for links. What's in it decides where it leads. Returns false
    /// once it's done with.
    fn add_box(&mut self, ui: &mut Ui, p: &Palette, text: &mut String) -> bool {
        header(ui, p, "Add", "");
        let r = w::field(ui, "link", text, "Paste a link", ui.available_width());
        if text.is_empty() && !r.has_focus() {
            r.request_focus();
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Files, torrents, videos, MEGA or Google Drive, one or more at a time").font(theme::sans(12.0)).color(p.sub));
        ui.add_space(14.0);
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        // A link that's pasted opens right away.
        let pasted = r.has_focus() && has_link(text) && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
        let some = !text.trim().is_empty();
        let mut keep = true;
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if w::button(ui, "Add", Kind::Primary, some).clicked() || some && (enter || pasted) {
                self.open_link(text);
                keep = false;
            }
            keep &= !w::button(ui, "Cancel", Kind::Soft, true).clicked();
            ui.with_layout(Layout::left_to_right(Align::Min), |ui| if w::button(ui, "Open torrent file", Kind::Soft, true).clicked() {
                self.choose_torrents(ui.ctx());
                keep = false;
            });
        });
        keep && !(ui.input(|i| i.key_pressed(egui::Key::Escape)) && !self.asking())
    }

    /// Where to save: a field, the folders used lately, and a way to look for
    /// another. Returns whether it has changed.
    fn save_row(&mut self, ui: &mut Ui, id: &str, dest: &mut String, what: Folder, label: f32) -> bool {
        let p = w::pal(ui);
        let mut changed = false;
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let name = ui.painter().text(row.left_center(), Align2::LEFT_CENTER, "Save to", theme::sans(12.5), p.sub);
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(row.with_min_x((row.left() + label).max(name.right() + 12.0))).layout(Layout::left_to_right(Align::Center)));
        slot.spacing_mut().item_spacing.x = 8.0;
        let ui = &mut slot;
        let width = (ui.available_width() - 74.0).max(60.0);
        let at = Rect::from_min_size(ui.cursor().min, vec2(width, 26.0));
        changed |= w::field_with(ui, id, dest, "Folder", width, 20.0).lost_focus();
        let arrow = at.with_min_x(at.right() - 26.0);
        let r = ui.interact(arrow, egui::Id::new((id, "recent")), Sense::click());
        let t = w::hover_t(ui, &r, true);
        ui.painter().rect_filled(arrow.shrink(2.0), 4, mix(p.field, p.pill, t));
        icons::paint(ui.painter(), arrow.center(), Icon::Down, mix(p.sub, p.ink, t));
        w::menu(&r.on_hover_text("Folders used lately"), at.width() - 6.0, false, |ui| {
            for d in self.recent_folders() {
                let on = std::path::Path::new(dest.trim()) == d;
                if w::menu_item(ui, &short_path(&d), if on { Mark::Tick } else { Mark::None }) {
                    *dest = d.display().to_string();
                    changed = true;
                }
            }
        });
        if w::button(ui, "Browse", Kind::Soft, self.folder_choice.is_none()).clicked() {
            self.choose_folder(ui.ctx(), std::path::Path::new(dest.trim()), what);
        }
        changed
    }

    /// The folders chosen lately, then those from the settings.
    fn recent_folders(&self) -> Vec<std::path::PathBuf> {
        let mut out: Vec<std::path::PathBuf> = vec![];
        let all = self.eng.with_settings(|s| s.recent.iter().chain([&s.file_dest, &s.torrent_dest, &s.video_dest, &s.dest]).cloned().collect::<Vec<_>>());
        for d in all {
            if !out.contains(&d) && out.len() < 10 {
                out.push(d);
            }
        }
        out
    }

    /// Notes that something was just saved there.
    fn used(&self, dir: &std::path::Path) {
        self.eng.set(|s| {
            s.recent.retain(|d| d != dir);
            s.recent.insert(0, dir.to_path_buf());
            s.recent.truncate(8);
        });
    }

    /// Says how to install what's missing, once there are videos to come.
    fn install_hint(&mut self, ui: &mut Ui, p: &Palette, all: &[cards::Cards; 4]) {
        if !all[Side::Videos as usize].coming() {
            return;
        }
        let missing = self.missing_tools();
        if missing.is_empty() {
            return;
        }
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        ui.painter().rect_filled(rect, 0, p.bar);
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("missing").max_rect(rect.shrink2(vec2(12.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
        let many = missing.len() > 1;
        slot.label(RichText::new(format!("{} {} needed for videos, but {} installed.", missing.join(" and "), if many { "are" } else { "is" }, if many { "aren't" } else { "isn't" })).color(p.warn));
        slot.add_space(6.0);
        if w::button(&mut slot, "Copy the command to install", Kind::Link, true).on_hover_text(sys::install()).clicked() {
            ui.ctx().copy_text(sys::install().into());
        }
    }
}

/// Whether there's a link in this that can be opened.
fn has_link(text: &str) -> bool {
    !crate::mega::link::find_all(text).is_empty() || !video::link::find_all(text).is_empty() || !tpicker::sources(text).0.is_empty()
}

/// What was copied, if it's links and nothing else, on one line.
fn only_links(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 20_000 {
        return None;
    }
    // A torrent file, whose path may have spaces in it.
    if !text.contains('\n') && (crate::sys::is_path(text) || text.starts_with("file://")) {
        return has_link(text).then(|| text.into());
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    words.iter().all(|w| has_link(w)).then(|| words.join(" "))
}

/// Whether nothing else than torrents was given.
fn torrents_only(rest: &str, torrents: bool) -> bool {
    torrents && rest.is_empty()
}

/// A path as people write it, with ~ for home.
fn short_path(p: &std::path::Path) -> String {
    crate::sys::shown(p)
}

/// Rounded down, so it only says 100% when that's true.
fn percent(done: u64, size: u64) -> String {
    if done >= size { "100%".into() } else { format!("{:.1}%", (done as f64 / size as f64 * 1000.0).floor() / 10.0) }
}

#[cfg(test)]
mod tests {
    use super::only_links;

    #[test]
    fn only_links_are_offered() {
        let magnet = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=x";
        for good in ["https://example.org/a.zip", "https://youtu.be/dQw4w9WgXcQ", magnet, if cfg!(windows) { "C:\\My files\\a b.torrent" } else { "/home/me/My files/a b.torrent" }] {
            assert_eq!(only_links(&format!(" {good}\n")).as_deref(), Some(good));
        }
        assert_eq!(only_links("https://a.org/1\n\nhttps://a.org/2").as_deref(), Some("https://a.org/1 https://a.org/2"));
        for bad in ["", "hello", "my password 123", "look at https://example.org/a.zip", "/home/me/notes.txt", "https://", "magnet:"] {
            assert_eq!(only_links(bad), None, "{bad}");
        }
    }
}
