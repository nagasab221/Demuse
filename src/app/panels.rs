//! The settings, the tools' dialogs, and small questions.

use super::*;
use crate::engine::pool::State;
use crate::engine::store::{OwnProxy, ProxyMode};
use crate::install;
use crate::net;

/// How a test of the user's own proxy went.
#[derive(Default, Clone, PartialEq)]
pub(super) enum Tried {
    #[default]
    No,
    Now,
    Well(u64),
    Badly(String),
}

/// The settings' section about them.
pub(super) const PROXIES: usize = 5;

impl App {
    pub(super) fn questions(&mut self, ctx: &egui::Context, p: &Palette, v: &View, lists: &[cards::Cards; 4]) {
        if let (Some(secs), Some(power)) = (v.power_in, v.power) {
            let r = w::modal("power", ctx).show(ctx, |ui| {
                ui.set_width(330.0);
                let (soon, now) = power.soon();
                ui.heading(format!("{soon} in {secs} s"));
                ui.add_space(2.0);
                let failed = lists.iter().map(|b| b.failed()).sum::<usize>();
                let note = if failed > 0 { format!(", but {failed} failed") } else { String::new() };
                ui.label(RichText::new(format!("The downloads have finished{note}.")).color(p.sub));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if w::button(ui, now, Kind::Primary, true).clicked() {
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
                ui.add(egui::Label::new(RichText::new(theme::in_order(&gone.name)).color(p.sub)).truncate());
                let trash = !gone.trash.is_empty();
                let lost = format!("{} of unfinished files will be deleted.", fmt::size(gone.lost));
                let kept = if gone.kept == 1 { "The finished file stays in its folder.".into() } else { format!("The {} finished files stay in their folder.", gone.kept) };
                for (_, text) in [(gone.lost > 0, lost), (gone.kept > 0, kept)].into_iter().filter(|(say, _)| *say) {
                    ui.label(RichText::new(text).color(p.sub));
                }
                if let Some(on) = gone.files {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let label = |ui: &mut Ui| ui.add(egui::Label::new(RichText::new(if gone.gone.iter().all(|g| g.0 == Side::Torrents) { "Delete its files as well" } else { "Delete the torrents' files as well" }).color(p.ink)).selectable(false).sense(Sense::click()));
                        if w::check(ui, on).clicked() | label(ui).clicked() {
                            if let Some(r) = &mut self.removing {
                                r.files = Some(!on);
                            }
                        }
                    });
                }
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let yes = w::button(ui, if trash { crate::sys::TO_TRASH } else if gone.anew { "Start over" } else if gone.files == Some(true) { "Delete" } else { "Remove" }, Kind::Danger, true).clicked();
                    if yes && trash {
                        self.trash(gone.trash.clone());
                    } else if yes {
                        for (side, ids) in &gone.gone {
                            match side {
                                _ if gone.anew => self.files.restart(ids),
                                Side::Torrents => self.torrents.remove_with(ids, gone.files == Some(true)),
                                side => self.keeper(*side).remove(ids),
                            }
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

    /// What to do once everything has finished.
    pub(super) fn after(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        header(ui, p, "When everything has finished", "");
        ui.label(RichText::new("Happens once, when the whole list is done. Then it switches itself off.").color(p.sub));
        ui.add_space(12.0);
        self.after_choice(ui, v, ui.available_width());
        if v.power == Some(Power::Command) {
            ui.add_space(10.0);
            let mut line = v.settings.after_command.clone();
            let r = w::field(ui, "after-command", &mut line, "A command, as in a terminal", ui.available_width());
            if r.changed() {
                self.eng.set(|s| s.after_command = line);
            }
            ui.add_space(12.0);
        }
        ui.add_space(14.0);
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| if w::button(ui, "Done", Kind::Primary, true).clicked() {
            self.tool = None;
            if v.power == Some(Power::Command) && v.settings.after_command.trim().is_empty() {
                self.eng.set_power(None);
            }
        });
    }

    fn after_choice(&mut self, ui: &mut Ui, v: &View, width: f32) {
        // It would switch itself off again at once.
        if v.power.is_none() && self.eng.brief().files + self.vids.brief().3 + self.files.brief().3 + self.torrents.brief().3 == 0 {
            ui.label(RichText::new("Nothing to wait for right now").font(theme::sans(12.5)).color(w::pal(ui).sub));
            return;
        }
        let r = w::drop_down(ui, v.power.map_or("Do nothing", Power::name), width);
        w::menu(&r, width.max(150.0) - 6.0, false, |ui| {
            for to in std::iter::once(None).chain(Power::ALL.into_iter().filter(|x| x.possible()).map(Some)) {
                if w::menu_item(ui, to.map_or("Do nothing", Power::name), if v.power == to { Mark::Tick } else { Mark::None }) {
                    self.eng.set_power(to);
                    if to == Some(Power::Command) {
                        // It still has to be typed.
                        self.tool = Some(Tool::After);
                    }
                }
            }
        });
    }

    /// The folder where one kind of download goes.
    pub(super) fn save_to(&mut self, ui: &mut Ui, p: &Palette, at: &std::path::Path, what: Folder) {
        setting(ui, p, "Save to", &short_path(at), |ui| {
            if w::button(ui, "Change", Kind::Soft, self.folder_choice.is_none()).clicked() {
                self.choose_folder(ui.ctx(), at, what);
            }
        });
    }

    pub(super) fn settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        if self.section != PROXIES {
            self.keep_proxy();
        }
        const SECTIONS: [&str; 7] = ["General", "Downloads", "Torrents", "Videos", "MEGA", "Proxies", "Appearance"];
        egui::Panel::left("sections").exact_size(150.0).resizable(false).frame(egui::Frame::NONE.fill(p.bar)).show_separator_line(false).show(ui, |ui| {
            let bar = ui.max_rect();
            ui.painter().vline(bar.right() - 0.5, bar.y_range(), Stroke::new(1.0, p.line));
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(7.0);
            for (i, name) in SECTIONS.iter().enumerate() {
                let (rect, r) = ui.allocate_exact_size(vec2(bar.width() - 1.0, 28.0), Sense::click());
                let on = self.section == i;
                let t = w::hover_t(ui, &r, !on);
                list::backdrop(ui, p, rect.shrink2(vec2(6.0, 0.5)), r.hovered(), on);
                ui.painter().text(pos2(rect.left() + 16.0, rect.center().y), Align2::LEFT_CENTER, name, if on { theme::medium(13.0) } else { theme::sans(13.0) }, if on { p.ink } else { mix(p.sub, p.ink, t) });
                if r.clicked() {
                    self.section = i;
                }
            }
            ui.painter().text(pos2(bar.left() + 16.0, bar.bottom() - 16.0), Align2::LEFT_CENTER, concat!("Demuse ", env!("CARGO_PKG_VERSION")), theme::sans(12.0), p.faint);
        });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && ui.memory(|m| m.focused()).is_none() && !self.covered() {
            self.go_to(Page::List);
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(p.card).inner_margin(egui::Margin { left: 24, right: 0, top: 0, bottom: 0 })).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt(("settings", self.section)).auto_shrink(false).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_max_width((ui.available_width() - 24.0).min(640.0));
                match self.section {
                    0 => self.general_settings(ui, p, v),
                    1 => self.download_settings(ui, p, v),
                    2 => self.torrent_settings(ui, p, v),
                    3 => self.video_settings(ui, p, v),
                    4 => self.mega_settings(ui, p, v),
                    PROXIES => self.proxy_settings(ui, p, v),
                    _ => self.look_settings(ui, p, v),
                }
                ui.add_space(20.0);
            });
        });
    }

    fn download_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        group(ui, p, "Downloads");
        self.save_to(ui, p, &s.file_dest, Folder::File);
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
        group(ui, p, "Afterwards");
        setting(ui, p, "Extract archives", "Of every type. An archive is deleted once all of it came out, and 3 GB always stay free", |ui| {
            if w::switch(ui, s.extract).clicked() {
                self.eng.set(|s| s.extract = !s.extract);
            }
        });
        setting(ui, p, "When everything has finished", "Once, then it switches itself off", |ui| self.after_choice(ui, v, 140.0));
    }

    /// Everything about proxies, in one place.
    fn proxy_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        let at = match (s.own_proxy.on, s.proxy_mode) {
            (true, _) => 2,
            (_, ProxyMode::Off) => 0,
            _ => 1,
        };
        group(ui, p, "Proxies");
        let about = match at {
            0 => "Everything uses your own connection. At MEGA's limit, its downloads wait until that resets.",
            1 => "Demuse finds free proxies and tests them by itself. Smart only works for MEGA and torrents. Files and videos always use your own connection.",
            _ => "One proxy of your own, for everything that Demuse downloads.",
        };
        let g = ui.painter().layout(about.into(), theme::sans(12.5), p.sub, ui.available_width() - 2.0 * IN);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 59.0 + g.size().y), Sense::hover());
        in_box(ui, p, rect);
        let mut slot = ui.new_child(egui::UiBuilder::new().id_salt("proxies").max_rect(rect.shrink2(vec2(IN, 12.0))));
        ui.painter().galley(rect.left_top() + vec2(IN, 47.0), g, p.sub);
        if let Some(i) = w::segmented(&mut slot, "proxies", &["Off", "Smart", "Manual"], at, 0.0) {
            self.keep_proxy();
            self.eng.set(|s| {
                if s.proxy_mode != ProxyMode::Off {
                    s.proxy_alone = s.proxy_mode == ProxyMode::Always;
                }
                s.own_proxy.on = i == 2;
                match i {
                    0 => s.proxy_mode = ProxyMode::Off,
                    1 => s.proxy_mode = if s.proxy_alone { ProxyMode::Always } else { ProxyMode::Auto },
                    _ => {}
                }
            });
        }
        match at {
            1 => self.smart_proxies(ui, p, v),
            2 => self.manual_proxy(ui, p, v),
            _ => {}
        }
    }

    fn smart_proxies(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        let alone = s.proxy_mode == ProxyMode::Always;
        setting(ui, p, "Use them", if alone { "MEGA and torrents never download over your own connection" } else { "Fastest. At MEGA's limit, the proxies carry on alone" }, |ui| {
            if let Some(i) = w::segmented(ui, "proxy-mode", &["With my connection", "Alone"], alone as usize, 0.0) {
                self.eng.set(|s| (s.proxy_mode, s.proxy_alone) = (if i == 1 { ProxyMode::Always } else { ProxyMode::Auto }, i == 1));
            }
        });
        setting(ui, p, "For torrents too", "Helps if your provider slows them down, but doesn't hide you. Never for private torrents", |ui| {
            if w::switch(ui, s.proxy_torrents).clicked() {
                self.eng.set(|s| s.proxy_torrents = !s.proxy_torrents);
            }
        });
        setting(ui, p, "Connections", "In total, over all proxies", |ui| {
            if let Some(n) = stepper(ui, p, s.proxy_conns, 8, 128, 8) {
                self.eng.set(|s| s.proxy_conns = n);
            }
        });

        let count = |s: State| v.proxies.iter().filter(|x| x.state == s).count();
        ui.add_space(12.0);
        new_box(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::hover());
        in_box(ui, p, rect);
        let rect = rect.shrink2(vec2(IN, 0.0));
        for (i, (n, label)) in [(count(State::Good), "Working"), (count(State::Ready), "To try"), (count(State::Limited), "At MEGA's limit")].into_iter().enumerate() {
            let x = rect.left() + i as f32 * (rect.width() / 4.5).min(130.0);
            w::on_baseline(ui.painter(), pos2(x - 1.0, rect.top() + 38.0), &n.to_string(), theme::semibold(25.0), if n > 0 { p.ink } else { p.faint });
            w::on_baseline(ui.painter(), pos2(x, rect.top() + 56.0), label, theme::sans(12.5), p.sub);
        }
        let can = !v.finder.running && v.can_find;
        let at = Rect::from_min_max(pos2(rect.right() - 220.0, rect.top() + 18.0), pos2(rect.right(), rect.top() + 44.0));
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(Layout::right_to_left(Align::Center)));
        slot.spacing_mut().item_spacing.x = 10.0;
        let r = w::button(&mut slot, "Find more", Kind::Soft, can);
        if r.clicked() {
            self.eng.find_proxies();
        }
        if v.finder.running {
            slot.label(RichText::new(if v.finder.total > 0 { format!("Checked {} of {}", list::thousands(v.finder.tested), list::thousands(v.finder.total)) } else { "Looking".into() }).font(theme::sans(12.5)).color(p.sub));
        } else if !can {
            r.on_hover_text("Proxies are tested with what's downloading, so MEGA or a torrent has to be on its way");
        }
        let rows: Vec<_> = v.proxies.iter().filter(|x| x.state != State::Down).collect();
        if rows.is_empty() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
            in_box(ui, p, rect);
            ui.painter().text(rect.left_center() + vec2(IN, 0.0), Align2::LEFT_CENTER, "No proxies yet. Demuse looks for them when they're needed.", theme::sans(12.5), p.sub);
            return;
        }
        let last = rows.len() - 1;
        for (i, x) in rows.into_iter().enumerate() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), if i == 0 || i == last { 28.0 } else { 24.0 }), Sense::hover());
            in_box(ui, p, rect);
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let rect = rect.shrink2(vec2(IN, 0.0));
            let r = ui.interact(rect, egui::Id::new(("proxy", x.addr)), Sense::click());
            egui::Popup::context_menu(&r).frame(w::menu_frame(p)).show(|ui| {
                ui.set_width(150.0);
                if w::menu_item(ui, "Copy address", Mark::None) {
                    ui.ctx().copy_text(x.addr.to_string());
                }
            });
            let y = rect.center().y;
            let put = |x: f32, a: Align2, s: &str, c: Color32| ui.painter().text(pos2(x, y), a, s, theme::sans(12.5), c);
            let dot = match x.state {
                State::Good => p.ok,
                State::Limited => p.warn,
                _ => p.track,
            };
            ui.painter().circle_filled(pos2(rect.left() + 3.5, y), 3.0, dot);
            put(rect.left() + 15.0, Align2::LEFT_CENTER, &x.addr.to_string(), if x.state == State::Good { p.ink } else { p.sub });
            let word = match x.state {
                State::Good if x.conns == 1 => "1 connection".into(),
                State::Good if x.conns > 0 => format!("{} connections", x.conns),
                State::Good => "Ready".into(),
                State::Ready if x.conns > 0 => "Trying".into(),
                State::Ready => "To try".into(),
                State::Limited => x.wait.map(|s| format!("Resets in {}", fmt::time(s))).unwrap_or("At its limit".into()),
                State::Down => String::new(),
            };
            let on = |part: f32| rect.left() + rect.width() * part;
            put(on(0.39), Align2::LEFT_CENTER, &word, p.sub);
            put(on(0.6), Align2::LEFT_CENTER, match (x.mega, x.torrents) {
                (true, true) => "MEGA, torrents",
                (false, true) => "Torrents",
                _ => "MEGA",
            }, p.sub);
            if x.speed > 512.0 {
                put(rect.right() - 84.0, Align2::RIGHT_CENTER, &fmt::speed(x.speed), p.ink);
            }
            if x.bytes > 0 {
                put(rect.right() - 6.0, Align2::RIGHT_CENTER, &fmt::size(x.bytes), p.sub);
            }
        }
    }

    /// The user's own proxy. What's typed counts once it's complete.
    fn manual_proxy(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let mut o = self.own_proxy.clone().unwrap_or_else(|| v.settings.own_proxy.clone());
        let old = o.clone();
        let mut done = false;
        let good = net::Own::read(&o.at).is_some();
        setting(ui, p, "Kind", "", |ui| {
            if let Some(i) = w::segmented(ui, "own-proxy", &["HTTP", "SOCKS5"], o.socks as usize, 0.0) {
                (o.socks, done) = (i == 1, true);
            }
        });
        setting(ui, p, "Address", match () {
            _ if o.at.trim().is_empty() => "Until there's one, your own connection is used",
            _ if good => "",
            _ => "Has to look like proxy.example.com:1080",
        }, |ui| {
            done |= w::field(ui, "proxy-at", &mut o.at, "proxy.example.com:1080", 248.0).lost_focus();
        });
        setting(ui, p, "Name and password", "If it asks for them", |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            done |= w::secret(ui, "proxy-password", &mut o.password, "Password", 120.0).lost_focus();
            done |= w::field(ui, "proxy-name", &mut o.name, "Name", 120.0).lost_focus();
        });
        setting(ui, p, "Torrents as well", if o.socks { "" } else { "Few HTTP proxies let them through" }, |ui| {
            if w::switch(ui, o.torrents).clicked() {
                (o.torrents, done) = (!o.torrents, true);
            }
        });
        let tried = self.proxy_test.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let (says, color) = match &tried {
            Tried::No => (String::new(), p.sub),
            Tried::Now => ("Trying…".into(), p.sub),
            Tried::Well(ms) => (format!("It works, and answers in {ms} ms"), p.ok),
            Tried::Badly(e) => (e.clone(), p.danger),
        };
        setting(ui, p, "Test it", "", |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if w::button(ui, "Test", Kind::Soft, good && tried != Tried::Now).clicked() {
                done = true;
                self.try_proxy(ui.ctx(), &o);
            }
            ui.label(RichText::new(says).font(theme::sans(12.5)).color(color));
        });
        if o != old {
            if self.proxy_test.lock().is_ok_and(|t| *t != Tried::Now) {
                *self.proxy_test.lock().unwrap_or_else(|p| p.into_inner()) = Tried::No;
            }
            self.own_proxy = Some(o);
        }
        if done {
            self.keep_proxy();
        }
    }

    /// Goes on with what was typed about the proxy.
    pub(super) fn keep_proxy(&mut self) {
        if let Some(o) = self.own_proxy.take() {
            self.eng.set(|s| s.own_proxy = o);
        }
    }

    fn try_proxy(&self, ctx: &egui::Context, o: &OwnProxy) {
        let Some(own) = o.own() else { return };
        let (to, ctx) = (self.proxy_test.clone(), ctx.clone());
        *to.lock().unwrap_or_else(|p| p.into_inner()) = Tried::Now;
        crate::engine::spawn("proxy-test", move || {
            let quit = std::sync::atomic::AtomicBool::new(false);
            let r = own.test(net::Patience { cancel: &quit, connect: Duration::from_secs(8), stall: Duration::from_secs(12) });
            *to.lock().unwrap_or_else(|p| p.into_inner()) = match r {
                Ok(t) => Tried::Well(t.as_millis() as u64),
                Err(net::NetError::Own(s)) => Tried::Badly(s.into()),
                Err(_) => Tried::Badly("It answers, but nothing comes through".into()),
            };
            ctx.request_repaint();
        });
    }

    fn video_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        group(ui, p, "Videos");
        self.save_to(ui, p, &s.video_dest, Folder::Video);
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
    }

    fn mega_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        group(ui, p, "MEGA");
        self.save_to(ui, p, &s.dest, Folder::Mega);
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
    }

    fn general_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        let auto = install::autostart();
        group(ui, p, "Demuse");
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
        group(ui, p, "Updates");
        self.update_settings(ui, p, s.updates);
        group(ui, p, "List");
        setting(ui, p, "Take finished downloads off", "Only off the list, their files stay. “Keep on the list” in the menu makes exceptions", |ui| {
            const AFTER: [(u32, &str); 5] = [(0, "Never"), (1, "After a day"), (7, "After a week"), (30, "After a month"), (90, "After 3 months")];
            let now = AFTER.iter().find(|a| a.0 == s.tidy_days).map_or(format!("After {} days", s.tidy_days), |a| a.1.into());
            let r = w::drop_down(ui, &now, 130.0);
            w::menu(&r, 124.0, false, |ui| {
                for (days, name) in AFTER {
                    if w::menu_item(ui, name, if days == s.tidy_days { Mark::Tick } else { Mark::None }) {
                        self.eng.set(|s| s.tidy_days = days);
                    }
                }
            });
        });
        group(ui, p, "Logins");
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
            let r = w::drop_down(ui, &now, 0.0);
            w::menu(&r, 150.0, false, |ui| {
                for b in &all {
                    if w::menu_item(ui, b.name, if b.name == now { Mark::Tick } else { Mark::None }) {
                        self.eng.set(|s| s.browser = b.key.into());
                    }
                }
            });
        });
    }

    fn look_settings(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        let s = &v.settings;
        group(ui, p, "Appearance");
        setting(ui, p, "Theme", "", |ui| {
            let at = ThemeChoice::ALL.iter().position(|t| *t == ThemeChoice::from_key(&s.theme)).unwrap_or(0);
            if let Some(i) = w::segmented(ui, "theme", &["Dark", "Light", "System"], at, 0.0) {
                self.eng.set(|s| s.theme = ThemeChoice::ALL[i].key().into());
            }
        });
        setting(ui, p, "Size", "Also with Ctrl and +, − or 0", |ui| {
            let r = w::drop_down(ui, &format!("{} %", s.zoom), 90.0);
            w::menu(&r, 84.0, false, |ui| {
                for n in SIZES {
                    if w::menu_item(ui, &format!("{n} %"), if n == s.zoom { Mark::Tick } else { Mark::None }) {
                        self.eng.set(|s| s.zoom = n);
                    }
                }
            });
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
    }
}

/// The name of a few settings that belong together.
pub(super) fn group(ui: &mut Ui, p: &Palette, name: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    ui.painter().text(rect.left_bottom() + vec2(2.0, -8.0), Align2::LEFT_BOTTOM, name, theme::semibold(13.5), p.ink);
    new_box(ui);
}

/// How far from its edge what's in a box begins.
const IN: f32 = 13.0;

/// What comes next goes into a box of its own.
fn new_box(ui: &Ui) {
    ui.data_mut(|d| d.remove::<(egui::layers::ShapeIdx, Rect)>(egui::Id::new("box")));
}

/// Makes the box around the settings before go on around `rect`, or begins one
/// there. Call it before drawing into `rect`.
fn in_box(ui: &Ui, p: &Palette, rect: Rect) {
    let id = egui::Id::new("box");
    let before: Option<(egui::layers::ShapeIdx, Rect)> = ui.data(|d| d.get_temp(id));
    // It's drawn first, though its size is only known in the end.
    let (at, all) = before.map_or_else(|| (ui.painter().add(egui::Shape::Noop), rect), |(at, b)| (at, b.union(rect)));
    ui.painter().set(at, egui::epaint::RectShape::filled(all, 9, p.boxed()));
    if before.is_some() {
        ui.painter().hline(rect.left() + IN..=rect.right() - IN, rect.top() + 0.5, Stroke::new(1.0, mix(p.boxed(), p.track, 0.4)));
    }
    ui.data_mut(|d| d.insert_temp(id, (at, all)));
}

/// One line of the settings page: a name, what it does, its control.
pub(super) fn setting(ui: &mut Ui, p: &Palette, name: &str, about: &str, control: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), if about.is_empty() { 41.0 } else { 48.0 }), Sense::hover());
    in_box(ui, p, rect);
    let rect = rect.shrink2(vec2(IN, 0.0));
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
        line(0.0, name, theme::sans(13.0), p.ink);
    } else {
        line(-8.5, name, theme::sans(13.0), p.ink);
        line(9.5, about, theme::sans(12.0), p.sub);
    }
}

/// Minus, number, plus, in one sunken tray.
pub(super) fn stepper(ui: &mut Ui, p: &Palette, n: usize, min: usize, max: usize, step: usize) -> Option<usize> {
    let (rect, _) = ui.allocate_exact_size(vec2(86.0, 26.0), Sense::hover());
    ui.painter().rect(rect, w::ROUND, p.field, Stroke::new(1.0, p.track), egui::StrokeKind::Inside);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, n, theme::sans(12.5), p.ink);
    let mut out = None;
    for (plus, x, can) in [(false, rect.left() + 14.0, n > min), (true, rect.right() - 14.0, n < max)] {
        let b = Rect::from_center_size(pos2(x, rect.center().y), vec2(22.0, 20.0));
        let r = ui.interact(b, ui.id().with(plus), if can { Sense::click() } else { Sense::hover() });
        let t = w::hover_t(ui, &r, can);
        ui.painter().rect_filled(b, 4, p.pill.gamma_multiply(t));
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
