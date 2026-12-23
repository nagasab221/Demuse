//! The frame Demuse draws for itself: dragging, resizing, window buttons.

use crate::ui::theme::Palette;
use crate::ui::widgets as w;
use eframe::egui::{self, pos2, vec2, Color32, Id, Rect, Sense, Stroke, StrokeKind, ViewportCommand};

const BTN_W: f32 = 28.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Btn {
    Minimize,
    Maximize,
    Close,
}

/// Makes `rect` move the window, and maximise it on a double-click. Call it
/// before drawing what sits on top, so that gets its clicks.
pub fn drag_region(ui: &mut egui::Ui, rect: Rect, id: &str) {
    let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
    let drag = ui.interact(rect, Id::new(id), Sense::click_and_drag());
    if drag.double_clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if drag.drag_started_by(egui::PointerButton::Primary) {
        hand_over(ui.ctx(), ViewportCommand::StartDrag);
    }
}

fn handed() -> Id {
    Id::new("mouse-handed-over")
}

/// Leaves the mouse to the desktop, which moves or resizes the window with it.
fn hand_over(ctx: &egui::Context, what: ViewportCommand) {
    ctx.send_viewport_cmd(what);
    ctx.data_mut(|d| d.insert_temp(handed(), true));
    ctx.request_repaint();
}

/// Lets go of the mouse after that. On Wayland nobody says when the button comes
/// up, so it would seem to be held for good, and nothing else would react to it.
pub fn let_go(ctx: &egui::Context, raw: &mut egui::RawInput) {
    if ctx.data_mut(|d| d.remove_temp::<bool>(handed())).is_none() {
        return;
    }
    // Far away, so that it's no click on anything.
    let pos = pos2(-1e4, -1e4);
    let up = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: raw.modifiers };
    raw.events.splice(0..0, [egui::Event::PointerMoved(pos), up, egui::Event::PointerGone]);
}

/// Minimise, maximise and close at the right end of `bar`; returns their left edge.
pub fn window_buttons(ui: &mut egui::Ui, p: &Palette, bar: Rect) -> f32 {
    let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
    let mut x = bar.right();
    for which in [Btn::Close, Btn::Maximize, Btn::Minimize] {
        x -= BTN_W;
        let rect = Rect::from_min_size(pos2(x, bar.top()), vec2(BTN_W, bar.height()));
        let resp = ui.interact(rect, Id::new(("winbtn", which as u8)), Sense::click());
        let t = w::hover_t(ui, &resp, true);
        let close = which == Btn::Close;
        let fill = if close { Color32::from_rgb(0xD9, 0x3B, 0x30) } else { p.pill }.gamma_multiply(t);
        let ink = if close { p.sub.lerp_to_gamma(Color32::WHITE, t) } else { p.sub };
        let painter = ui.painter();
        painter.rect_filled(Rect::from_center_size(rect.center(), vec2(28.0, 24.0)), 4, fill);
        let (c, s, h) = (rect.center(), Stroke::new(1.2, ink), 4.5);
        match which {
            Btn::Minimize => {
                painter.hline(c.x - h..=c.x + h, c.y, s);
            }
            Btn::Maximize if maximized => {
                let square = |d: f32| Rect::from_center_size(c + vec2(d, -d), vec2(7.0, 7.0));
                painter.rect_stroke(square(1.4), 1, s, StrokeKind::Middle);
                painter.rect_filled(square(-1.4), 1, p.bar.lerp_to_gamma(p.pill, t));
                painter.rect_stroke(square(-1.4), 1, s, StrokeKind::Middle);
            }
            Btn::Maximize => {
                painter.rect_stroke(Rect::from_center_size(c, vec2(9.0, 9.0)), 1, s, StrokeKind::Middle);
            }
            Btn::Close => {
                painter.line_segment([c + vec2(-h, -h), c + vec2(h, h)], s);
                painter.line_segment([c + vec2(-h, h), c + vec2(h, -h)], s);
            }
        }
        if resp.clicked() {
            ui.ctx().send_viewport_cmd(match which {
                Btn::Close => ViewportCommand::Close,
                Btn::Maximize => ViewportCommand::Maximized(!maximized),
                Btn::Minimize => ViewportCommand::Minimized(true),
            });
        }
    }
    x
}

/// Without the system frame, the edges have to resize the window themselves.
pub fn window_edges(ctx: &egui::Context, p: &Palette) {
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)) {
        return;
    }
    let r = ctx.content_rect();
    ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::new("window-edge"))).rect_stroke(
        r,
        0,
        Stroke::new(1.0, p.track),
        StrokeKind::Inside,
    );
    let Some(at) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    const GRIP: f32 = 5.0;
    const CORNER: f32 = 13.0;
    let edges = [at.x - r.left(), r.right() - at.x, at.y - r.top(), r.bottom() - at.y];
    let [l, rt, t, b] = edges.map(|d| d < GRIP);
    let [cl, cr, ct, cb] = edges.map(|d| d < CORNER);
    use egui::viewport::ResizeDirection as D;
    let (dir, cursor) = match () {
        _ if (t && cl) || (l && ct) => (D::NorthWest, egui::CursorIcon::ResizeNwSe),
        _ if (t && cr) || (rt && ct) => (D::NorthEast, egui::CursorIcon::ResizeNeSw),
        _ if (b && cl) || (l && cb) => (D::SouthWest, egui::CursorIcon::ResizeNeSw),
        _ if (b && cr) || (rt && cb) => (D::SouthEast, egui::CursorIcon::ResizeNwSe),
        _ if l => (D::West, egui::CursorIcon::ResizeHorizontal),
        _ if rt => (D::East, egui::CursorIcon::ResizeHorizontal),
        _ if t => (D::North, egui::CursorIcon::ResizeVertical),
        _ if b => (D::South, egui::CursorIcon::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        hand_over(ctx, ViewportCommand::BeginResize(dir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton};

    /// The desktop never tells when the button came up.
    #[test]
    fn the_bar_can_be_held_again_and_again() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut frame = |events: Vec<Event>| {
            time += 0.05;
            let mut raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0))), time: Some(time), events, ..Default::default() };
            let_go(&ctx, &mut raw);
            let mut over = false;
            let out = ctx.run_ui(raw, |ui| {
                drag_region(ui, Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 40.0)), "bar");
                over = ui.interact(Rect::from_min_size(pos2(50.0, 100.0), vec2(80.0, 30.0)), Id::new("button"), Sense::click()).hovered();
            });
            (out.viewport_output.values().any(|v| v.commands.contains(&ViewportCommand::StartDrag)), over)
        };
        let press = |pos| Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Default::default() };
        frame(vec![]);
        for _ in 0..3 {
            frame(vec![Event::PointerMoved(pos2(200.0, 20.0))]);
            frame(vec![press(pos2(200.0, 20.0))]);
            assert!(frame(vec![Event::PointerMoved(pos2(230.0, 25.0))]).0, "it moves");
            frame(vec![Event::PointerGone]);
            frame(vec![Event::PointerMoved(pos2(80.0, 110.0))]);
            assert!(frame(vec![]).1, "the button sees the mouse");
        }
    }
}
