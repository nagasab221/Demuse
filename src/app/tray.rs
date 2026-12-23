//! Living in the system tray: the icon, and the window that comes and goes
//! while the downloads carry on. Wayland can't hide or raise a window, so
//! "hiding" closes it and "showing" opens it anew, around the same [`App`].

use super::{App, Parts};
use crate::engine::Brief;
use crate::fmt;
use crate::power::Power;
use crate::single;
use eframe::egui;
use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Icon, MenuItem, OfflineReason, ToolTip};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ICONS: [&[u8]; 3] = [include_bytes!("../../assets/demuse-32.png"), include_bytes!("../../assets/demuse-48.png"), include_bytes!("../../assets/demuse-128.png")];

pub enum Msg {
    /// The tray icon was clicked.
    Toggle,
    /// Demuse was started again, maybe with a link.
    Open(String),
    Quit,
}

/// What happens once the window has closed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Hide,
    Reopen,
    Quit,
}

/// Passes messages to the window, or to whoever waits for it to come back.
#[derive(Clone)]
pub struct Post {
    tx: Sender<Msg>,
    /// The open window's, to wake it.
    pub ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl Post {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        if let Some(c) = &*self.ctx.lock().unwrap_or_else(|p| p.into_inner()) {
            c.request_repaint();
        }
    }
}

struct Tray {
    post: Post,
    icons: Vec<Icon>,
    shown: Arc<AtomicBool>,
    parts: Parts,
    now: Now,
}

/// What the icon currently says.
#[derive(Clone, PartialEq, Default)]
struct Now {
    tip: String,
    paused: bool,
    /// There's something to pause.
    busy: bool,
    power: Option<Power>,
    snail: bool,
}

impl Now {
    fn of(b: &Brief, snail: bool) -> Now {
        let left = || format!("{} left", fmt::size(b.left));
        let tip = match b.files {
            0 => "Nothing to download".into(),
            _ if b.paused => format!("Paused · {}", left()),
            _ if b.average > 2048.0 => format!("{} · {} · {}", fmt::speed(b.speed), left(), fmt::time((b.left as f64 / b.average) as u64)),
            _ => format!("{} · {}", fmt::speed(b.speed), left()),
        };
        Now { tip, paused: b.paused, busy: b.files > 0, power: b.power, snail }
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "demuse".into()
    }
    fn title(&self) -> String {
        "Demuse".into()
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: "Demuse".into(), description: self.now.tip.clone(), ..Default::default() }
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.post.send(Msg::Toggle);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, icon: &str, act: fn(&mut Self)| StandardItem { label: label.into(), icon_name: icon.into(), activate: Box::new(act), ..Default::default() }.into();
        let mut menu = vec![item("Open Demuse", "window", |t| t.post.send(Msg::Open(String::new())))];
        if self.now.paused {
            menu.push(item("Resume downloads", "media-playback-start", |t| t.pause(false)));
        } else if self.now.busy {
            menu.push(item("Pause downloads", "media-playback-pause", |t| t.pause(true)));
        }
        menu.push(CheckmarkItem { label: "Snail mode".into(), checked: self.now.snail, activate: Box::new(|t: &mut Self| { t.parts.eng.set(|s| s.snail = !s.snail); t.refresh() }), ..Default::default() }.into());
        if let Some(x) = self.now.power {
            menu.push(item(x.not(), "dialog-cancel", |t| t.parts.eng.set_power(None)));
        }
        menu.extend([MenuItem::Separator, item("Quit", "application-exit", |t| t.post.send(Msg::Quit))]);
        menu
    }
    fn watcher_online(&self) {
        self.shown.store(true, Ordering::Relaxed);
    }
    fn watcher_offline(&self, _: OfflineReason) -> bool {
        self.shown.store(false, Ordering::Relaxed);
        true // at login the tray may come after us
    }
}

impl Tray {
    fn pause(&mut self, on: bool) {
        self.parts.eng.pause_all(on);
        self.parts.vids.pause_all(on);
        self.parts.files.pause_all(on);
        self.parts.torrents.pause_all(on);
        self.refresh();
    }

    fn refresh(&mut self) {
        self.now = Now::of(&brief(&self.parts), self.parts.eng.with_settings(|s| s.snail));
        if let Some(c) = &*self.post.ctx.lock().unwrap_or_else(|p| p.into_inner()) {
            c.request_repaint();
        }
    }
}

/// All lists taken together.
fn brief(p: &Parts) -> Brief {
    let mut b = p.eng.brief();
    let held = p.eng.with_settings(|s| [s.videos_paused, s.downloads_paused, s.torrents_paused]);
    // Only paused if everything that has something to do is.
    let mut paused = if b.files > 0 { Some(b.paused) } else { None };
    for ((speed, average, left, n), held) in [p.vids.brief(), p.files.brief(), p.torrents.brief()].into_iter().zip(held) {
        if n > 0 {
            paused = Some(paused.unwrap_or(true) && held);
        }
        b.speed += speed;
        b.average += average;
        b.left += left;
        b.files += n;
    }
    b.paused = paused.unwrap_or(b.paused);
    b
}

/// Keeps the icon's words current, and brings the window up before the
/// computer sleeps or shuts down, so that can still be stopped.
fn keep_current(tray: ksni::blocking::Handle<Tray>, parts: Parts, post: Post) {
    let (mut said, mut warned) = (Now::default(), false);
    while !tray.is_closed() {
        let b = brief(&parts);
        let now = Now::of(&b, parts.eng.with_settings(|s| s.snail));
        if now != said {
            said = now.clone();
            tray.update(move |t| t.now = now);
        }
        if b.power_in.is_some() && !warned {
            post.send(Msg::Open(String::new()));
        }
        warned = b.power_in.is_some();
        // Torrent files that turned up in the watched folder.
        let new = parts.torrents.take_incoming();
        if !new.is_empty() {
            post.send(Msg::Open(new.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn icon(png: &[u8]) -> egui::IconData {
    eframe::icon_data::from_png_bytes(png).expect("a good picture")
}

/// Runs Demuse until it's quit. `hidden` starts it with the tray icon only.
pub fn run(parts: Parts, link: Option<String>, inbox: single::Inbox, hidden: bool) -> Result<(), String> {
    let (tx, rx) = channel();
    let post = Post { tx, ctx: Default::default() };
    let p = post.clone();
    inbox.listen(move |link| p.send(Msg::Open(link)));
    let argb = |png: &&[u8]| {
        let i = icon(png);
        Icon { width: i.width as i32, height: i.height as i32, data: i.rgba.chunks_exact(4).flat_map(|c| [c[3], c[0], c[1], c[2]]).collect() }
    };
    let shown = Arc::new(AtomicBool::new(true));
    let tray = Tray { post: post.clone(), icons: ICONS.iter().map(argb).collect(), shown: shown.clone(), parts: parts.clone(), now: Now::of(&brief(&parts), parts.eng.with_settings(|s| s.snail)) };
    let tray = tray.assume_sni_available(true).spawn();
    match &tray {
        Ok(t) => {
            let (t, parts, p) = (t.clone(), parts.clone(), post.clone());
            std::thread::spawn(move || keep_current(t, parts, p));
        }
        Err(_) => shown.store(false, Ordering::Relaxed),
    }

    {
        let parts = parts.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(20));
            loop {
                super::upkeep::tidy(&parts, crate::now());
                std::thread::sleep(Duration::from_secs(300));
            }
        });
    }
    let app = Rc::new(RefCell::new(App::new(parts.clone(), link, rx, post.ctx.clone(), shown)));
    let mut result = Ok(());
    let mut open = !hidden;
    loop {
        if !open && !app.borrow_mut().wait_hidden() {
            break;
        }
        open = true;
        let shell = Shell(app.clone(), Instant::now());
        let r = eframe::run_native(
            "demuse",
            options(),
            Box::new(move |cc| {
                shell.0.borrow_mut().attach(&cc.egui_ctx);
                Ok(Box::new(shell))
            }),
        );
        if let Err(e) = r {
            result = Err(e.to_string());
            break;
        }
        match app.borrow_mut().detach() {
            Next::Quit => break,
            Next::Reopen => {}
            Next::Hide => open = false,
        }
    }
    // Side by side, as each may take a moment.
    std::thread::scope(|s| {
        s.spawn(|| parts.unpacker.shutdown());
        s.spawn(|| parts.converter.shutdown());
        s.spawn(|| parts.vids.shutdown());
        s.spawn(|| parts.files.shutdown());
        s.spawn(|| parts.torrents.shutdown());
    });
    parts.eng.shutdown();
    if let Ok(t) = tray {
        t.shutdown().wait();
    }
    result
}

fn options() -> eframe::NativeOptions {
    let mut o = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Demuse")
            .with_app_id("demuse")
            .with_icon(icon(ICONS[2]))
            .with_decorations(false)
            .with_inner_size([980.0, 640.0])
            .with_min_inner_size(super::LEAST),
        ..Default::default()
    };
    // Waiting for the screen would hang for as long as the window is minimized
    // or covered, deaf to the tray and to closing. Shell::ui paces it instead.
    o.glow_options.vsync = false;
    // With the rest of the data, so that a test run has a window size of its own.
    o.persistence_path = Some(crate::engine::store::Store::default_dir().join("app.ron"));
    o
}

/// The least time between two pictures.
const FRAME: Duration = Duration::from_micros(6900);

/// One opening of the window; the [`App`] outlives it.
struct Shell(Rc<RefCell<App>>, Instant);

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, _raw: &mut egui::RawInput) {
        #[cfg(debug_assertions)]
        self.0.borrow_mut().scripted(_ctx, _raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        std::thread::sleep(FRAME.saturating_sub(self.1.elapsed()));
        self.1 = Instant::now();
        self.0.borrow_mut().draw(ui);
    }
}

impl App {
    /// A window has opened for this app.
    fn attach(&mut self, ctx: &egui::Context) {
        crate::ui::theme::install_fonts(ctx);
        self.applied = None;
        self.sized = 1.0;
        // The keys for that are the app's own.
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        self.next = None;
        self.thumbs.new_window();
        *self.window.lock().unwrap_or_else(|p| p.into_inner()) = Some(ctx.clone());
    }

    /// The window has closed. What now?
    fn detach(&mut self) -> Next {
        *self.window.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.next.take().unwrap_or_else(|| self.on_close())
    }

    /// What the X means. Without a tray there'd be no way back.
    fn on_close(&self) -> Next {
        if self.eng.view().settings.tray && self.tray_shown.load(Ordering::Relaxed) { Next::Hide } else { Next::Quit }
    }

    /// Sleeps until the window is wanted again; false to quit.
    fn wait_hidden(&mut self) -> bool {
        match self.inbox.recv() {
            Ok(Msg::Open(link)) => {
                self.open_link_if_any(&link);
                true
            }
            Ok(Msg::Toggle) => true,
            Ok(Msg::Quit) | Err(_) => false,
        }
    }

    /// Messages that came while the window is open.
    pub(super) fn poll_inbox(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.inbox.try_recv() {
            let front = ctx.input(|i| i.viewport().focused == Some(true));
            let next = match m {
                Msg::Open(link) => {
                    self.open_link_if_any(&link);
                    (!front).then_some(Next::Reopen)
                }
                Msg::Toggle if front => Some(Next::Hide),
                Msg::Toggle => Some(Next::Reopen),
                Msg::Quit => Some(Next::Quit),
            };
            if let Some(n) = next {
                self.leave(ctx, n);
            }
        }
    }

    pub(super) fn leave(&mut self, ctx: &egui::Context, next: Next) {
        self.next = Some(next);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn open_link_if_any(&mut self, link: &str) {
        if !link.trim().is_empty() {
            self.open_link(link);
        }
    }
}
