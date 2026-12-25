//! "Update": looks for new versions and puts them in place.

use super::*;
use crate::update::{self, New};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::MutexGuard;
use std::time::Instant;

const HOUR: Duration = Duration::from_secs(3600);

#[derive(Clone, Default)]
enum Step {
    #[default]
    No,
    There,
    Getting(Arc<AtomicU64>, Arc<AtomicBool>),
    /// It only has to be started, or its installer has to run first.
    Ready(Option<PathBuf>),
    Failed(String),
}

#[derive(Default)]
struct State {
    new: Option<New>,
    step: Step,
    looking: bool,
    /// The user asked, and wants an answer.
    asked: bool,
    answer: Option<String>,
    /// The version that "Not now" was said to.
    hushed: Option<String>,
    /// To be shown once the window gets to it.
    show: bool,
}

/// Looks for new versions, whether the window is open or not.
pub struct Renew {
    state: Mutex<State>,
    eng: Arc<Engine>,
    post: tray::Post,
    pub possible: bool,
}

impl Renew {
    pub(super) fn start(eng: Arc<Engine>, post: tray::Post) -> Arc<Renew> {
        let me = Arc::new(Renew { state: Default::default(), eng, post, possible: update::possible() });
        #[cfg(debug_assertions)]
        if std::env::var_os("DEMUSE_DEMO").is_some() {
            return me;
        }
        if me.possible {
            let r = me.clone();
            std::thread::spawn(move || r.keep_looking());
        }
        me
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn keep_looking(&self) {
        // The start has enough to do.
        std::thread::sleep(Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(dir());
        #[cfg(windows)]
        if let Some(d) = crate::install::place().as_ref().and_then(|p| p.parent()) {
            crate::install::sweep(d);
        }
        let (mut next, mut failed) = (Instant::now(), 0);
        loop {
            let idle = matches!(self.lock().step, Step::No | Step::There | Step::Failed(_));
            if Instant::now() >= next && idle && self.eng.with_settings(|s| s.updates) {
                // Right after the start there may not be a connection yet.
                failed = if self.look(false) { 0 } else { failed + 1 };
                next = Instant::now() + match failed { 0 => 6 * HOUR, 1..=5 => HOUR / 30, _ => HOUR };
            }
            std::thread::sleep(Duration::from_secs(10));
        }
    }

    /// Asks for the newest version; whether there was an answer.
    fn look(&self, asked: bool) -> bool {
        {
            let mut s = self.lock();
            s.asked |= asked;
            if asked {
                (s.answer, s.hushed) = (None, None);
            }
            if std::mem::replace(&mut s.looking, true) {
                return true;
            }
        }
        let n = update::look();
        let ok = n.is_ok();
        let mut s = self.lock();
        s.looking = false;
        let asked = std::mem::take(&mut s.asked);
        // It may have been begun meanwhile.
        if !matches!(s.step, Step::Getting(..) | Step::Ready(_)) {
            match n {
                Ok(Some(n)) => {
                    s.answer = Some(format!("{} is out", n.version));
                    // One that failed still says why, until it's asked again.
                    if asked || !matches!(s.step, Step::Failed(_)) || s.new.as_ref() != Some(&n) {
                        s.step = Step::There;
                    }
                    (s.new, s.show) = (Some(n), s.show | asked);
                }
                Ok(None) => {
                    (s.new, s.step) = (None, Step::No);
                    s.answer = Some(format!("Version {} is the newest", update::version()));
                }
                Err(e) if asked => s.answer = Some(e),
                Err(_) => {}
            }
        }
        drop(s);
        self.post.wake();
        ok
    }

    fn get(self: &Arc<Self>) {
        let mut s = self.lock();
        let Some(new) = s.new.clone().filter(|_| matches!(s.step, Step::There | Step::Failed(_))) else { return };
        let (got, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        s.step = Step::Getting(got.clone(), stop.clone());
        s.hushed = None;
        let me = self.clone();
        std::thread::spawn(move || {
            let r = update::install(&new, &dir(), &got, &stop);
            let ok = r.is_ok();
            me.lock().step = match r {
                Ok(setup) => Step::Ready(setup),
                Err(e) if e.is_empty() => Step::There,
                Err(e) => Step::Failed(e),
            };
            if ok { me.post.send(tray::Msg::Renewed) } else { me.post.wake() }
        });
    }

    /// The installer that has to run before the new version is there, if any.
    pub(super) fn setup(&self) -> Option<PathBuf> {
        if let Step::Ready(s) = &self.lock().step { s.clone() } else { None }
    }

    /// For the line in the settings.
    fn answer(&self) -> String {
        match &*self.lock() {
            s if s.looking && s.asked => "Checking…".into(),
            State { step: Step::Getting(..), .. } => "Getting it…".into(),
            State { step: Step::Ready(_), .. } => "Restart Demuse to use the new version".into(),
            s => s.answer.clone().unwrap_or_else(|| format!("This is version {}", update::version())),
        }
    }
}

/// Where it's downloaded to.
fn dir() -> PathBuf {
    crate::engine::store::Store::default_dir().join("update")
}

impl App {
    /// The button in the bar at the top, while there's something to say.
    pub(super) fn update_button(&mut self, ui: &mut Ui, p: &Palette) {
        let (word, tip) = {
            let mut s = self.renew.lock();
            if std::mem::take(&mut s.show) {
                self.tool = Some(Tool::Update);
            }
            let Some(new) = &s.new else { return };
            if s.hushed.as_ref() == Some(&new.version) {
                return;
            }
            match &s.step {
                Step::No => return,
                Step::There => ("Update".to_string(), format!("Demuse {} is out", new.version)),
                Step::Getting(got, _) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                    (format!("{}%", got.load(Relaxed) * 100 / new.size.max(1)), "Getting the new version".into())
                }
                Step::Ready(_) => ("Restart".into(), format!("Demuse {} is ready", new.version)),
                Step::Failed(_) => ("Update".into(), "The update didn't work".into()),
            }
        };
        ui.add_space(4.0);
        let g = ui.painter().layout_no_wrap(word, theme::medium(12.5), Color32::WHITE);
        let (rect, r) = ui.allocate_exact_size(vec2(g.size().x + 20.0, 24.0), Sense::click());
        let t = w::hover_t(ui, &r, true);
        ui.painter().rect_filled(rect, 12, mix(p.accent, p.ink, t * 0.12));
        ui.painter().galley(rect.center() - g.size() / 2.0, g, Color32::WHITE);
        ui.add_space(4.0);
        if r.on_hover_text(tip).clicked() {
            self.tool = Some(Tool::Update);
        }
    }

    /// What's new, and how far it is. Returns whether that's to be closed.
    pub(super) fn update_box(&mut self, ui: &mut Ui, p: &Palette) -> bool {
        let (new, step) = {
            let s = self.renew.lock();
            (s.new.clone(), s.step.clone())
        };
        let Some(new) = new else { return true };
        let title = match step {
            Step::Getting(..) => "Updating",
            Step::Ready(_) => "Update ready",
            Step::Failed(_) => "The update didn't work",
            _ => "Update available",
        };
        header(ui, p, title, "");
        let say = |ui: &mut Ui, text: String, color| _ = ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
        let running = self.at_work();
        match &step {
            Step::Getting(got, _) => {
                let got = got.load(Relaxed);
                say(ui, if got >= new.size { "Putting it in place…".into() } else { format!("{} of {}", fmt::size(got), fmt::size(new.size)) }, p.sub);
                ui.add_space(10.0);
                let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
                list::progress_bar(ui, p, bar, got as f64 / new.size.max(1) as f64, p.accent);
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            Step::Ready(_) => say(ui, format!("Demuse {} is there after a restart.{}", new.version, if running { " Downloads stop for a moment and go on afterwards." } else { "" }), p.sub),
            Step::Failed(why) => say(ui, why.clone(), p.warn),
            _ => {
                say(ui, format!("Demuse {}, {}. You have {}.", new.version, fmt::size(new.size), update::version()), p.sub);
                if !new.notes.is_empty() {
                    ui.add_space(12.0);
                    let room = (ui.ctx().content_rect().height() - 220.0).max(60.0);
                    egui::ScrollArea::vertical().id_salt("news").max_height(room).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for n in &new.notes {
                            let g = ui.painter().layout(n.clone(), theme::sans(13.0), p.ink, ui.available_width() - 18.0);
                            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y + 6.0), Sense::hover());
                            ui.painter().circle_filled(rect.min + vec2(5.0, 9.0), 2.0, p.accent);
                            ui.painter().galley(rect.min + vec2(15.0, 0.0), g, p.ink);
                        }
                    });
                }
            }
        }
        ui.add_space(14.0);
        ends(ui, |ui| match &step {
            Step::Getting(_, stop) => {
                if w::button(ui, "Stop", Kind::Soft, true).clicked() {
                    stop.store(true, Relaxed);
                }
                false
            }
            Step::Ready(_) => {
                if w::button(ui, "Restart now", Kind::Primary, true).clicked() {
                    self.leave(ui.ctx(), tray::Next::Restart);
                }
                w::button(ui, "Later", Kind::Soft, true).clicked()
            }
            _ => {
                if w::button(ui, if matches!(step, Step::Failed(_)) { "Try again" } else { "Update" }, Kind::Primary, true).clicked() {
                    self.renew.get();
                }
                let no = w::button(ui, "Not now", Kind::Soft, true).clicked();
                if no {
                    self.renew.lock().hushed = Some(new.version.clone());
                }
                no
            }
        })
    }

    pub(super) fn update_settings(&mut self, ui: &mut Ui, p: &Palette, on: bool) {
        if !self.renew.possible {
            return panels::setting(ui, p, "Updates", &format!("This is version {}. It wasn't installed, so it can't update itself", update::version()), |_| {});
        }
        panels::setting(ui, p, "Look for updates by itself", "When Demuse starts, and every few hours", |ui| {
            if w::switch(ui, on).clicked() {
                self.eng.set(|s| s.updates = !s.updates);
            }
        });
        let (there, busy) = {
            let s = self.renew.lock();
            (!matches!(s.step, Step::No), s.looking && s.asked)
        };
        panels::setting(ui, p, "Check for updates", &self.renew.answer(), |ui| {
            if there {
                if w::button(ui, "Show", Kind::Primary, true).clicked() {
                    self.renew.lock().hushed = None;
                    self.tool = Some(Tool::Update);
                }
            } else if w::button(ui, "Check", Kind::Soft, !busy).clicked() {
                let r = self.renew.clone();
                std::thread::spawn(move || r.look(true));
            }
        });
    }

    /// Whether anything is going on that a restart would interrupt.
    fn at_work(&self) -> bool {
        let all = self.lists(&mut self.view());
        all.iter().any(|c| c.rows.iter().any(|r| r.busy() || r.is(Status::Queued) && !c.paused)) || self.converter.view().iter().any(|i| matches!(i.state, crate::convert::State::Waiting | crate::convert::State::Running(_)))
    }

    /// The new version is in place. "Update" was clicked for this, so there's
    /// nothing left to ask, unless a restart would get in the way.
    pub(super) fn may_restart(&self, ctx: Option<&egui::Context>) -> bool {
        let typing = ctx.is_some_and(|c| c.memory(|m| m.focused()).is_some());
        let open = self.asking() || self.adding.is_some() || self.picking().contains(&true) || self.tool.is_some_and(|t| t != Tool::Update);
        !typing && !open && !self.at_work()
    }
}
