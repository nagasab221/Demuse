//! The controls every page is built from. Hovers and slides animate over a few
//! frames; an idle window costs nothing.

use super::theme::{self, mix, Palette};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Painter, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

const FADE: f32 = 0.12;
/// The corners of buttons and fields.
pub const ROUND: u8 = 6;

/// The palette in force, kept in egui's memory by the app.
pub fn pal(ui: &Ui) -> Palette {
    pal_ctx(ui.ctx())
}

pub fn pal_ctx(ctx: &egui::Context) -> Palette {
    ctx.data(|d| d.get_temp(egui::Id::new("palette"))).unwrap_or_else(|| theme::palette("blue", true))
}

pub fn set_pal(ctx: &egui::Context, p: Palette) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("palette"), p));
}

/// A colour made for a dark page, for a light one.
pub fn darker(c: Color32) -> Color32 {
    mix(c, Color32::BLACK, 0.36)
}

/// How far a widget is into its hover (0..1).
pub fn hover_t(ui: &Ui, r: &Response, enabled: bool) -> f32 {
    if enabled && r.hovered() && r.sense.senses_click() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    ui.ctx().animate_bool_with_time(r.id.with("hover"), enabled && r.hovered(), FADE)
}

/// Text standing on `base.y`, so that different sizes share one line. Returns
/// where it ends.
pub fn on_baseline(painter: &Painter, base: Pos2, text: &str, font: egui::FontId, color: Color32) -> f32 {
    let below = font.size * 0.275; // Plex's descent
    painter.text(base + vec2(0.0, below), Align2::LEFT_BOTTOM, text, font, color).right()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Solid accent: the one main action.
    Primary,
    /// Grey: everything else that's a button.
    Soft,
    /// Accent text.
    Link,
    /// Grey text.
    Quiet,
    /// Can't be undone.
    Danger,
}

pub fn button(ui: &mut Ui, text: &str, kind: Kind, enabled: bool) -> Response {
    let p = pal(ui);
    let plain = matches!(kind, Kind::Link | Kind::Quiet);
    let font = if plain { theme::sans(12.5) } else { theme::medium(12.5) };
    let galley = ui.painter().layout_no_wrap(text.into(), font, Color32::PLACEHOLDER);
    let size = if plain { vec2(galley.size().x, 22.0) } else { vec2(galley.size().x + 22.0, 26.0) };
    let (rect, r) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let t = hover_t(ui, &r, enabled);
    let (fill, ink) = match kind {
        _ if !enabled && plain => (Color32::TRANSPARENT, p.faint.gamma_multiply(0.6)),
        _ if !enabled => (p.pill.gamma_multiply(0.6), p.faint.gamma_multiply(0.7)),
        Kind::Primary => (mix(p.accent, p.ink, t * 0.12), Color32::WHITE),
        Kind::Danger => (mix(p.danger, p.ink, t * 0.12), if p.dark { p.field } else { Color32::WHITE }),
        Kind::Soft => (mix(p.pill, p.track, t), p.ink),
        Kind::Link => (Color32::TRANSPARENT, mix(p.accent, p.ink, t * 0.4)),
        Kind::Quiet => (Color32::TRANSPARENT, mix(p.sub, p.ink, t)),
    };
    ui.painter().rect_filled(rect, ROUND, fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, ink);
    r
}

/// A few choices side by side, one of them picked. `width` is for all of them
/// together, or 0 to fit the words. Returns a newly picked index.
pub fn segmented(ui: &mut Ui, id: &str, options: &[&str], at: usize, width: f32) -> Option<usize> {
    let p = pal(ui);
    let texts: Vec<_> = options.iter().map(|o| ui.painter().layout_no_wrap(o.to_string(), theme::sans(12.5), Color32::PLACEHOLDER)).collect();
    let natural: f32 = texts.iter().map(|g| g.size().x + 22.0).sum();
    let extra = ((width - natural) / options.len() as f32).max(0.0);
    let (tray, _) = ui.allocate_exact_size(vec2(natural + extra * options.len() as f32, 26.0), Sense::hover());
    ui.painter().rect_filled(tray, ROUND, p.field);
    let (mut x, mut picked, id) = (tray.left(), None, ui.id().with(id));
    for (i, g) in texts.into_iter().enumerate() {
        let rect = Rect::from_min_size(pos2(x, tray.top()), vec2(g.size().x + 22.0 + extra, tray.height()));
        x = rect.right();
        let r = ui.interact(rect, id.with(i), Sense::click());
        let t = hover_t(ui, &r, i != at);
        if i == at {
            ui.painter().rect_filled(rect.shrink(2.0), ROUND - 2, p.pill);
        }
        ui.painter().galley(rect.center() - g.size() / 2.0, g, if i == at { p.ink } else { mix(p.sub, p.ink, t) });
        if r.clicked() && i != at {
            picked = Some(i);
        }
    }
    ui.painter().rect_stroke(tray, ROUND, Stroke::new(1.0, p.track), StrokeKind::Inside);
    picked
}

const TAB_EDGE: f32 = 10.0;

fn count_text(ui: &Ui, n: usize) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(if n < 1000 { n.to_string() } else { format!("{},{:03}", n / 1000, n % 1000) }, theme::medium(11.0), Color32::PLACEHOLDER)
}

/// A badge that's round for one figure, and longer for more.
fn badge(g: &egui::Galley) -> f32 {
    (g.size().x + 10.0).max(16.0)
}

/// How wide a tab gets, at most.
pub fn tab_width(ui: &Ui, text: &str, count: Option<usize>) -> f32 {
    let word = ui.painter().layout_no_wrap(text.into(), theme::medium(12.5), Color32::PLACEHOLDER).size().x;
    word + count.map_or(0.0, |n| badge(&count_text(ui, n)) + 5.0) + 2.0 * TAB_EDGE
}

/// A word with an accent rule under it when it's the current one, and a number
/// beside it if there's one to tell. As high as the strip it's in.
pub fn tab(ui: &mut Ui, text: &str, count: Option<usize>, on: bool) -> Response {
    let p = pal(ui);
    let word = ui.painter().layout_no_wrap(text.into(), if on { theme::medium(12.5) } else { theme::sans(12.5) }, Color32::PLACEHOLDER);
    let n = count.map(|n| count_text(ui, n));
    let wide = word.size().x + n.as_ref().map_or(0.0, |g| badge(g) + 5.0) + 2.0 * TAB_EDGE;
    let (rect, r) = ui.allocate_exact_size(vec2(wide, ui.max_rect().height()), Sense::click());
    let t = hover_t(ui, &r, !on);
    let ink = if on { p.ink } else { mix(p.sub, p.ink, t) };
    let (x, y) = (rect.left() + TAB_EDGE, rect.center().y);
    let end = x + word.size().x;
    ui.painter().galley(pos2(x, y - word.size().y / 2.0), word, ink);
    if let Some(g) = n {
        let b = Rect::from_center_size(pos2(end + 5.0 + badge(&g) / 2.0, y + 0.5), vec2(badge(&g), 16.0));
        ui.painter().rect_filled(b, 8, if on { mix(p.bar, p.accent, 0.28) } else { p.pill });
        ui.painter().galley(b.center() - g.size() / 2.0, g, if on { p.ink } else { p.sub });
    }
    if on {
        ui.painter().rect_filled(Rect::from_min_max(pos2(x, rect.bottom() - 2.5), pos2(rect.right() - TAB_EDGE, rect.bottom() - 0.5)), 1, p.accent);
    }
    r
}

pub fn hairline(ui: &mut Ui) {
    let p = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.line));
}

/// What a menu entry shows at its right end.
#[derive(Clone, Copy, PartialEq)]
pub enum Mark<'a> {
    None,
    Tick,
    Up,
    Down,
    /// A keyboard shortcut.
    Key(&'a str),
}

pub fn menu_frame(p: &Palette) -> egui::Frame {
    egui::Frame::NONE.fill(p.bar).stroke(Stroke::new(1.0, p.track)).corner_radius(8).inner_margin(egui::Margin::same(4))
}

/// One line of a menu; true when it's clicked.
pub fn menu_item(ui: &mut Ui, text: &str, mark: Mark) -> bool {
    let p = pal(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 25.0), Sense::click());
    let t = hover_t(ui, &r, true);
    let paint = ui.painter();
    paint.rect_filled(rect, 5, mix(p.bar, p.track, 0.8 * t));
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), theme::sans(12.5), p.ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - if mark == Mark::None { 18.0 } else { 32.0 });
    let g = paint.layout_job(job);
    paint.galley(pos2(rect.left() + 9.0, rect.center().y - g.size().y / 2.0), g, p.ink);
    let c = pos2(rect.right() - 14.0, rect.center().y);
    let arrow = |up: f32| {
        let s = Stroke::new(1.4, p.accent);
        paint.line_segment([c - vec2(0.0, 4.5), c + vec2(0.0, 4.5)], s);
        paint.add(egui::Shape::line([(-3.0, 1.5), (0.0, 4.5), (3.0, 1.5)].map(|(x, y)| c + vec2(x, y * up)).into(), s));
    };
    match mark {
        Mark::None => {}
        Mark::Tick => tick(paint, c, p.accent),
        Mark::Up => arrow(-1.0),
        Mark::Down => arrow(1.0),
        Mark::Key(k) => _ = paint.text(pos2(rect.right() - 9.0, c.y), egui::Align2::RIGHT_CENTER, k, theme::sans(11.5), p.faint),
    }
    r.clicked()
}

pub fn menu_line(ui: &mut Ui) {
    ui.add_space(3.0);
    hairline(ui);
    ui.add_space(3.0);
}

fn menu_space(ui: &mut Ui, width: f32) {
    ui.set_width(width);
    ui.spacing_mut().item_spacing.y = 1.0;
}

/// A menu under the button `r`, while it's open.
pub fn menu(r: &Response, width: f32, stay: bool, add: impl FnOnce(&mut Ui)) -> bool {
    let close = if stay { egui::PopupCloseBehavior::CloseOnClickOutside } else { egui::PopupCloseBehavior::CloseOnClick };
    let popup = egui::Popup::menu(r).close_behavior(close).gap(4.0).frame(menu_frame(&pal_ctx(&r.ctx)));
    popup.show(|ui| { menu_space(ui, width); add(ui) }).is_some()
}

/// A right-click menu at `at`, which is cleared once it closes. `new` says it
/// was asked for just now, by a click that shouldn't close it.
pub fn menu_at(ctx: &egui::Context, id: &str, at: &mut Option<Pos2>, new: bool, width: f32, add: impl FnOnce(&mut Ui)) {
    let Some(pos) = *at else { return };
    let id = egui::Id::new(id);
    let mut open = true;
    egui::Popup::new(id, ctx.clone(), pos, egui::LayerId::background())
        .kind(egui::PopupKind::Menu)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .frame(menu_frame(&pal_ctx(ctx)))
        .show(|ui| { menu_space(ui, width); add(ui) });
    if !open && !new {
        *at = None;
    }
}

/// Cut, copy and paste for a text field.
fn field_menu(r: &Response, id: egui::Id, text: &str) {
    let popup = egui::Popup::context_menu(r).frame(menu_frame(&pal_ctx(&r.ctx)));
    popup.show(|ui| {
        menu_space(ui, 150.0);
        let some = egui::text_edit::TextEditState::load(ui.ctx(), id).and_then(|s| s.cursor.char_range()).is_some_and(|c| !c.is_empty());
        let mut act = None;
        if some {
            for (name, key, cmd) in [("Cut", "Ctrl+X", egui::ViewportCommand::RequestCut), ("Copy", "Ctrl+C", egui::ViewportCommand::RequestCopy)] {
                if menu_item(ui, name, Mark::Key(key)) {
                    act = Some(cmd);
                }
            }
        }
        if menu_item(ui, "Paste", Mark::Key("Ctrl+V")) {
            act = Some(egui::ViewportCommand::RequestPaste);
        }
        if let Some(cmd) = act {
            ui.memory_mut(|m| m.request_focus(id));
            ui.ctx().send_viewport_cmd(cmd);
        }
        if !text.is_empty() && menu_item(ui, "Select all", Mark::Key("Ctrl+A")) {
            ui.memory_mut(|m| m.request_focus(id));
            select_all(ui.ctx(), id, text);
        }
    });
}

/// A one-line text field set into the page, `width` wide in all.
pub fn field(ui: &mut Ui, id: &str, value: &mut String, hint: &str, width: f32) -> Response {
    field_with(ui, id, value, hint, width, 0.0)
}

/// The same, with room for something else at its right end.
pub fn field_with(ui: &mut Ui, id: &str, value: &mut String, hint: &str, width: f32, room: f32) -> Response {
    text_field(ui, id, value, hint, width, room, false)
}

/// One that shows dots.
pub fn secret(ui: &mut Ui, id: &str, value: &mut String, hint: &str, width: f32) -> Response {
    text_field(ui, id, value, hint, width, 0.0, true)
}

fn text_field(ui: &mut Ui, id: &str, value: &mut String, hint: &str, width: f32, room: f32, secret: bool) -> Response {
    let p = pal(ui);
    let id = egui::Id::new(id);
    let (rect, around) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(id.with("focus"), ui.memory(|m| m.has_focus(id)), FADE);
    ui.painter().rect(rect, ROUND, p.field, Stroke::new(1.0, p.track.lerp_to_gamma(p.accent, t)), StrokeKind::Inside);
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.with_max_x(rect.right() - room).shrink2(vec2(9.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let r = inner.add(
        egui::TextEdit::singleline(value)
            .id(id)
            .frame(egui::Frame::NONE)
            .font(theme::sans(12.5))
            .text_color(p.ink)
            .password(secret)
            .hint_text(RichText::new(hint).font(theme::sans(12.5)).color(p.faint))
            .desired_width(f32::INFINITY),
    );
    // Next to the text counts too.
    if around.on_hover_cursor(egui::CursorIcon::Text).clicked() {
        r.request_focus();
    }
    field_menu(&r, id, value);
    r
}

/// Selects everything in a field as it gains focus, so typing replaces it.
pub fn select_all_on_focus(ui: &Ui, r: &Response, text: &str) {
    if r.gained_focus() {
        select_all(ui.ctx(), r.id, text);
    }
}

pub fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    if let Some(mut s) = egui::text_edit::TextEditState::load(ctx, id) {
        use egui::text::{CCursor, CCursorRange};
        s.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(text.chars().count()))));
        s.store(ctx, id);
    }
}

pub fn check(ui: &mut Ui, checked: bool) -> Response {
    let p = pal(ui);
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(r.id, checked, FADE);
    let hover = hover_t(ui, &r, true);
    let b = Rect::from_center_size(rect.center(), Vec2::splat(14.0));
    let off = mix(mix(p.track, p.faint, 0.5), p.sub, hover * 0.6);
    ui.painter().rect(b, 4, Color32::TRANSPARENT.lerp_to_gamma(p.accent, t), Stroke::new(1.5, off.lerp_to_gamma(p.accent, t)), StrokeKind::Inside);
    tick(ui.painter(), b.center(), Color32::WHITE.gamma_multiply(t));
    r
}

/// A tick, drawn rather than taken from a font.
pub fn tick(painter: &Painter, c: Pos2, color: Color32) {
    painter.add(egui::Shape::line(vec![c + vec2(-3.8, 0.2), c + vec2(-1.2, 2.8), c + vec2(3.9, -3.0)], Stroke::new(1.6, color)));
}

/// A switch; the knob slides.
pub fn switch(ui: &mut Ui, on: bool) -> Response {
    let p = pal(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(28.0, 16.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(r.id, on, 0.12);
    hover_t(ui, &r, true);
    ui.painter().rect_filled(rect, 8, p.track.lerp_to_gamma(p.accent, t));
    let x = egui::lerp(rect.left() + 8.0..=rect.right() - 8.0, t);
    ui.painter().circle_filled(pos2(x, rect.center().y), 6.0, if p.dark { mix(p.sub, Color32::WHITE, t.max(0.5)) } else { Color32::WHITE });
    r
}

/// A button that opens a menu, showing what's chosen; `width` 0 fits the words.
pub fn drop_down(ui: &mut Ui, text: &str, width: f32) -> Response {
    let p = pal(ui);
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), theme::sans(12.5), p.ink);
    if width > 0.0 {
        job.wrap = egui::text::TextWrapping::truncate_at_width(width - 32.0);
    }
    let g = ui.painter().layout_job(job);
    let (rect, r) = ui.allocate_exact_size(vec2(if width > 0.0 { width } else { g.size().x + 34.0 }, 26.0), Sense::click());
    let t = hover_t(ui, &r, true);
    ui.painter().rect(rect, ROUND, p.field, Stroke::new(1.0, mix(p.track, p.faint, t)), StrokeKind::Inside);
    ui.painter().galley(pos2(rect.left() + 9.0, rect.center().y - g.size().y / 2.0), g, p.ink);
    super::icons::paint(ui.painter(), pos2(rect.right() - 13.0, rect.center().y), super::icons::Icon::Down, p.sub);
    r
}

/// A small dialog, for questions only.
pub fn modal(id: &str, ctx: &egui::Context) -> egui::Modal {
    let p = pal_ctx(ctx);
    egui::Modal::new(egui::Id::new(id))
        .frame(egui::Frame::NONE.fill(p.card).stroke(Stroke::new(1.0, p.track)).corner_radius(10).inner_margin(egui::Margin::same(16)))
}
