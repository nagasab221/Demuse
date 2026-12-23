//! The dialog for turning files into other formats.

use super::*;
use crate::convert::{self, Kind as What, State};
use std::path::{Path, PathBuf};

const LINE: f32 = 26.0;

impl App {
    /// Opens it with these files, which may come from the list.
    pub(super) fn convert(&mut self, files: &[PathBuf]) {
        self.converter.clear();
        if self.converter.add(files) == 0 && !files.is_empty() {
            self.eng.notify("There's nothing among these that Demuse can convert. It takes videos, sound and pictures.".into());
            return;
        }
        self.tool = Some(Tool::Convert);
    }

    fn choose_media(&mut self, ctx: &egui::Context) {
        if self.media.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (ctx, at) = (ctx.clone(), self.eng.with_settings(|s| s.video_dest.clone()));
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new().set_title("Choose files to convert");
            if at.is_dir() {
                d = d.set_directory(at);
            }
            let _ = tx.send(d.pick_files());
            ctx.request_repaint();
        });
        self.media = Some(rx);
    }

    pub(super) fn converter(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        match self.media.as_ref().map(|r| r.try_recv()) {
            Some(Ok(f)) => {
                self.media = None;
                if let Some(f) = f.filter(|f| !f.is_empty()) {
                    if self.converter.add(&f) == 0 {
                        self.eng.notify("Demuse can't convert these. It takes videos, sound and pictures.".into());
                    }
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => self.media = None,
            _ => {}
        }
        let all = self.converter.view();
        header(ui, p, "Convert", "");
        let new: Vec<_> = all.iter().filter(|i| i.state == State::Chosen).collect();
        let kinds: Vec<What> = What::ALL.into_iter().filter(|k| new.iter().any(|i| i.kind == *k)).collect();
        let area = ui.available_rect_before_wrap();
        let foot = 50.0 + kinds.len() as f32 * 32.0;
        let area = area.with_max_y(area.bottom() - foot);
        let mut gone = None;
        if all.is_empty() {
            ui.painter().text(area.center() - vec2(0.0, 11.0), Align2::CENTER_CENTER, "Add videos, sound or pictures", theme::medium(13.5), p.ink);
            ui.painter().text(area.center() + vec2(0.0, 11.0), Align2::CENTER_CENTER, "New files go next to the old ones, which stay as they are", theme::sans(12.5), p.sub);
        } else {
            let mut inner = ui.new_child(egui::UiBuilder::new().id_salt("convert").max_rect(area));
            inner.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("convert").auto_shrink(false).max_height(area.height()).min_scrolled_height(area.height()).show_rows(&mut inner, LINE, all.len(), |ui, range| {
                for i in &all[range] {
                    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, LINE), Sense::click());
                    let over = r.contains_pointer();
                    list::backdrop(ui, p, rect, over, false);
                    let mid = rect.center().y;
                    let icon = match i.kind {
                        What::Video => Icon::Video,
                        What::Sound => Icon::Sound,
                        What::Picture => Icon::File,
                    };
                    icons::paint(ui.painter(), pos2(rect.left() + 12.0, mid), icon, p.sub);
                    let x = ui.interact(Rect::from_center_size(pos2(rect.right() - 12.0, mid), vec2(20.0, 20.0)), egui::Id::new(("convert-x", i.id)), Sense::click());
                    if over || x.contains_pointer() {
                        let t = w::hover_t(ui, &x, true);
                        icons::paint(ui.painter(), x.rect.center(), Icon::Close, mix(p.sub, p.ink, t));
                    }
                    if x.clicked() {
                        gone = Some(i.id);
                    }
                    let end = rect.right() - 30.0;
                    let word = |text: &str, color| ui.painter().text(pos2(end, mid), Align2::RIGHT_CENTER, text, theme::sans(12.5), color).left();
                    let to = i.to.map_or("", |t| t.name());
                    let mut hint = None;
                    let left = match &i.state {
                        State::Chosen => word(&fmt::size(i.size), p.sub),
                        State::Waiting => word(&format!("{to}, waiting"), p.sub),
                        State::Running(n) => {
                            let left = word(&format!("{n}%"), p.ink).min(end - 34.0);
                            let bar = Rect::from_min_max(pos2(left - 128.0, mid - 2.5), pos2(left - 8.0, mid + 2.5));
                            list::progress_bar(ui, p, bar, *n as f64 / 100.0, p.accent);
                            ui.painter().text(pos2(bar.left() - 10.0, mid), Align2::RIGHT_CENTER, to, theme::sans(12.5), p.sub).left()
                        }
                        State::Done(f, n) => {
                            if r.clicked() && !x.clicked() {
                                list::open_path(f);
                            }
                            hint = Some(format!("Open {}", f.file_name().unwrap_or_default().to_string_lossy()));
                            word(&format!("{to}, {} instead of {}", fmt::size(*n), fmt::size(i.size)), p.ok)
                        }
                        State::Failed(e) => {
                            hint = Some(e.clone());
                            let g = ui.painter().layout_no_wrap(e.clone(), theme::sans(12.5), p.danger);
                            if g.size().x > rect.width() * 0.6 { word("Didn't work", p.danger) } else { word(e, p.danger) }
                        }
                    };
                    let name = i.from.file_name().unwrap_or_default().to_string_lossy();
                    let (cut, _) = list::write(ui, pos2(rect.left() + 28.0, mid), left - 14.0, &name, theme::sans(13.0), p.ink);
                    if let Some(h) = hint.or_else(|| cut.then(|| name.to_string())) {
                        r.on_hover_text(h);
                    }
                }
            });
        }
        if let Some(id) = gone {
            self.converter.remove(id);
        }
        ui.allocate_rect(area, Sense::hover());
        let now = v.settings.convert;
        for k in &kinds {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(72.0, 26.0), Sense::hover());
                ui.painter().text(r.left_center(), Align2::LEFT_CENTER, if kinds.len() > 1 { k.name() } else { "Into" }, theme::sans(12.5), p.sub);
                let all = k.formats();
                let names: Vec<&str> = all.iter().map(|f| f.name()).collect();
                let at = all.iter().position(|f| *f == now.of(*k)).unwrap_or(0);
                if let Some(i) = w::segmented(ui, k.name(), &names, at, 0.0) {
                    self.eng.set(|s| s.convert.set(*k, all[i]));
                }
            });
        }
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 7.0;
            if w::button(ui, "Convert", if all.is_empty() { Kind::Soft } else { Kind::Primary }, !new.is_empty()).clicked() {
                self.converter.go(|k| now.of(k));
            }
            if w::button(ui, "Add files", if all.is_empty() { Kind::Primary } else { Kind::Soft }, self.media.is_none()).clicked() {
                self.choose_media(ui.ctx());
            }
            let running = all.iter().any(|i| matches!(i.state, State::Running(_) | State::Waiting));
            let text = if running { "Goes on when this is closed" } else { "" };
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(RichText::new(text).font(theme::sans(12.5)).color(p.sub)));
        });
        if all.iter().any(|i| matches!(i.state, State::Running(_))) {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }

    /// What the bottom bar says about it.
    pub(super) fn converting(&self) -> Option<String> {
        let all = self.converter.view();
        let part = all.iter().find_map(|i| if let State::Running(n) = i.state { Some(n) } else { None })?;
        let left = all.iter().filter(|i| i.state == State::Waiting).count();
        Some(if left > 0 { format!("Converting, {part}%, {left} more") } else { format!("Converting, {part}%") })
    }
}

/// Whether there's something to convert in a finished download, by its name.
pub(super) fn converts(name: &str) -> bool {
    convert::kind(Path::new(name)).is_some()
}
