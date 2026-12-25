//! Living in the system tray: the icon, and the window that comes and goes
//! while the downloads carry on. Wayland can't hide or raise a window, so
//! "hiding" closes it and "showing" opens it anew, around the same [`App`].

use super::{App, Parts};
use crate::engine::Brief;
use crate::fmt;
use crate::power::Power;
use crate::single;
use eframe::egui;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(not(windows))]
#[path = "tray_linux.rs"]
mod icon;
#[cfg(windows)]
#[path = "tray_windows.rs"]
mod icon;
use icon::Icon;

const ICONS: [&[u8]; 3] = [include_bytes!("../../assets/demuse-32.png"), include_bytes!("../../assets/demuse-48.png"), include_bytes!("../../assets/demuse-128.png")];

pub enum Msg {
    /// The tray icon was clicked.
    Toggle,
    /// Demuse was started again, maybe with a link.
    Open(String),
    /// A new version has taken this one's place.
    Renewed,
    Quit,
}

/// What happens once the window has closed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Hide,
    Reopen,
    Quit,
    /// Quits, and starts again.
    Restart,
}

/// Passes messages to the window, or to whoever waits for it to come back.
#[derive(Clone)]
pub struct Post {
    tx: Sender<Msg>,
    /// The open window's, to wake it.
    pub ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl Post {
    pub(super) fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.wake();
    }

    pub(super) fn wake(&self) {
        if let Some(c) = &*self.ctx.lock().unwrap_or_else(|p| p.into_inner()) {
            c.request_repaint();
        }
    }
}

/// Does what's picked from the icon's menu.
#[derive(Clone)]
pub(super) struct Hand {
    pub post: Post,
    parts: Parts,
}

/// What can be picked there.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Pick {
    Open,
    Pause(bool),
    Snail,
    /// Nothing happens once everything has finished, after all.
    Stay,
    Quit,
}

impl Hand {
    pub fn now(&self) -> Now {
        Now::of(&brief(&self.parts), self.parts.eng.with_settings(|s| s.snail))
    }

    pub fn toggle(&self) {
        self.post.send(Msg::Toggle);
    }

    pub fn does(&self, p: Pick) {
        let x = &self.parts;
        match p {
            Pick::Open => self.post.send(Msg::Open(String::new())),
            Pick::Quit => self.post.send(Msg::Quit),
            Pick::Stay => x.eng.set_power(None),
            Pick::Snail => x.eng.set(|s| s.snail = !s.snail),
            Pick::Pause(on) => {
                x.eng.pause_all(on);
                x.vids.pause_all(on);
                x.files.pause_all(on);
                x.torrents.pause_all(on);
            }
        }
        if let Some(c) = &*self.post.ctx.lock().unwrap_or_else(|p| p.into_inner()) {
            c.request_repaint();
        }
    }
}

/// What the icon currently says.
#[derive(Clone, PartialEq, Default)]
pub(super) struct Now {
    pub tip: String,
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

    /// The menu: what each line says, whether it has a tick, and what it does.
    /// `None` is a line between two groups.
    pub fn menu(&self) -> Vec<Option<(&'static str, Option<bool>, Pick)>> {
        let mut m = vec![Some(("Open Demuse", None, Pick::Open))];
        if self.paused {
            m.push(Some(("Resume downloads", None, Pick::Pause(false))));
        } else if self.busy {
            m.push(Some(("Pause downloads", None, Pick::Pause(true))));
        }
        m.push(Some(("Snail mode", Some(self.snail), Pick::Snail)));
        if let Some(x) = self.power {
            m.push(Some((x.not(), None, Pick::Stay)));
        }
        m.extend([None, Some(("Quit", None, Pick::Quit))]);
        m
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
fn keep_current(tray: Icon, parts: Parts, post: Post) {
    let (mut said, mut warned) = (Now::default(), false);
    while !tray.is_closed() {
        let b = brief(&parts);
        let now = Now::of(&b, parts.eng.with_settings(|s| s.snail));
        if now != said {
            said = now.clone();
            tray.update(now);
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

fn picture(png: &[u8]) -> egui::IconData {
    eframe::icon_data::from_png_bytes(png).expect("a good picture")
}

/// Runs Demuse until it's quit. `hidden` starts it with the tray icon only.
pub fn run(parts: Parts, link: Option<String>, inbox: single::Inbox, hidden: bool) -> Result<(), String> {
    let (tx, rx) = channel();
    let post = Post { tx, ctx: Default::default() };
    let p = post.clone();
    inbox.listen(move |link| p.send(if link == single::QUIT { Msg::Quit } else { Msg::Open(link) }));
    let shown = Arc::new(AtomicBool::new(true));
    let tray = Icon::start(Hand { post: post.clone(), parts: parts.clone() }, shown.clone());
    match &tray {
        Some(t) => {
            let (t, parts, p) = (t.clone(), parts.clone(), post.clone());
            std::thread::spawn(move || keep_current(t, parts, p));
        }
        None => shown.store(false, Ordering::Relaxed),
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
    let renew = super::renew::Renew::start(parts.eng.clone(), post.clone());
    let app = Rc::new(RefCell::new(App::new(parts.clone(), renew.clone(), link, rx, post.ctx.clone(), shown)));
    let mut result = Ok(());
    let mut open = !hidden;
    // Whether to start again, and if so with only the tray icon.
    let mut again = None;
    loop {
        if !open {
            match app.borrow_mut().wait_hidden() {
                Next::Quit => break,
                Next::Restart => {
                    again = Some(true);
                    break;
                }
                _ => {}
            }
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
            Next::Restart => {
                again = Some(false);
                break;
            }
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
    if let Some(t) = tray {
        t.close();
    }
    if let Some(hidden) = again {
        crate::update::start_again(renew.setup().as_deref(), hidden);
    }
    result
}

fn options() -> eframe::NativeOptions {
    let mut o = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Demuse")
            .with_app_id("demuse")
            .with_icon(picture(ICONS[2]))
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
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        super::chrome::let_go(ctx, raw);
        #[cfg(debug_assertions)]
        self.0.borrow_mut().scripted(ctx, raw);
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

    /// Sleeps until the window is wanted again, or it's time to end.
    fn wait_hidden(&mut self) -> Next {
        loop {
            return match self.inbox.recv() {
                Ok(Msg::Open(link)) => {
                    self.take_in(&link);
                    Next::Reopen
                }
                Ok(Msg::Toggle) => Next::Reopen,
                Ok(Msg::Renewed) if self.may_restart(None) => Next::Restart,
                Ok(Msg::Renewed) => continue,
                Ok(Msg::Quit) | Err(_) => Next::Quit,
            };
        }
    }

    /// Messages that came while the window is open.
    pub(super) fn poll_inbox(&mut self, ctx: &egui::Context) {
        if cfg!(windows) && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))) {
            self.was_front = Some(Instant::now());
        }
        while let Ok(m) = self.inbox.try_recv() {
            let front = self.in_front(ctx);
            let next = match m {
                Msg::Open(link) => {
                    self.take_in(&link);
                    (!front).then_some(Next::Reopen)
                }
                Msg::Toggle if front => Some(Next::Hide),
                Msg::Toggle => Some(Next::Reopen),
                Msg::Quit => Some(Next::Quit),
                Msg::Renewed => self.may_restart(Some(ctx)).then_some(Next::Restart),
            };
            match next {
                // Elsewhere a window can be brought to the front as it is.
                Some(Next::Reopen) if cfg!(windows) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Some(n) => self.leave(ctx, n),
                None => {}
            }
        }
    }

    /// Whether this is the window that's being used. A click on the tray takes
    /// that away for a moment on Windows.
    fn in_front(&mut self, ctx: &egui::Context) -> bool {
        let now = ctx.input(|i| i.viewport().focused == Some(true));
        if now {
            self.was_front = Some(Instant::now());
        }
        now || cfg!(windows) && self.was_front.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) && !ctx.input(|i| i.viewport().minimized == Some(true))
    }

    pub(super) fn leave(&mut self, ctx: &egui::Context, next: Next) {
        self.next = Some(next);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Opens a link, or something out of the browser.
    fn take_in(&mut self, link: &str) {
        if let Some(c) = crate::browser::Caught::read(link) {
            self.open_caught(c);
        } else if !link.trim().is_empty() {
            self.open_link(link);
        }
    }
}
