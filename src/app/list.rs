//! The file list.

use super::*;

const ROW: f32 = 32.0;

impl App {
    pub(super) fn files(&mut self, ui: &mut Ui, p: &Palette, v: &View) {
        if v.rows.is_empty() {
            let c = ui.max_rect().center();
            let painter = ui.painter();
            icons::mark(painter, c - vec2(0.0, 34.0), 34.0, p.accent_wash(), p.accent);
            painter.text(c + vec2(0.0, 4.0), Align2::CENTER_CENTER, "Nothing here yet", FontId::new(18.0, theme::serif()), p.ink);
            painter.text(c + vec2(0.0, 26.0), Align2::CENTER_CENTER, "Paste a MEGA file or folder link to start", FontId::proportional(12.5), p.muted);
            return;
        }
        let (_, _, n) = totals(&v.rows);
        let count = |f: Filter| n.iter().filter(|(s, _)| f.shows(**s)).map(|(_, c)| c).sum::<usize>();
        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), Layout::left_to_right(Align::Center), |ui| {
            ui.add_space(6.0);
            for (f, label) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Waiting, "Waiting"), (Filter::Done, "Done"), (Filter::Failed, "Failed")] {
                let c = count(f);
                if f != Filter::All && c == 0 && self.filter != f {
                    continue;
                }
                let kind = if self.filter == f { Kind::Selected } else { Kind::Quiet };
                if w::button(ui, RichText::new(format!("{label} {c}")).size(11.5), Btn::new(kind).min(0.0, 21.0)).clicked() {
                    self.filter = f;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                if count(Filter::Done) > 0 && w::button(ui, RichText::new("Clear finished").size(11.5).color(p.muted), Btn::new(Kind::Quiet).min(0.0, 21.0)).on_hover_text("Takes them off this list; the files stay").clicked() {
                    self.eng.clear_done();
                }
            });
        });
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
            ui.painter().rect_filled(rect, 0, p.hover().gamma_multiply(0.7));
        }
        let mid = rect.center().y - 1.0;
        let small = FontId::proportional(11.5);
        let painter = ui.painter_at(rect);
        let red = ui.visuals().error_fg_color;

        // Columns, from the right: actions, time left, speed, size.
        let acts = rect.right() - 76.0;
        let (eta_x, speed_x, size_x) = (acts - 6.0, acts - 68.0, acts - 140.0);
        let wide = rect.width() > 600.0;
        let left = r.size - r.done.min(r.size);
        let text = |x: f32, s: String, c: Color32| {
            painter.text(pos2(x, mid), Align2::RIGHT_CENTER, s, small.clone(), c).left()
        };
        let name_end = match r.status {
            Status::Active => {
                if r.speed > 512.0 {
                    if wide {
                        text(eta_x, fmt::time((left as f64 / r.speed) as u64), p.muted);
                    }
                    text(speed_x, fmt::speed(r.speed), p.ink);
                } else {
                    text(speed_x, if r.conns > 0 { "Connecting".into() } else { "Starting".into() }, p.muted);
                }
                text(size_x, format!("{} / {}", fmt::size(r.done), fmt::size(r.size)), p.muted)
            }
            Status::Checking => {
                text(speed_x, "Checking".into(), p.muted);
                text(size_x, fmt::size(r.size), p.muted)
            }
            Status::Failed => {
                let msg = r.error.as_deref().unwrap_or("Failed");
                let g = painter.layout(msg.into(), small.clone(), red, f32::INFINITY);
                let room = (rect.width() * 0.5).min(g.size().x);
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
                text(speed_x, word.into(), if s == Status::Done { p.accent } else { p.muted });
                let size = if r.done > 0 && s != Status::Done { format!("{} / {}", fmt::size(r.done), fmt::size(r.size)) } else { fmt::size(r.size) };
                text(size_x, size, p.muted)
            }
        };

        let x = rect.left() + 12.0;
        let calm = matches!(r.status, Status::Queued | Status::Paused);
        let mut job = egui::text::LayoutJob::simple_singleline(r.name.clone(), FontId::proportional(12.5), if calm { p.ink.gamma_multiply(0.75) } else { p.ink });
        job.wrap = egui::text::TextWrapping::truncate_at_width((name_end - 14.0 - x).max(30.0));
        let g = painter.layout_job(job);
        let cut = g.elided;
        painter.galley(pos2(x, mid - g.size().y / 2.0), g, p.ink);

        // Progress runs along the row's lower edge.
        let y = rect.bottom() - 2.0;
        let line = Rect::from_min_max(pos2(x, y - 1.0), pos2(rect.right() - 12.0, y + 1.0));
        let part = if r.size == 0 { 1.0 } else { (r.done as f64 / r.size as f64) as f32 };
        if matches!(r.status, Status::Active | Status::Checking) || (part > 0.0 && r.status != Status::Done) {
            painter.rect_filled(line, 1, p.hairline);
            let part = ui.ctx().animate_value_with_time(egui::Id::new(("bar", r.id)), part, 0.25);
            let fill = if r.status == Status::Active { p.accent } else if r.status == Status::Failed { red } else { p.muted };
            painter.rect_filled(Rect::from_min_max(line.min, pos2(line.left() + line.width() * part.min(1.0), line.bottom())), 1, fill);
        }

        if over {
            let at = Rect::from_min_max(pos2(acts, rect.top() + 4.0), pos2(rect.right() - 8.0, rect.bottom() - 5.0));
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
