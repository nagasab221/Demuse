//! The frame Demuse draws for itself: dragging, resizing, window buttons.

use crate::ui::theme::Palette;
use crate::ui::widgets as w;
use eframe::egui::{self, pos2, vec2, Color32, Id, Rect, Sense, Stroke, StrokeKind, ViewportCommand};

const BTN_W: f32 = 34.0;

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
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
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
        painter.rect_filled(Rect::from_center_size(rect.center(), vec2(32.0, 28.0)), 8, fill);
        let (c, s, h) = (rect.center(), Stroke::new(1.2, ink), 4.5);
        match which {
            Btn::Minimize => {
                painter.hline(c.x - h..=c.x + h, c.y, s);
            }
            Btn::Maximize if maximized => {
                let square = |d: f32| Rect::from_center_size(c + vec2(d, -d), vec2(7.0, 7.0));
                painter.rect_stroke(square(1.4), 1, s, StrokeKind::Middle);
                painter.rect_filled(square(-1.4), 1, p.card.lerp_to_gamma(p.pill, t));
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
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}
