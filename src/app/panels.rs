//! The proxy and settings pages, and small questions.

use super::*;
use crate::engine::pool::State;
use crate::engine::store::ProxyMode;
use crate::install;

impl App {
    pub(super) fn questions(&mut self, ctx: &egui::Context, p: &Palette, v: &View, lists: &[cards::Cards; 3]) {
        if let (Some(secs), Some(power)) = (v.power_in, v.power) {
            let r = w::modal("power", ctx).show(ctx, |ui| {
                ui.set_width(330.0);
                let sleep = power == Power::Sleep;
                ui.heading(format!("{} in {secs} s", if sleep { "Going to sleep" } else { "Shutting down" }));
                ui.add_space(2.0);
                let failed = v.rows.iter().filter(|r| r.status == Status::Failed).count() + lists.iter().map(|b| b.failed()).sum::<usize>();
                let note = if failed > 0 { format!(", but {failed} failed") } else { String::new() };
                ui.label(RichText::new(format!("The downloads have finished{note}.")).color(p.sub));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if w::button(ui, if sleep { "Sleep now" } else { "Shut down now" }, Kind::Primary, true).clicked() {
                        self.eng.power_now();
                    }
                    w::button(ui, "Cancel", Kind::Soft, true).clicked()
                })
                .inner
            });
            if r.inner || r.should_close() {
                self.eng.set_power(None);
            }
        }
        if let Some(gone) = self.removing.clone() {
            let r = w::modal("remove", ctx).show(ctx, |ui| {
                ui.set_width(330.0);
                ui.heading(gone.question);
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(&gone.name).color(p.sub)).truncate());
                let lost = format!("{} of unfinished files will be deleted.", fmt::size(gone.lost));
                let kept = if gone.kept == 1 { "The finished file stays in its folder.".into() } else { format!("The {} finished files stay in their folder.", gone.kept) };
                for (_, text) in [(gone.lost > 0, lost), (gone.kept > 0, kept)].into_iter().filter(|(say, _)| *say) {
                    ui.label(RichText::new(text).color(p.sub));
                }
                if let Some(on) = gone.files {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new("Delete its files as well").color(p.ink)).selectable(false).sense(Sense::click()));
                        if w::check(ui, on).clicked() | label(ui).clicked() {
                            if let Some(r) = &mut self.removing {
                                r.files = Some(!on);
                            }
                        }
                    });
                }
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let yes = w::button(ui, if gone.anew { "Start over" } else if gone.files == Some(true) { "Delete" } else { "Remove" }, Kind::Danger, true).clicked();
                    if yes {
                        match gone.side {
                            _ if gone.anew => self.files.restart(&gone.ids),
                            Side::Torrents => self.torrents.remove_with(&gone.ids, gone.files == Some(true)),
                            Side::Mega => self.eng.remove(&gone.ids),
                            side => self.keeper(side).remove(&gone.ids),
                        }
                    }
                    yes | w::button(ui, "Keep", Kind::Soft, true).clicked()
                })
                .inner
            });
            if r.inner || r.should_close() {
                self.removing = None;
            }
        }
        if let Some(n) = &v.notice {
            let r = w::modal("notice", ctx).show(ctx, |ui| {
                ui.set_width(330.0);
                ui.label(n);
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| w::button(ui, "OK", Kind::Primary, true).clicked()).inner
            });
            if r.inner || r.should_close() {
                self.eng.dismiss_notice();
            }
        }
    }

    pub(super) fn proxies(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let note = if v.finder.running { format!("checked {} of {}", v.finder.tested, v.finder.total) } else { String::new() };
        header(ui, p, "Proxies for MEGA", &note);
        let modes = [ProxyMode::Auto, ProxyMode::Always, ProxyMode::Off];
        let at = modes.iter().position(|m| *m == v.settings.proxy_mode).unwrap_or(0);
        if let Some(i) = w::segmented(ui, "proxy-mode", &["Automatic", "Proxies only", "Off"], at, ui.available_width()) {
            self.eng.set(|s| s.proxy_mode = modes[i]);
        }
        ui.add_space(9.0);
        ui.label(RichText::new(match v.settings.proxy_mode {
            ProxyMode::Auto => "Your own connection and proxies together. At MEGA's limit, the proxies carry on alone. Other downloads never use them",
            ProxyMode::Always => "MEGA never downloads over your own connection. Everything else always does",
            ProxyMode::Off => "Waits for MEGA's limit to reset instead of using proxies",
        }).small().color(p.sub));

        let count = |s: State| v.proxies.iter().filter(|x| x.state == s).count();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 82.0), Sense::hover());
        for (i, (n, label)) in [(count(State::Good), "Working"), (count(State::Ready), "To try"), (count(State::Limited), "At their own limit")].into_iter().enumerate() {
            let x = rect.left() + i as f32 * (rect.width() / 3.0).min(190.0);
            w::on_baseline(ui.painter(), pos2(x - 1.0, rect.top() + 46.0), &n.to_string(), theme::semibold(34.0), if n > 0 { p.ink } else { p.faint });
            w::on_baseline(ui.painter(), pos2(x, rect.top() + 65.0), label, theme::sans(12.5), p.sub);
        }
        let can = !v.finder.running && v.rows.iter().any(|r| r.status == Status::Active);
        let at = Rect::from_min_max(pos2(rect.right() - 110.0, rect.top() + 20.0), pos2(rect.right(), rect.top() + 48.0));
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(Layout::right_to_left(Align::Center)));
        let r = w::button(&mut slot, if v.finder.running { "Looking…" } else { "Find more" }, Kind::Soft, can);
        if r.clicked() {
            self.eng.find_proxies();
        }
        if !can && !v.finder.running {
            r.on_hover_text("Proxies are tested with a real file, so this needs a running download");
        }

        w::hairline(ui);
        let rows: Vec<_> = v.proxies.iter().filter(|x| x.state != State::Down).collect();
        if rows.is_empty() {
            let c = ui.available_rect_before_wrap().center();
            ui.painter().text(c - vec2(0.0, 12.0), Align2::CENTER_CENTER, "No proxies yet", theme::medium(14.0), p.ink);
            ui.painter().text(c + vec2(0.0, 10.0), Align2::CENTER_CENTER, "Demuse finds and tests them by itself when they're needed", theme::sans(12.5), p.sub);
            return;
        }
        egui::ScrollArea::vertical().id_salt("proxies").auto_shrink(false).show_rows(ui, 24.0, rows.len(), |ui, range| {
            for x in &rows[range] {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                let r = ui.interact(rect, egui::Id::new(("proxy", x.addr)), Sense::click());
                egui::Popup::context_menu(&r).frame(w::menu_frame(p)).show(|ui| {
                    ui.set_width(150.0);
                    if w::menu_item(ui, "Copy address", Mark::None) {
                        ui.ctx().copy_text(x.addr.to_string());
                    }
                });
                let y = rect.center().y;
                let put = |x: f32, a: Align2, s: String, c: Color32| {
                    ui.painter().text(pos2(x, y), a, s, theme::mono(11.0), c);
                };
                let dot = match x.state {
                    State::Good => p.ok,
                    State::Limited => p.warn,
                    _ => p.track,
                };
                ui.painter().circle_filled(pos2(rect.left() + 3.5, y), 3.0, dot);
                put(rect.left() + 15.0, Align2::LEFT_CENTER, x.addr.to_string(), if x.state == State::Good { p.ink } else { p.sub });
                let word = match x.state {
                    State::Good if x.conns == 1 => "1 connection".into(),
                    State::Good if x.conns > 0 => format!("{} connections", x.conns),
                    State::Good => "ready".into(),
                    State::Ready if x.conns > 0 => "trying".into(),
                    State::Ready => "to try".into(),
                    State::Limited => x.wait.map(|s| format!("resets in {}", fmt::time(s))).unwrap_or("at its limit".into()),
                    State::Down => String::new(),
                };
                put(rect.left() + rect.width() * 0.45, Align2::LEFT_CENTER, word, p.sub);
                if x.speed > 512.0 {
                    put(rect.right() - 86.0, Align2::RIGHT_CENTER, fmt::speed(x.speed), p.ink);
                }
                if x.bytes > 0 {
                    put(rect.right() - 6.0, Align2::RIGHT_CENTER, fmt::size(x.bytes), p.sub);
                }
            }
        });
    }

    pub(super) fn settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        header(ui, p, "Settings", concat!("demuse ", env!("CARGO_PKG_VERSION")));
        let s = &v.settings;
        let auto = install::autostart();
        egui::ScrollArea::vertical().id_salt("settings").auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(ui.available_width() - 12.0); // the scroll bar's
            group(ui, p, "Downloads");
            setting(ui, p, "Save to", &s.file_dest.display().to_string(), |ui| {
                if w::button(ui, "Change", Kind::Soft, self.folder_choice.is_none()).clicked() {
                    self.choose_folder(ui.ctx(), &s.file_dest, Folder::File);
                }
            });
            setting(ui, p, "Files at the same time", "", |ui| {
                if let Some(n) = stepper(ui, p, s.max_downloads, 1, 10, 1) {
                    self.eng.set(|s| s.max_downloads = n);
                }
            });
            setting(ui, p, "Connections per file", "Where a site allows several", |ui| {
                if let Some(n) = stepper(ui, p, s.conns_per_download, 1, 16, 1) {
                    self.eng.set(|s| s.conns_per_download = n);
                }
            });
            setting(ui, p, "Extract archives automatically", "For every list. An archive is deleted once all of it came out, and 3 GB always stay free", |ui| {
                if w::switch(ui, s.extract).clicked() {
                    self.eng.set(|s| s.extract = !s.extract);
                }
            });
            self.torrent_settings(ui, p, v);
            group(ui, p, "Videos");
            setting(ui, p, "Save to", &s.video_dest.display().to_string(), |ui| {
                if w::button(ui, "Change", Kind::Soft, self.folder_choice.is_none()).clicked() {
                    self.choose_folder(ui.ctx(), &s.video_dest, Folder::Video);
                }
            });
            setting(ui, p, "Videos at the same time", "", |ui| {
                if let Some(n) = stepper(ui, p, s.max_videos, 1, 6, 1) {
                    self.eng.set(|s| s.max_videos = n);
                }
            });
            setting(ui, p, "Files that play everywhere", "Picks H.264 up to 1080p. Off: whatever looks best, for modern players", |ui| {
                if w::switch(ui, s.video_common).clicked() {
                    self.eng.set(|s| s.video_common = !s.video_common);
                }
            });
            group(ui, p, "MEGA");
            setting(ui, p, "Save to", &s.dest.display().to_string(), |ui| {
                if w::button(ui, "Change", Kind::Soft, self.folder_choice.is_none()).clicked() {
                    self.choose_folder(ui.ctx(), &s.dest, Folder::Mega);
                }
            });
            setting(ui, p, "Completed folder", "Finished files from a folder link move into “Completed”", |ui| {
                if w::switch(ui, s.completed_folder).clicked() {
                    self.eng.set(|s| s.completed_folder = !s.completed_folder);
                }
            });
            setting(ui, p, "Files at the same time", "", |ui| {
                if let Some(n) = stepper(ui, p, s.max_files, 1, 10, 1) {
                    self.eng.set(|s| s.max_files = n);
                }
            });
            setting(ui, p, "Connections per file", "On your own connection", |ui| {
                if let Some(n) = stepper(ui, p, s.conns_per_file, 1, 16, 1) {
                    self.eng.set(|s| s.conns_per_file = n);
                }
            });
            setting(ui, p, "Proxy connections", "In total, over all proxies", |ui| {
                if let Some(n) = stepper(ui, p, s.proxy_conns, 8, 128, 8) {
                    self.eng.set(|s| s.proxy_conns = n);
                }
            });
            group(ui, p, "Demuse");
            setting(ui, p, "Use my browser's login", "Only for sites that ask for one, such as Instagram or private Drive files", |ui| {
                if w::switch(ui, s.login).clicked() {
                    self.eng.set(|s| s.login = !s.login);
                }
                if !s.login {
                    return;
                }
                ui.add_space(6.0);
                let now = self.browser_name(&s.browser);
                let all = self.browsers.clone().unwrap_or_default();
                if all.is_empty() {
                    ui.label(RichText::new("No browser found").color(p.warn));
                    return;
                }
                let r = vpicker::drop_down(ui, &now);
                w::menu(&r, 150.0, false, |ui| {
                    for b in &all {
                        if w::menu_item(ui, b.name, if b.name == now { Mark::Tick } else { Mark::None }) {
                            self.eng.set(|s| s.browser = b.key.into());
                        }
                    }
                });
            });
            setting(ui, p, "Close to the tray", "The X hides the window and downloads carry on. Quit from the tray icon", |ui| {
                if w::switch(ui, s.tray).clicked() {
                    self.eng.set(|s| s.tray = !s.tray);
                }
            });
            let mut change = None;
            setting(ui, p, "Start with the computer", "When you log in", |ui| {
                if w::switch(ui, auto).clicked() {
                    change = Some((!auto, s.start_hidden));
                }
            });
            if auto {
                setting(ui, p, "Start minimized", "Only the tray icon shows when it starts by itself", |ui| {
                    if w::switch(ui, s.start_hidden).clicked() {
                        change = Some((true, !s.start_hidden));
                        self.eng.set(|s| s.start_hidden = !s.start_hidden);
                    }
                });
            }
            if let Some((on, hidden)) = change {
                if let Err(e) = install::set_autostart(on, hidden) {
                    self.eng.notify(format!("Can't change what starts at login: {e}"));
                }
            }
            setting(ui, p, "Theme", "", |ui| {
                let at = ThemeChoice::ALL.iter().position(|t| *t == ThemeChoice::from_key(&s.theme)).unwrap_or(0);
                if let Some(i) = w::segmented(ui, "theme", &["Dark", "Light", "System"], at, 0.0) {
                    self.eng.set(|s| s.theme = ThemeChoice::ALL[i].key().into());
                }
            });
            setting(ui, p, "Accent", "", |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let now = theme::accent(&s.skin);
                for (key, name, _) in theme::ACCENTS.iter().rev() {
                    let c = theme::accent(key);
                    let (rect, r) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                    w::hover_t(ui, &r, true);
                    ui.painter().circle_filled(rect.center(), 6.5, c);
                    if c == now {
                        ui.painter().circle_stroke(rect.center(), 9.5, Stroke::new(1.5, p.ink));
                    }
                    if r.on_hover_text(*name).clicked() {
                        self.eng.set(|s| s.skin = key.to_string());
                    }
                }
            });
        });
    }
}

/// The name of a few settings that belong together.
pub(super) fn group(ui: &mut Ui, p: &Palette, name: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    ui.painter().text(rect.left_bottom() - vec2(0.0, 6.0), Align2::LEFT_BOTTOM, name, theme::semibold(13.0), p.accent);
}

/// One line of the settings page: a name, what it does, its control.
pub(super) fn setting(ui: &mut Ui, p: &Palette, name: &str, about: &str, control: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
    let mut slot = ui.new_child(egui::UiBuilder::new().id_salt((name, rect.top() as i32)).max_rect(rect).layout(Layout::right_to_left(Align::Center)));
    control(&mut slot);
    let room = (slot.min_rect().left() - rect.left() - 16.0).max(60.0);
    let y = rect.center().y;
    let line = |dy: f32, text: &str, font: egui::FontId, color: Color32| {
        let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(rect.left(), y + dy - g.size().y / 2.0), g, color);
    };
    if about.is_empty() {
        line(0.0, name, theme::sans(13.5), p.ink);
    } else {
        line(-8.5, name, theme::sans(13.5), p.ink);
        line(9.5, about, theme::sans(12.0), p.sub);
    }
}

/// Minus, number, plus, in one sunken tray.
pub(super) fn stepper(ui: &mut Ui, p: &Palette, n: usize, min: usize, max: usize, step: usize) -> Option<usize> {
    let (rect, _) = ui.allocate_exact_size(vec2(92.0, 28.0), Sense::hover());
    ui.painter().rect_filled(rect, 8, p.sunken);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, n, theme::sans(12.5), p.ink);
    let mut out = None;
    for (plus, x, can) in [(false, rect.left() + 14.0, n > min), (true, rect.right() - 14.0, n < max)] {
        let b = Rect::from_center_size(pos2(x, rect.center().y), vec2(24.0, 24.0));
        let r = ui.interact(b, ui.id().with(plus), if can { Sense::click() } else { Sense::hover() });
        let t = w::hover_t(ui, &r, can);
        ui.painter().rect_filled(b, 6, p.pill.gamma_multiply(t));
        let s = Stroke::new(1.4, if can { mix(p.sub, p.ink, t) } else { p.track });
        ui.painter().hline(x - 4.0..=x + 4.0, b.center().y, s);
        if plus {
            ui.painter().vline(x, b.center().y - 4.0..=b.center().y + 4.0, s);
        }
        if r.clicked() {
            out = Some(if plus { (n + step).min(max) } else { n.saturating_sub(step).max(min) });
        }
    }
    out
}
