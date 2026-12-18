//! The proxy and settings dialogs, and small confirmations.

use super::*;
use crate::engine::pool::State;
use crate::engine::store::ProxyMode;

impl App {
    pub(super) fn dialogs(&mut self, ctx: &egui::Context, p: &Palette, v: &View) {
        self.picker_dialog(ctx, p, v);
        match self.panel {
            Panel::Proxies => self.proxies(ctx, p, v),
            Panel::Settings => self.settings(ctx, p, v),
            Panel::None => {}
        }
        if let Some((id, name, done)) = self.removing.clone() {
            let r = w::modal("remove", ctx).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(RichText::new("Remove this download?").text_style(theme::title()).color(p.ink));
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(&name).color(p.muted)).truncate());
                ui.label(RichText::new(format!("The {} downloaded so far will be deleted.", fmt::size(done))).color(p.muted));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let yes = w::button(ui, RichText::new("Remove").family(theme::medium()), Btn::new(Kind::Danger).min(0.0, 27.0)).clicked();
                    if yes {
                        self.eng.remove(id);
                    }
                    yes || w::outlined_button(ui, "Keep", true).clicked()
                })
                .inner
            });
            if r.inner || r.should_close() {
                self.removing = None;
            }
        }
        if let Some(n) = &v.notice {
            let r = w::modal("notice", ctx).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(RichText::new(n).color(p.ink));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| w::primary_button(ui, "OK", true).clicked()).inner
            });
            if r.inner || r.should_close() {
                self.eng.dismiss_notice();
            }
        }
    }

    fn proxies(&mut self, ctx: &egui::Context, p: &Palette, v: &View) {
        let screen = ctx.content_rect();
        let r = w::modal("proxies", ctx).show(ctx, |ui| {
            ui.set_width((screen.width() - 72.0).min(520.0));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Smart proxy").text_style(theme::title()).color(p.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (m, label) in [(ProxyMode::Off, "Off"), (ProxyMode::Always, "Proxies only"), (ProxyMode::Auto, "Automatic")] {
                        let kind = if v.settings.proxy_mode == m { Kind::Selected } else { Kind::Quiet };
                        if w::button(ui, label, Btn::new(kind)).clicked() {
                            self.eng.set(|s| s.proxy_mode = m);
                        }
                    }
                });
            });
            let about = match v.settings.proxy_mode {
                ProxyMode::Auto => "Uses your own connection until MEGA's limit hits, then proxies until it resets.",
                ProxyMode::Always => "Never downloads over your own connection.",
                ProxyMode::Off => "Waits for MEGA's limit to reset instead of using proxies.",
            };
            ui.label(RichText::new(about).small().color(p.muted));
            ui.add_space(8.0);

            let count = |s: State| v.proxies.iter().filter(|x| x.state == s).count();
            ui.horizontal(|ui| {
                let mut s = format!("{} working, {} to try, {} over their own limit", count(State::Good), count(State::Ready), count(State::Limited));
                if v.finder.running {
                    s = format!("{s}  ·  checked {} of {}", v.finder.tested, v.finder.total);
                }
                ui.label(RichText::new(s).small().color(p.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can = !v.finder.running && v.rows.iter().any(|r| r.status == Status::Active);
                    let r = w::outlined_button(ui, if v.finder.running { "Looking…" } else { "Find more" }, can);
                    if r.clicked() {
                        self.eng.find_proxies();
                    }
                    if !can && !v.finder.running {
                        r.on_hover_text("Proxies are tested with a real file, so this needs a running download");
                    }
                });
            });
            ui.add_space(4.0);
            w::hairline(ui);
            let rows: Vec<_> = v.proxies.iter().filter(|x| x.state != State::Down).collect();
            let tall = (screen.height() - 230.0).clamp(80.0, 300.0);
            if rows.is_empty() {
                ui.allocate_ui(vec2(ui.available_width(), 60.0), |ui| {
                    ui.centered_and_justified(|ui| ui.label(RichText::new("None yet. Demuse finds and tests them by itself when they're needed.").color(p.muted)));
                });
            } else {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical().id_salt("proxies").max_height(tall).auto_shrink([false, true]).show_rows(ui, 20.0, rows.len(), |ui, range| {
                    for x in &rows[range] {
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                        let painter = ui.painter_at(rect);
                        let y = rect.center().y;
                        let put = |x: f32, a: Align2, s: String, c: Color32| {
                            painter.text(pos2(x, y), a, s, FontId::proportional(11.5), c);
                        };
                        let live = x.conns > 0;
                        put(rect.left() + 4.0, Align2::LEFT_CENTER, x.addr.to_string(), if x.state == State::Good { p.ink } else { p.muted });
                        let word = match x.state {
                            State::Good if live => format!("{} connections", x.conns),
                            State::Good => "Working".into(),
                            State::Ready if live => "Trying".into(),
                            State::Ready => "To try".into(),
                            State::Limited => x.wait.map(|s| format!("Resets in {}", fmt::time(s))).unwrap_or("At its limit".into()),
                            State::Down => String::new(),
                        };
                        put(rect.left() + rect.width() * 0.45, Align2::LEFT_CENTER, word, p.muted);
                        if x.speed > 512.0 {
                            put(rect.right() - 76.0, Align2::RIGHT_CENTER, fmt::speed(x.speed), p.accent);
                        }
                        if x.bytes > 0 {
                            put(rect.right() - 6.0, Align2::RIGHT_CENTER, fmt::size(x.bytes), p.muted);
                        }
                    }
                });
            }
            w::hairline(ui);
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| w::outlined_button(ui, "Close", true).clicked()).inner
        });
        if r.inner || r.should_close() {
            self.panel = Panel::None;
        }
    }

    fn settings(&mut self, ctx: &egui::Context, p: &Palette, v: &View) {
        let mut browse = false;
        let s = &v.settings;
        let r = w::modal("settings", ctx).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 72.0).min(440.0));
            ui.label(RichText::new("Settings").text_style(theme::title()).color(p.ink));
            ui.add_space(6.0);
            let line = |ui: &mut Ui, name: &str, add: &mut dyn FnMut(&mut Ui)| {
                ui.horizontal(|ui| {
                    ui.set_min_height(28.0);
                    ui.label(RichText::new(name).color(p.ink));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| add(ui));
                });
            };
            line(ui, "Download to", &mut |ui| {
                browse |= w::outlined_button(ui, "Change", true).clicked();
                ui.add(egui::Label::new(RichText::new(s.dest.display().to_string()).color(p.muted)).truncate());
            });
            line(ui, "Put a folder's finished files in “Completed”", &mut |ui| {
                let mut on = s.completed_folder;
                if w::switch(ui, &mut on, true).changed() {
                    self.eng.set(|s| s.completed_folder = on);
                }
            });
            line(ui, "Files at the same time", &mut |ui| {
                if let Some(n) = stepper(ui, s.max_files, 1, 10, 1) {
                    self.eng.set(|s| s.max_files = n);
                }
            });
            line(ui, "Connections per file, on your own connection", &mut |ui| {
                if let Some(n) = stepper(ui, s.conns_per_file, 1, 16, 1) {
                    self.eng.set(|s| s.conns_per_file = n);
                }
            });
            line(ui, "Connections through proxies, in total", &mut |ui| {
                if let Some(n) = stepper(ui, s.proxy_conns, 8, 128, 8) {
                    self.eng.set(|s| s.proxy_conns = n);
                }
            });
            line(ui, "Theme", &mut |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for t in [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System] {
                    let kind = if ThemeChoice::from_key(&s.theme) == t { Kind::Selected } else { Kind::Quiet };
                    if w::button(ui, t.label(), Btn::new(kind)).clicked() {
                        self.eng.set(|s| s.theme = t.key().into());
                    }
                }
            });
            line(ui, "Colours", &mut |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for k in Skin::ALL.into_iter().rev() {
                    let c = theme::palette(k, p.dark);
                    let (rect, r) = ui.allocate_exact_size(vec2(20.0, 22.0), Sense::click());
                    ui.painter().circle(rect.center(), 6.5, c.accent, Stroke::new(1.0, p.hairline));
                    if s.skin == k.key() {
                        ui.painter().circle_stroke(rect.center(), 9.0, Stroke::new(1.5, p.ink));
                    }
                    if r.on_hover_text(k.label()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.eng.set(|s| s.skin = k.key().into());
                    }
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(concat!("Demuse ", env!("CARGO_PKG_VERSION"))).small().color(p.muted));
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| w::outlined_button(ui, "Close", true).clicked()).inner
            })
            .inner
        });
        if browse {
            let d = s.dest.clone();
            self.choose_folder(ctx, &d, false);
        }
        if r.inner || (r.should_close() && self.folder_choice.is_none()) {
            self.panel = Panel::None;
        }
    }
}

fn stepper(ui: &mut Ui, n: usize, min: usize, max: usize, step: usize) -> Option<usize> {
    let p = w::pal(ui);
    let mut out = None;
    ui.spacing_mut().item_spacing.x = 2.0;
    if w::button(ui, "+", Btn::new(Kind::Outlined).enabled(n < max).min(24.0, 22.0)).clicked() {
        out = Some((n + step).min(max));
    }
    ui.add_sized([28.0, 22.0], egui::Label::new(RichText::new(n.to_string()).color(p.ink)).selectable(false));
    if w::button(ui, "−", Btn::new(Kind::Outlined).enabled(n > min).min(24.0, 22.0)).clicked() {
        out = Some(n.saturating_sub(step).max(min));
    }
    out
}
