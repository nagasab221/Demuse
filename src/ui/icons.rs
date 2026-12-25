//! Icons, drawn as strokes so they match the text and need no font.

use super::theme::Palette;
use super::widgets as w;
use eframe::egui::{vec2, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Pause,
    Play,
    Retry,
    Top,
    Folder,
    File,
    Close,
    Gear,
    Download,
    Relay,
    Search,
    Sort,
    Power,
    /// High priority.
    High,
    Right,
    Down,
    Video,
    /// MEGA's round M.
    Mega,
    Sound,
    Tick,
    Link,
    Snail,
    /// A magnet, for torrents.
    Magnet,
    /// A box with a lid, for archives.
    Extract,
    Up,
    Plus,
    Trash,
    Tools,
    /// One kind into another.
    Swap,
    Cube,
    /// Data coming in, and going out.
    Receive,
    Send,
}

/// Draws `icon` about 12 points wide around `c`.
pub fn paint(p: &Painter, c: Pos2, icon: Icon, color: Color32) {
    paint_large(p, c, icon, 1.0, color);
}

/// The same, `k` times as large. Only some icons grow.
pub fn paint_large(p: &Painter, c: Pos2, icon: Icon, k: f32, color: Color32) {
    let s = Stroke::new(1.4, color);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|(x, y)| c + vec2(*x, *y) * k).collect(), s));
    };
    match icon {
        Icon::Video => {
            let s = Stroke::new(1.6, color);
            p.rect_stroke(Rect::from_center_size(c, vec2(17.0, 13.0) * k), 3.0 * k, s, StrokeKind::Middle);
            p.add(Shape::convex_polygon([(-2.0, -3.1), (3.3, 0.0), (-2.0, 3.1)].map(|(x, y)| c + vec2(x, y) * k).to_vec(), color, Stroke::NONE));
        }
        Icon::Mega => {
            let s = Stroke::new(1.7 * k, color);
            p.circle_stroke(c, 8.0 * k, s);
            p.add(Shape::line([(-3.6, 3.4), (-3.6, -3.0), (0.0, 0.8), (3.6, -3.0), (3.6, 3.4)].map(|(x, y)| c + vec2(x, y) * k).to_vec(), s));
        }
        Icon::Sound => {
            p.circle_filled(c + vec2(-2.6, 3.8) * k, 2.4 * k, color);
            line(&[(-0.4, 3.8), (-0.4, -5.6), (4.4, -4.0), (4.4, -1.0)]);
        }
        Icon::Link => {
            for (x, y) in [(-2.4, 2.4), (2.4, -2.4)] {
                // Two links of a chain, on the slant.
                let at = |a: f32| {
                    let (u, v) = (a.cos() * 3.7, a.sin() * 2.1);
                    c + vec2(x + (u + v) * 0.707, y + (v - u) * 0.707)
                };
                p.add(Shape::closed_line((0..24).map(|i| at(i as f32 / 24.0 * TAU)).collect(), s));
            }
        }
        Icon::Snail => {
            let s = Stroke::new(1.5 * k, color);
            let round = |r: f32, a: f32| c + (vec2(-1.6, -1.0) + angle(a) * r) * k;
            // The shell winds inwards; the foot runs under it, up to the head.
            p.add(Shape::line((0..=40).map(|i| { let t = i as f32 / 40.0; round(5.0 - 3.9 * t, TAU * (0.25 - 1.6 * t)) }).collect(), s));
            p.add(Shape::line([(-7.6, 5.0), (-6.4, 4.4), (-1.6, 4.4), (3.4, 4.4), (5.2, 3.2), (5.6, 0.6), (5.8, -1.6)].map(|(x, y)| c + vec2(x, y) * k).to_vec(), s));
            p.line_segment([c + vec2(5.7, -1.4) * k, c + vec2(3.9, -4.2) * k], Stroke::new(1.1 * k, color));
            p.line_segment([c + vec2(5.7, -1.4) * k, c + vec2(7.3, -4.4) * k], Stroke::new(1.1 * k, color));
        }
        Icon::Magnet => {
            let s = Stroke::new(1.6 * k.sqrt(), color);
            let round = |r: f32, back: bool| (0..=16).map(move |i| { let i = if back { 16 - i } else { i }; angle(TAU / 2.0 - i as f32 / 16.0 * TAU / 2.0) * r + vec2(0.0, 0.8) });
            let mut u = vec![vec2(-6.6, -6.8)];
            u.extend(round(6.6, false));
            u.extend([vec2(6.6, -6.8), vec2(2.6, -6.8)]);
            u.extend(round(2.6, true));
            u.push(vec2(-2.6, -6.8));
            p.add(Shape::closed_line(u.into_iter().map(|v| c + v * k).collect(), s));
            for x in [-6.6, 2.6] {
                p.line_segment([c + vec2(x, -3.2) * k, c + vec2(x + 4.0, -3.2) * k], s);
            }
        }
        Icon::Extract => {
            line(&[(-6.0, -5.2), (6.0, -5.2), (6.0, -2.0), (-6.0, -2.0), (-6.0, -5.2)]);
            line(&[(-5.0, -2.0), (-5.0, 5.6), (5.0, 5.6), (5.0, -2.0)]);
            line(&[(-1.8, 1.0), (1.8, 1.0)]);
        }
        Icon::Plus => {
            line(&[(-4.5, 0.0), (4.5, 0.0)]);
            line(&[(0.0, -4.5), (0.0, 4.5)]);
        }
        Icon::Trash => {
            line(&[(-5.0, -3.4), (5.0, -3.4)]);
            line(&[(-2.0, -3.4), (-2.0, -5.4), (2.0, -5.4), (2.0, -3.4)]);
            line(&[(-3.9, -3.4), (-3.4, 5.4), (3.4, 5.4), (3.9, -3.4)]);
        }
        // Three knobs to turn, each to its own place.
        Icon::Tools => {
            for (y, x) in [(-4.0, 2.2), (0.0, -2.2), (4.0, 1.0)] {
                line(&[(-5.6, y), (x - 1.7, y)]);
                line(&[(x + 1.7, y), (5.6, y)]);
                p.circle_stroke(c + vec2(x, y) * k, 1.7 * k, s);
            }
        }
        Icon::Swap => {
            line(&[(-5.5, -2.4), (5.0, -2.4), (2.4, -5.0)]);
            line(&[(5.5, 2.4), (-5.0, 2.4), (-2.4, 5.0)]);
        }
        Icon::Cube => {
            line(&[(0.0, -6.0), (5.2, -3.0), (5.2, 3.0), (0.0, 6.0), (-5.2, 3.0), (-5.2, -3.0), (0.0, -6.0)]);
            line(&[(-5.2, -3.0), (0.0, 0.0), (5.2, -3.0)]);
            line(&[(0.0, 0.0), (0.0, 6.0)]);
        }
        Icon::Receive | Icon::Send => {
            let d = if icon == Icon::Send { -1.0 } else { 1.0 };
            line(&[(0.0, -5.0 * d), (0.0, 2.0 * d)]);
            line(&[(-3.0, -1.0 * d), (0.0, 2.0 * d), (3.0, -1.0 * d)]);
            line(&[(-4.4, 5.0 * d), (4.4, 5.0 * d)]);
        }
        Icon::Up => line(&[(-3.4, 1.8), (0.0, -1.6), (3.4, 1.8)]),
        Icon::Tick => line(&[(-4.0, 0.2), (-1.2, 3.0), (4.2, -3.2)]),
        Icon::Pause => {
            for x in [-2.8, 2.8] {
                p.rect_filled(Rect::from_center_size(c + vec2(x, 0.0) * k, vec2(2.6, 9.5) * k), 1, color);
            }
        }
        Icon::Play => {
            p.add(Shape::convex_polygon(vec![c + vec2(-3.2, -5.0) * k, c + vec2(5.0, 0.0) * k, c + vec2(-3.2, 5.0) * k], color, Stroke::NONE));
        }
        Icon::Retry => {
            let at = |a: f32| c + vec2(a.cos(), a.sin()) * 4.6 * k;
            p.add(Shape::line((0..=20).map(|i| at(-0.35 + i as f32 / 20.0 * TAU * 0.8)).collect(), s));
            let e = at(-0.35);
            p.add(Shape::line(vec![e + vec2(-3.4, -0.2) * k, e + vec2(0.4, 0.4) * k, e + vec2(1.0, -3.5) * k], s));
        }
        Icon::Top => {
            line(&[(-4.5, -5.0), (4.5, -5.0)]);
            line(&[(0.0, 5.0), (0.0, -2.0)]);
            line(&[(-3.2, 1.2), (0.0, -2.0), (3.2, 1.2)]);
        }
        Icon::Folder => {
            line(&[(-5.5, 4.2), (-5.5, -4.0), (-1.6, -4.0), (-0.2, -2.4), (5.5, -2.4), (5.5, 4.2), (-5.5, 4.2)]);
        }
        Icon::File => {
            line(&[(-3.8, -5.0), (0.8, -5.0), (3.8, -2.0), (3.8, 5.0), (-3.8, 5.0), (-3.8, -5.0)]);
            line(&[(0.8, -5.0), (0.8, -2.0), (3.8, -2.0)]);
        }
        Icon::Close => {
            line(&[(-3.8, -3.8), (3.8, 3.8)]);
            line(&[(-3.8, 3.8), (3.8, -3.8)]);
        }
        Icon::Gear => {
            for i in 0..8 {
                let d = vec2((i as f32 * TAU / 8.0).cos(), (i as f32 * TAU / 8.0).sin());
                p.line_segment([c + d * 4.6 * k, c + d * 7.6 * k], Stroke::new(2.2 * k, color));
            }
            p.circle_stroke(c, 4.2 * k, Stroke::new(1.9 * k, color));
        }
        Icon::Download => {
            let s = Stroke::new(1.8, color);
            p.line_segment([c + vec2(0.0, -7.0), c + vec2(0.0, 2.4)], s);
            p.add(Shape::line(vec![c + vec2(-4.0, -1.4), c + vec2(0.0, 2.6), c + vec2(4.0, -1.4)], s));
            p.add(Shape::line(vec![c + vec2(-7.0, 3.0), c + vec2(-7.0, 6.6), c + vec2(7.0, 6.6), c + vec2(7.0, 3.0)], s));
        }
        Icon::Search => {
            p.circle_stroke(c + vec2(-1.2, -1.2), 3.9, s);
            line(&[(1.7, 1.7), (5.2, 5.2)]);
        }
        Icon::Sort => {
            line(&[(-5.5, -4.0), (5.5, -4.0)]);
            line(&[(-5.5, 0.0), (2.5, 0.0)]);
            line(&[(-5.5, 4.0), (-0.5, 4.0)]);
        }
        Icon::Power => {
            let at = |i: i32| c + vec2(0.0, 0.6) + angle(-TAU / 4.0 + 0.75 + i as f32 / 20.0 * (TAU - 1.5)) * 4.9;
            p.add(Shape::line((0..=20).map(at).collect(), s));
            line(&[(0.0, -5.6), (0.0, -0.4)]);
        }
        Icon::High => {
            line(&[(-3.6, 0.4), (0.0, -3.2), (3.6, 0.4)]);
            line(&[(-3.6, 4.2), (0.0, 0.6), (3.6, 4.2)]);
        }
        Icon::Right => line(&[(-1.6, -3.4), (1.8, 0.0), (-1.6, 3.4)]),
        Icon::Down => line(&[(-3.4, -1.6), (0.0, 1.8), (3.4, -1.6)]),
        // Here to there by way of somewhere else.
        Icon::Relay => {
            let s = Stroke::new(1.8, color);
            let (a, b, top) = (c + vec2(-5.6, 4.6), c + vec2(5.6, 4.6), c + vec2(0.0, -5.0));
            let part = |a: Pos2, b: Pos2| [a + (b - a) * 0.28, a + (b - a) * 0.72];
            p.line_segment(part(a, top), s);
            p.line_segment(part(top, b), s);
            for at in [a, b, top] {
                p.circle_stroke(at, 2.3, s);
            }
        }
    }
}

/// The colour that a kind of download goes by.
pub fn hue(icon: Icon, dark: bool) -> Color32 {
    let c = match icon {
        Icon::Video => Color32::from_rgb(0xA9, 0x8B, 0xF5),
        Icon::Sound => Color32::from_rgb(0xEE, 0x7F, 0xBB),
        Icon::Extract => Color32::from_rgb(0xE3, 0xA8, 0x4E),
        Icon::Magnet => Color32::from_rgb(0x4C, 0xC3, 0x9B),
        Icon::Mega => Color32::from_rgb(0xF2, 0x79, 0x6E),
        Icon::Folder => Color32::from_rgb(0x6E, 0xA8, 0xF7),
        _ => Color32::from_rgb(0x9A, 0xAB, 0xBE),
    };
    if dark { c } else { w::darker(c) }
}

/// An icon of a kind of download, on a small tile in its colour.
pub fn tile(p: &Painter, pal: &Palette, c: Pos2, icon: Icon) {
    let color = hue(icon, pal.dark);
    p.rect_filled(Rect::from_center_size(c, Vec2::splat(18.0)), 5, color.gamma_multiply(if pal.dark { 0.17 } else { 0.14 }));
    match icon {
        // The circle around it would be too much here.
        Icon::Mega => _ = p.add(Shape::line([(-3.7, 3.4), (-3.7, -3.2), (0.0, 0.8), (3.7, -3.2), (3.7, 3.4)].map(|(x, y)| c + vec2(x, y)).to_vec(), Stroke::new(1.5, color))),
        Icon::Video => _ = p.add(Shape::convex_polygon([(-2.8, -4.2), (4.2, 0.0), (-2.8, 4.2)].map(|(x, y)| c + vec2(x, y)).to_vec(), color, Stroke::NONE)),
        Icon::Magnet => paint_large(p, c + vec2(0.0, 0.2), icon, 0.62, color),
        Icon::Sound => paint_large(p, c + vec2(-0.2, 0.4), icon, 0.85, color),
        _ => paint_large(p, c, icon, 0.82, color),
    }
}

fn angle(a: f32) -> Vec2 {
    vec2(a.cos(), a.sin())
}

/// A small square button holding an icon.
pub fn button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    toggle(ui, icon, tip, false)
}

/// The same, in the accent colour while it's `on`.
pub fn toggle(ui: &mut Ui, icon: Icon, tip: &str, on: bool) -> Response {
    let p: Palette = w::pal(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    let t = w::hover_t(ui, &resp, true);
    ui.painter().rect_filled(rect, 6, p.track.gamma_multiply(t));
    paint(ui.painter(), rect.center(), icon, if on { p.accent } else { p.sub.lerp_to_gamma(p.ink, t) });
    resp.on_hover_text(tip)
}

/// Demuse's mark: a D with a download arrow cut out of it, on a rounded square
/// `size` wide. Points are those of assets/demuse.svg (24 wide).
pub fn mark(p: &Painter, c: Pos2, size: f32, color: Color32, letter: Color32) {
    let k = size / 24.0;
    let at = |x: f32, y: f32| c + vec2(x - 12.0, y - 12.0) * k;
    p.rect_filled(Rect::from_center_size(c, Vec2::splat(size)), 6.0 * k, color);
    let mut d = vec![at(5.0, 5.8), at(5.47, 4.67), at(6.6, 4.2)];
    d.extend((0..=28).map(|i| at(11.2, 12.0) + angle((i as f32 / 28.0 - 0.5) * TAU / 2.0) * 7.8 * k));
    d.extend([at(6.6, 19.8), at(5.47, 19.33), at(5.0, 18.2)]);
    p.add(Shape::convex_polygon(d, letter, Stroke::NONE));
    p.rect_filled(Rect::from_min_max(at(9.95, 5.65), at(13.05, 11.8)), 0.25 * k, color);
    p.add(Shape::convex_polygon(vec![at(6.5, 11.2), at(16.5, 11.2), at(11.5, 17.0)], color, Stroke::NONE));
}
