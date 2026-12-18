//! Icons, drawn as strokes so they match the text and need no font.

use super::theme::Palette;
use super::widgets as w;
use eframe::egui::{self, pos2, vec2, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Pause,
    Play,
    Retry,
    Top,
    Folder,
    Close,
    Gear,
}

/// Draws `icon` about 12 points wide around `c`.
pub fn paint(p: &Painter, c: Pos2, icon: Icon, color: Color32) {
    let s = Stroke::new(1.4, color);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|(x, y)| c + vec2(*x, *y)).collect(), s));
    };
    match icon {
        Icon::Pause => {
            for x in [-2.8, 2.8] {
                p.rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(2.6, 9.5)), 1, color);
            }
        }
        Icon::Play => {
            p.add(Shape::convex_polygon(vec![c + vec2(-3.2, -5.0), c + vec2(5.0, 0.0), c + vec2(-3.2, 5.0)], color, Stroke::NONE));
        }
        Icon::Retry => {
            let at = |a: f32| c + vec2(a.cos(), a.sin()) * 4.6;
            p.add(Shape::line((0..=20).map(|i| at(-0.35 + i as f32 / 20.0 * TAU * 0.8)).collect(), s));
            let e = at(-0.35);
            p.add(Shape::line(vec![e + vec2(-3.4, -0.2), e + vec2(0.4, 0.4), e + vec2(1.0, -3.5)], s));
        }
        Icon::Top => {
            line(&[(-4.5, -5.0), (4.5, -5.0)]);
            line(&[(0.0, 5.0), (0.0, -2.0)]);
            line(&[(-3.2, 1.2), (0.0, -2.0), (3.2, 1.2)]);
        }
        Icon::Folder => {
            line(&[(-5.5, 4.2), (-5.5, -4.0), (-1.6, -4.0), (-0.2, -2.4), (5.5, -2.4), (5.5, 4.2), (-5.5, 4.2)]);
        }
        Icon::Close => {
            line(&[(-3.8, -3.8), (3.8, 3.8)]);
            line(&[(-3.8, 3.8), (3.8, -3.8)]);
        }
        Icon::Gear => {
            p.circle_stroke(c, 3.9, s);
            for i in 0..8 {
                let d = vec2((i as f32 * TAU / 8.0).cos(), (i as f32 * TAU / 8.0).sin());
                p.line_segment([c + d * 4.3, c + d * 6.2], Stroke::new(2.0, color));
            }
            p.circle_filled(c, 1.3, color);
        }
    }
}

/// A small square button holding an icon.
pub fn button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    let p: Palette = w::pal(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    let t = w::hover_t(ui, &resp, true);
    ui.painter().rect_filled(rect, 4, p.hover().gamma_multiply(t));
    paint(ui.painter(), rect.center(), icon, p.muted.lerp_to_gamma(p.ink, t));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tip)
}

/// Demuse's mark: a D whose inside is a downward arrow. `size` is its height.
pub fn mark(p: &Painter, c: Pos2, size: f32, color: Color32, inside: Color32) {
    let h = size / 2.0;
    let mut pts = vec![pos2(c.x - h * 0.86, c.y - h), pos2(c.x - h * 0.1, c.y - h)];
    pts.extend((1..24).map(|i| {
        let a = -TAU / 4.0 + i as f32 / 24.0 * TAU / 2.0;
        pos2(c.x - h * 0.1 + a.cos() * h, c.y + a.sin() * h)
    }));
    pts.extend([pos2(c.x - h * 0.1, c.y + h), pos2(c.x - h * 0.86, c.y + h)]);
    p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
    let s = Stroke::new(size * 0.11, inside);
    let o = c - vec2(h * 0.04, 0.0);
    p.line_segment([o - vec2(0.0, h * 0.55), o + vec2(0.0, h * 0.5)], s);
    p.add(Shape::line(vec![o + vec2(-h * 0.42, h * 0.1), o + vec2(0.0, h * 0.52), o + vec2(h * 0.42, h * 0.1)], s));
}
