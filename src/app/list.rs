//! The file list.

use super::*;

const ROW: f32 = 34.0;

impl App {
    pub(super) fn files(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        if v.rows.is_empty() {
            w::hairline(ui);
            let c = ui.available_rect_before_wrap().center();
            ui.painter().text(c - vec2(0.0, 12.0), Align2::CENTER_CENTER, "Nothing to download", theme::medium(14.0), p.ink);
            ui.painter().text(c + vec2(0.0, 10.0), Align2::CENTER_CENTER, "Paste a link above, or anywhere in this window", theme::sans(12.5), p.sub);
            return;
        }
        let (_, _, n) = totals(&v.rows);
        let count = |f: Filter| n.iter().filter(|(s, _)| f.shows(**s)).map(|(_, c)| c).sum::<usize>();
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            for (f, label) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Waiting, "Waiting"), (Filter::Done, "Done"), (Filter::Failed, "Failed")] {
                let c = count(f);
                if f != Filter::All && c == 0 && self.filter != f {
                    continue;
                }
                if w::tab(ui, &format!("{label} {c}"), self.filter == f).clicked() {
                    self.filter = f;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let paused = v.settings.paused;
                if paused || v.rows.iter().any(|r| !matches!(r.status, Status::Done | Status::Failed)) {
                    let (label, kind) = if paused { ("Resume all", Kind::Primary) } else { ("Pause all", Kind::Soft) };
                    if w::button(ui, label, kind, true).clicked() {
                        self.eng.pause_all(!paused);
                    }
                }
                if count(Filter::Done) > 0 && w::button(ui, "Clear finished", Kind::Quiet, true).on_hover_text("Takes them off this list; the files stay").clicked() {
                    self.eng.clear_done();
                }
            });
        });
        ui.add_space(4.0);
        w::hairline(ui);
        let rows: Vec<&crate::engine::Row> = v.rows.iter().filter(|r| self.filter.shows(r.status)).collect();
        egui::ScrollArea::vertical().id_salt("files").auto_shrink(false).show_rows(ui, ROW, rows.len(), |ui, range| {
            for r in &rows[range] {
                self.row(ui, p, v, r);
            }
        });
    }

    fn row(&mut self, ui: &mut Ui, p: &Palette, v: &View, r: &crate::engine::Row) {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let over = resp.hovered() || resp.contains_pointer();
        if over {
            ui.painter().rect_filled(rect, 0, p.pill.gamma_multiply(0.5));
        }
        let mid = rect.center().y - 1.0;
        let small = theme::mono(11.0);
        let painter = ui.painter_at(rect);
        let red = p.danger;

        // Columns, from the right: actions, time left, speed, size.
        let acts = rect.right() - 72.0;
        let (eta_x, speed_x, size_x) = (acts - 4.0, acts - 74.0, acts - 152.0);
        let wide = rect.width() > 600.0;
        let left = r.size - r.done.min(r.size);
        let text = |x: f32, s: String, c: Color32| {
            painter.text(pos2(x, mid), Align2::RIGHT_CENTER, s, small.clone(), c).left()
        };
        let name_end = match r.status {
            Status::Active => {
                if r.speed > 512.0 {
                    if wide {
                        text(eta_x, fmt::time((left as f64 / r.speed) as u64), p.sub);
                    }
                    text(speed_x, fmt::speed(r.speed), p.ink);
                } else {
                    text(speed_x, if r.conns > 0 { "Connecting".into() } else { "Starting".into() }, p.sub);
                }
                text(size_x, format!("{} / {}", fmt::size(r.done), fmt::size(r.size)), p.sub)
            }
            Status::Checking => {
                text(speed_x, "Checking".into(), p.sub);
                text(size_x, fmt::size(r.size), p.sub)
            }
            Status::Failed => {
                let msg = r.error.as_deref().unwrap_or("Failed");
                let g = painter.layout(msg.into(), small.clone(), red, f32::INFINITY);
                let room = (rect.width() * 0.62).min(g.size().x);
                let mut job = egui::text::LayoutJob::simple_singleline(msg.into(), small.clone(), red);
                job.wrap = egui::text::TextWrapping::truncate_at_width(room + 1.0);
                let g = painter.layout_job(job);
                let x = acts - 6.0 - g.size().x;
                painter.galley(pos2(x, mid - g.size().y / 2.0), g, red);
                x
            }
            s => {
                let word = match s {
                    Status::Paused => "Paused",
                    Status::Done => "Done",
                    _ if v.settings.paused => "Paused",
                    _ => "Waiting",
                };
                text(speed_x, word.into(), p.sub);
                let size = if r.done > 0 && s != Status::Done { format!("{} / {}", fmt::size(r.done), fmt::size(r.size)) } else { fmt::size(r.size) };
                text(size_x, size, p.sub)
            }
        };

        let x = rect.left();
        let calm = matches!(r.status, Status::Queued | Status::Paused);
        let mut job = egui::text::LayoutJob::simple_singleline(r.name.clone(), theme::sans(13.0), if calm { p.ink.gamma_multiply(0.75) } else { p.ink });
        job.wrap = egui::text::TextWrapping::truncate_at_width((name_end - 14.0 - x).max(30.0));
        let g = painter.layout_job(job);
        let cut = g.elided;
        painter.galley(pos2(x, mid - g.size().y / 2.0), g, p.ink);

        // Progress runs along the line under the row.
        let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom());
        let part = if r.size == 0 { 1.0 } else { (r.done as f64 / r.size as f64) as f32 };
        if matches!(r.status, Status::Active | Status::Checking) || (part > 0.0 && r.status != Status::Done) {
            painter.rect_filled(line, 1, p.track);
            let part = ui.ctx().animate_value_with_time(egui::Id::new(("bar", r.id)), part, 0.25);
            let fill = match r.status {
                Status::Active => p.accent,
                Status::Failed => red,
                _ => p.faint,
            };
            painter.rect_filled(line.with_max_x(line.left() + line.width() * part.min(1.0)), 1, fill);
        } else {
            painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        }

        if over {
            let at = Rect::from_min_max(pos2(acts, rect.top() + 4.0), pos2(rect.right(), rect.bottom() - 6.0));
            // A child that takes no space, so the rows below stay put.
            let mut child = ui.new_child(egui::UiBuilder::new().id_salt(r.id).max_rect(at).layout(Layout::right_to_left(Align::Center)));
            {
                let ui = &mut child;
                ui.spacing_mut().item_spacing.x = 1.0;
                if icons::button(ui, Icon::Close, if r.status == Status::Done { "Take off the list" } else { "Remove" }).clicked() {
                    if r.done > 20 << 20 && r.status != Status::Done {
                        self.removing = Some((r.id, r.name.clone(), r.done));
                    } else {
                        self.eng.remove(r.id);
                    }
                }
                match r.status {
                    Status::Active | Status::Queued => {
                        if icons::button(ui, Icon::Pause, "Pause").clicked() {
                            self.eng.pause(r.id);
                        }
                    }
                    Status::Paused => {
                        if icons::button(ui, Icon::Play, "Resume").clicked() {
                            self.eng.resume(r.id);
                        }
                    }
                    Status::Failed => {
                        if icons::button(ui, Icon::Retry, "Try again").clicked() {
                            self.eng.resume(r.id);
                        }
                    }
                    Status::Done => {
                        if icons::button(ui, Icon::Folder, "Open its folder").clicked() {
                            open(r.target.parent().unwrap_or(&r.target));
                        }
                    }
                    Status::Checking => {}
                }
                if matches!(r.status, Status::Queued | Status::Paused) && icons::button(ui, Icon::Top, "Download next").clicked() {
                    self.eng.move_to_top(r.id);
                }
            }
        }
        if resp.double_clicked() && r.status == Status::Done {
            open(&r.target);
        }
        if cut || r.error.is_some() {
            let tip = match &r.error {
                Some(e) => format!("{}\n{e}", r.name),
                None => r.name.clone(),
            };
            resp.on_hover_text(tip);
        }
    }
}

/// Opens a file or folder with whatever the desktop uses for it.
fn open(path: &std::path::Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}
