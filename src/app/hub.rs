//! The dialog for models from Hugging Face: finding one, and picking a
//! version.

use super::*;
use crate::web::hub::{About, Model, Repo};
use crate::web::Trouble;
use std::sync::atomic::Ordering;
use std::time::Instant;

const LINE: f32 = 26.0;

enum News {
    Found(u64, Result<Vec<Model>, Trouble>),
    About(u64, Box<Result<About, Trouble>>),
}

pub(super) struct Hub {
    words: String,
    gguf: bool,
    /// What was searched for last, and which question that was.
    asked: Option<(String, bool)>,
    typed: Instant,
    turn: u64,
    found: Option<Result<Vec<Model>, Trouble>>,
    /// The one that was chosen.
    repo: Option<Repo>,
    about: Option<Result<About, Trouble>>,
    on: Vec<bool>,
    /// The usual one is still to be brought into view.
    fresh: bool,
    pub(super) dest: String,
    tx: std::sync::mpsc::Sender<News>,
    rx: Receiver<News>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 9.6 million as 9.6M.
fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => format!("{}K", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

impl Hub {
    pub(super) fn new(eng: &Engine) -> Hub {
        let (tx, rx) = std::sync::mpsc::channel();
        Hub {
            words: String::new(), gguf: true, asked: None, typed: Instant::now() - Duration::from_secs(1), turn: 0, found: None, repo: None, about: None, on: vec![], fresh: false,
            dest: eng.with_settings(|s| s.hub_dest.as_ref().unwrap_or(&s.file_dest).display().to_string()),
            tx, rx, cancel: Default::default(),
        }
    }

    /// Asks aside; an older question isn't waited for any more.
    fn ask(&mut self, ctx: &egui::Context, f: impl FnOnce(u64, &AtomicBool) -> News + Send + 'static) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Default::default();
        self.turn += 1;
        let (turn, tx, cancel, ctx) = (self.turn, self.tx.clone(), self.cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f(turn, &cancel));
            ctx.request_repaint();
        });
    }

    fn open(&mut self, ctx: &egui::Context, files: &Arc<Files>, repo: Repo) {
        (self.repo, self.about, self.on) = (Some(repo.clone()), None, vec![]);
        let f = files.clone();
        self.ask(ctx, move |t, c| News::About(t, Box::new(f.hub(&repo, c))));
    }

    fn poll(&mut self) {
        while let Ok(n) = self.rx.try_recv() {
            match n {
                News::Found(t, r) if t == self.turn => self.found = Some(r),
                News::About(t, r) if t == self.turn => {
                    if let Ok(a) = &*r {
                        self.fresh = true;
                        self.on = (0..a.versions.len()).map(|i| a.usual == Some(i)).collect();
                    }
                    self.about = Some(*r);
                }
                _ => {}
            }
        }
    }
}

impl App {
    /// Opens the dialog, with this one if there's a link to it.
    pub(super) fn open_hub(&mut self, repo: Option<Repo>) {
        let mut h = Hub::new(&self.eng);
        if let Some(r) = repo {
            let ctx = self.window.lock().unwrap_or_else(|p| p.into_inner()).clone();
            h.open(&ctx.unwrap_or_default(), &self.files, r);
        }
        self.hub = Some(h);
        self.tool = Some(Tool::Models);
    }

    /// Returns true once it's done with.
    pub(super) fn models(&mut self, ui: &mut Ui, p: &Palette) -> bool {
        let mut h = self.hub.take().unwrap_or_else(|| Hub::new(&self.eng));
        h.poll();
        if h.repo.is_some() {
            if self.versions(ui, p, &mut h) {
                return true;
            }
        } else {
            self.finder(ui, p, &mut h);
        }
        // Another link may have been opened from here.
        if self.dpicker.is_some() {
            return true;
        }
        self.hub = Some(h);
        false
    }

    fn finder(&mut self, ui: &mut Ui, p: &Palette, h: &mut Hub) {
        header(ui, p, "Hugging Face models", "");
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if let Some(i) = w::segmented(ui, "hub-kind", &["GGUF", "All kinds"], !h.gguf as usize, 0.0) {
                h.gguf = i == 0;
            }
            let width = ui.available_width();
            let r = w::field(ui, "hub-search", &mut h.words, "Search by name, or paste a link", width);
            if r.changed() {
                h.typed = Instant::now();
            }
            if h.asked.is_none() {
                r.request_focus();
            }
        });
        let now = (h.words.trim().to_string(), h.gguf);
        if h.asked.as_ref() != Some(&now) {
            let link = if now.0.contains("://") { now.0.clone() } else { format!("https://{}", now.0) };
            let wait = Duration::from_millis(350).saturating_sub(h.typed.elapsed());
            if let Some(r) = crate::web::hub::place(&link) {
                h.words.clear();
                h.open(ui.ctx(), &self.files, r);
                return;
            } else if wait.is_zero() {
                h.asked = Some(now.clone());
                let f = self.files.clone();
                h.ask(ui.ctx(), move |t, c| News::Found(t, f.models(&now.0, now.1, c)));
            } else {
                ui.ctx().request_repaint_after(wait);
            }
        }
        ui.add_space(8.0);
        w::hairline(ui);
        let area = ui.available_rect_before_wrap();
        let say = |text: &str, color| {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, text, theme::sans(12.5), color);
        };
        let all = match &h.found {
            None => {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                return say("Searching", p.sub);
            }
            Some(Err(Trouble::Cancelled)) => return,
            Some(Err(t)) => return say(&t.to_string(), p.warn),
            Some(Ok(v)) if v.is_empty() => return say(if h.gguf { "Nothing found. \"All kinds\" may have more" } else { "Nothing found" }, p.sub),
            Some(Ok(v)) => v,
        };
        let mut open = None;
        egui::ScrollArea::vertical().id_salt("hub").auto_shrink(false).show_rows(ui, LINE, all.len(), |ui, range| {
            for m in &all[range] {
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, LINE), Sense::click());
                list::backdrop(ui, p, rect, r.hovered(), false);
                let mid = rect.center().y;
                icons::paint(ui.painter(), pos2(rect.left() + 12.0, mid), Icon::Cube, p.sub);
                let note = format!("{}{} downloads", if m.gated { "Terms to accept, " } else { "" }, short(m.downloads));
                let end = ui.painter().text(pos2(rect.right() - 8.0, mid), Align2::RIGHT_CENTER, note, theme::sans(12.5), p.sub).left();
                let (owner, name) = m.id.split_once('/').unwrap_or(("", &m.id));
                let (cut, x) = list::write(ui, pos2(rect.left() + 28.0, mid), end - 14.0, name, theme::sans(13.0), p.ink);
                if !cut && x + 40.0 < end {
                    list::write(ui, pos2(x + 8.0, mid), end - 14.0, owner, theme::sans(12.5), p.sub);
                }
                let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
                if r.clicked() {
                    open = Some(m.id.clone());
                }
                if cut {
                    r.on_hover_text(&m.id);
                }
            }
        });
        if let Some(id) = open {
            h.open(ui.ctx(), &self.files, Repo { kind: "models", id, rev: "main".into(), path: String::new() });
        }
    }

    /// Returns true once it's done with.
    fn versions(&mut self, ui: &mut Ui, p: &Palette, h: &mut Hub) -> bool {
        let Some(repo) = h.repo.clone() else { return false };
        header(ui, p, repo.name(), repo.id.split('/').next().unwrap_or(""));
        let (mut back, mut again) = (false, false);
        let a = match &h.about {
            Some(Ok(a)) if !a.files.is_empty() => a,
            other => {
                if other.is_none() {
                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                }
                let area = ui.available_rect_before_wrap();
                let area = area.with_max_y(area.bottom() - 40.0);
                let on = self.eng.with_settings(|s| s.login);
                let (text, color) = match other {
                    None => ("Looking at its files".to_string(), p.sub),
                    Some(Ok(_)) => ("There's nothing in it".into(), p.sub),
                    Some(Err(Trouble::Login)) if on => ("It doesn't exist, or you can't see it with your browser's login".into(), p.warn),
                    Some(Err(Trouble::Login)) => ("It doesn't exist, or it's private. For private ones, turn on \"Use my browser's login\" in the settings".into(), p.warn),
                    Some(Err(t)) => (t.to_string(), p.warn),
                };
                let g = ui.painter().layout(text, theme::sans(12.5), color, area.width() - 40.0);
                ui.painter().galley(area.center() - g.size() / 2.0, g, color);
                ui.allocate_rect(area, Sense::hover());
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    again = matches!(other, Some(Err(_))) && w::button(ui, "Try again", Kind::Primary, true).clicked();
                    back = w::button(ui, "Back", Kind::Soft, true).clicked();
                });
                if back {
                    h.leave();
                } else if again {
                    h.open(ui.ctx(), &self.files, repo);
                }
                return false;
            }
        };
        let foot_room = if a.gated { 122.0 } else { 91.0 };
        let area = ui.available_rect_before_wrap();
        let area = area.with_max_y(area.bottom() - foot_room);
        let mut inner = ui.new_child(egui::UiBuilder::new().id_salt("hub-versions").max_rect(area));
        inner.spacing_mut().item_spacing.y = 0.0;
        let mut scroll = egui::ScrollArea::vertical().id_salt(("hub-versions", &repo.id));
        if std::mem::take(&mut h.fresh) {
            scroll = scroll.vertical_scroll_offset((a.usual.unwrap_or(0) as f32 * LINE - area.height() / 2.0).max(0.0));
        }
        scroll.auto_shrink(false).max_height(area.height()).min_scrolled_height(area.height()).show_rows(&mut inner, LINE, a.versions.len(), |ui, range| {
            for i in range {
                let v = &a.versions[i];
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, LINE), Sense::click());
                list::backdrop(ui, p, rect, r.contains_pointer(), false);
                let mid = rect.center().y;
                let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(rect.translate(vec2(4.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
                let ticked = w::check(&mut slot, h.on[i]).clicked();
                let end = ui.painter().text(pos2(rect.right() - 8.0, mid), Align2::RIGHT_CENTER, fmt::size(v.size), theme::sans(12.5), p.sub).left();
                let note = match v.name.to_ascii_lowercase() {
                    n if v.extra && n.starts_with("mmproj") => "for pictures, goes with any version".into(),
                    n if v.extra && n.starts_with("mtp") => "for faster answers, goes with any version".into(),
                    _ if v.files.len() > 1 => format!("{} files", list::thousands(v.files.len())),
                    _ => String::new(),
                };
                let (cut, x) = list::write(ui, pos2(rect.left() + 30.0, mid), end - 14.0, &v.name, theme::sans(13.0), p.ink);
                if !cut && !note.is_empty() {
                    list::write(ui, pos2(x + 10.0, mid), end - 14.0, &note, theme::sans(12.5), p.sub);
                }
                if ticked || r.clicked() {
                    h.on[i] = !h.on[i];
                }
                if cut {
                    r.on_hover_text(&v.name);
                }
            }
        });
        ui.allocate_rect(area, Sense::hover());
        w::hairline(ui);
        ui.add_space(8.0);
        if a.gated {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, "Open its page", Kind::Soft, true).clicked() {
                    list::open_path(std::path::Path::new(&repo.link()));
                }
                let text = if self.eng.with_settings(|s| s.login) { "Accept its terms on its page first" } else { "Accept its terms on its page, and allow \"Use my browser's login\" in the settings" };
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(RichText::new(text).font(theme::sans(12.5)).color(p.warn)).truncate()));
            });
            ui.add_space(5.0);
        }
        self.save_row(ui, "hub-dest", &mut h.dest, Folder::Models, 0.0);
        ui.add_space(12.0);
        let mut files: Vec<usize> = a.versions.iter().zip(&h.on).filter(|v| *v.1).flat_map(|v| v.0.files.clone()).collect();
        files.sort_unstable();
        files.dedup();
        let size: u64 = files.iter().map(|i| a.files[*i].size).sum();
        let info = match files.len() {
            0 => "Nothing selected".into(),
            1 => fmt::size(size),
            n => format!("{} files, {}", list::thousands(n), fmt::size(size)),
        };
        let can = !files.is_empty() && std::path::Path::new(h.dest.trim()).is_absolute();
        let idle = !self.asking() && self.folder_choice.is_none() && !egui::Popup::is_any_open(ui.ctx());
        let mut choose = false;
        let go = foot(ui, p, (&info, p.sub), true, can, idle, |ui| {
            choose = a.files.len() > 1 && w::button(ui, "Choose files", Kind::Soft, true).clicked();
            back = w::button(ui, "Back", Kind::Soft, true).clicked();
        });
        if let Some(go) = go {
            let all = a.entries(&files);
            let dest = std::path::PathBuf::from(h.dest.trim());
            let new: Vec<_> = all.iter().filter(|e| !Files::have(e, &dest, (all.len() > 1).then_some(repo.name()))).cloned().collect();
            if new.is_empty() {
                self.eng.notify("That's in the folder already.".into());
                return false;
            }
            if go == Go::Now {
                self.wake(Side::Files);
            }
            self.used(&dest);
            self.eng.set(|s| s.hub_dest = Some(dest.clone()));
            if self.files.put(&new, &dest, (all.len() > 1).then_some(repo.name()), go == Go::Later) == 0 {
                self.eng.notify("That's on the list already.".into());
            }
            self.show_new();
            return true;
        }
        if choose {
            let mut pk = dpicker::DPicker::open(&self.eng, &self.files, vec![format!("{}/tree/{}/{}", repo.link(), repo.rev, crate::web::hub::encode(&repo.path))], self.window.clone());
            pk.set_dest(std::path::Path::new(h.dest.trim()));
            (self.dpicker, self.front) = (Some(pk), Side::Files);
        } else if back {
            h.leave();
        }
        false
    }
}

impl Hub {
    fn leave(&mut self) {
        (self.repo, self.about, self.asked) = (None, None, self.asked.take().filter(|_| matches!(self.found, Some(Ok(_)))));
    }
}
