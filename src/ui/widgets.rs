//! The small set of components every screen is built from, taken over from
//! PaperView and tightened up. Hovers and presses animate over a few frames;
//! an idle window costs nothing.

use eframe::egui::{
    self, Color32, CursorIcon, Response, RichText, Sense, Stroke, StrokeKind, Ui,
    Vec2, WidgetText,
};

use super::theme::{self, Palette};

/// Hover fade, seconds.
pub const HOVER_FADE: f32 = 0.14;
/// Press darkening, seconds.
const PRESS_FADE: f32 = 0.06;

/// The palette currently in force, stashed in egui's memory by the app.
pub fn pal(ui: &Ui) -> Palette {
    ui.ctx()
        .data(|d| d.get_temp::<Palette>(egui::Id::new("paper-palette")))
        .unwrap_or_else(|| theme::palette(theme::Skin::Paper, ui.visuals().dark_mode))
}

/// The palette, where only the context is at hand (overlays).
pub fn pal_ctx(ctx: &egui::Context) -> Palette {
    ctx.data(|d| d.get_temp::<Palette>(egui::Id::new("paper-palette")))
        .unwrap_or_else(|| theme::palette(theme::Skin::Paper, false))
}

/// Selects all of a text field's contents when it gains focus, so a typed
/// number replaces the old one instead of joining it.
pub fn select_all_on_focus(ui: &Ui, resp: &Response, text: &str) {
    if !resp.gained_focus() {
        return;
    }
    if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), resp.id) {
        let all = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        );
        state.cursor.set_char_range(Some(all));
        state.store(ui.ctx(), resp.id);
    }
}

pub fn set_pal(ctx: &egui::Context, p: Palette) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("paper-palette"), p));
}

/// How far a widget is into its hover (0..1), eased.
pub fn hover_t(ui: &Ui, resp: &Response, enabled: bool) -> f32 {
    ui.ctx().animate_bool_with_time(
        resp.id.with("hover"),
        enabled && (resp.hovered() || resp.has_focus()),
        HOVER_FADE,
    )
}

// ── Buttons ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// No frame until hovered: toolbars, text actions.
    Quiet,
    /// Accent text, no frame: inline actions inside content.
    Inline,
    /// Quiet, but marked as the current choice.
    Selected,
    /// Solid accent: the one main action.
    Primary,
    /// Hairline outline: secondary actions.
    Outlined,
    /// Solid red: an action that can't be undone.
    Danger,
}

/// Everything a button can vary in, with sensible defaults.
#[derive(Clone, Copy)]
pub struct Btn {
    pub kind: Kind,
    pub enabled: bool,
    pub min: Vec2,
    pub radius: u8,
    pub sense: Sense,
}

impl Btn {
    pub fn new(kind: Kind) -> Self {
        Btn {
            kind,
            enabled: true,
            min: Vec2::new(0.0, 24.0),
            radius: 4,
            sense: Sense::click(),
        }
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn min(mut self, w: f32, h: f32) -> Self {
        self.min = Vec2::new(w, h);
        self
    }
    pub fn radius(mut self, r: u8) -> Self {
        self.radius = r;
        self
    }
    pub fn sense(mut self, s: Sense) -> Self {
        self.sense = s;
        self
    }
}

/// The one button every control is drawn with.
pub fn button(ui: &mut Ui, text: impl Into<WidgetText>, b: Btn) -> Response {
    let p = pal(ui);
    let galley = text.into().into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let pad = if b.kind == Kind::Inline {
        Vec2::new(6.0, 4.0)
    } else {
        Vec2::new(9.0, 3.0)
    };
    let size = (galley.size() + pad * 2.0).max(b.min);
    let sense = if b.enabled { b.sense } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);

    if ui.is_rect_visible(rect) {
        let hover = hover_t(ui, &resp, b.enabled);
        let press = ui.ctx().animate_bool_with_time(
            resp.id.with("press"),
            b.enabled && resp.is_pointer_button_down_on(),
            PRESS_FADE,
        );
        let (fill, stroke, text) = match (b.kind, b.enabled) {
            (_, false) => (Color32::TRANSPARENT, Stroke::NONE, p.muted),
            (Kind::Primary, true) => {
                let lift = Palette::mix(p.accent, p.ink, 0.12);
                (
                    p.accent.lerp_to_gamma(lift, hover * 0.6 + press * 0.4),
                    Stroke::NONE,
                    p.on_accent,
                )
            }
            (Kind::Danger, true) => {
                let red = ui.visuals().error_fg_color;
                let deep = Palette::mix(red, p.ink, 0.15);
                (
                    red.lerp_to_gamma(deep, hover * 0.6 + press * 0.4),
                    Stroke::NONE,
                    p.surface,
                )
            }
            (Kind::Outlined, true) => (
                p.hover()
                    .gamma_multiply(hover)
                    .lerp_to_gamma(p.pressed(), press),
                Stroke::new(1.0, p.hairline.lerp_to_gamma(p.muted, hover * 0.6)),
                p.ink,
            ),
            (Kind::Selected, true) => (
                p.accent_wash().lerp_to_gamma(p.pressed(), press * 0.5),
                Stroke::NONE,
                p.accent,
            ),
            (Kind::Inline, true) => (
                p.hover()
                    .gamma_multiply(hover * 0.8)
                    .lerp_to_gamma(p.pressed(), press),
                Stroke::NONE,
                p.accent,
            ),
            (Kind::Quiet, true) => (
                p.hover()
                    .gamma_multiply(hover)
                    .lerp_to_gamma(p.pressed(), press),
                Stroke::NONE,
                p.ink,
            ),
        };
        let painter = ui.painter();
        painter.rect(rect, b.radius, fill, stroke, StrokeKind::Inside);
        let pos = rect.center() - galley.size() * 0.5;
        painter.galley(pos, galley, text);
    }
    if b.enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// The primary action: solid accent.
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    button(
        ui,
        RichText::new(text).family(theme::medium()),
        Btn::new(Kind::Primary).enabled(enabled).min(0.0, 27.0),
    )
}

/// A secondary action: hairline outline.
pub fn outlined_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    button(
        ui,
        text,
        Btn::new(Kind::Outlined).enabled(enabled).min(0.0, 27.0),
    )
}

// ── Structure ────────────────────────────────────────────────────────────────

/// The single hairline used wherever a boundary is needed.
pub fn hairline(ui: &mut Ui) {
    let p = pal(ui);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, p.hairline),
    );
}

/// A single-line text field on a hairline frame; the frame warms on focus.
pub fn field(ui: &mut Ui, value: &mut String, hint: &str, password: bool, width: f32) -> Response {
    let p = pal(ui);
    let id = ui.next_auto_id();
    let focus = ui.ctx().animate_bool_with_time(
        id.with("focus"),
        ui.memory(|m| m.focused())
            .is_some_and(|f| f == id.with("edit")),
        HOVER_FADE,
    );
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.hairline.lerp_to_gamma(p.accent, focus)))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(value)
                    .id(id.with("edit"))
                    .frame(egui::Frame::NONE)
                    .password(password)
                    .hint_text(RichText::new(hint).color(p.muted))
                    .desired_width(width),
            )
        })
        .inner
}

/// A square checkbox in the accent colour; the tick fades in.
pub fn check(ui: &mut Ui, checked: bool) -> Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(resp.id, checked, 0.12);
    let hover = hover_t(ui, &resp, true);
    let r = egui::Rect::from_center_size(rect.center(), Vec2::splat(15.0));
    let painter = ui.painter();
    if hover > 0.0 {
        painter.circle_filled(rect.center(), 11.0, p.hover().gamma_multiply(hover));
    }
    painter.rect(
        r,
        4,
        Color32::TRANSPARENT.lerp_to_gamma(p.accent, t),
        Stroke::new(1.5, p.muted.lerp_to_gamma(p.accent, t)),
        StrokeKind::Inside,
    );
    if t > 0.0 {
        // The tick, drawn rather than taken from a font.
        let c = p.on_accent.gamma_multiply(t);
        let a = r.left_top() + egui::vec2(3.2, 7.8);
        let b = r.left_top() + egui::vec2(6.2, 10.8);
        let d = r.left_top() + egui::vec2(11.8, 4.6);
        painter.line_segment([a, b], Stroke::new(1.7, c));
        painter.line_segment([b, d], Stroke::new(1.7, c));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// A pill switch in the accent colour; the knob slides.
pub fn switch(ui: &mut Ui, on: &mut bool, enabled: bool) -> Response {
    let p = pal(ui);
    let size = egui::vec2(32.0, 18.0);
    let (rect, mut resp) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.16);
    let track = if !enabled {
        p.hover()
    } else {
        p.background.lerp_to_gamma(p.accent, t)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        9,
        track,
        Stroke::new(
            1.0,
            if enabled {
                p.hairline.lerp_to_gamma(p.accent, t)
            } else {
                p.hairline
            },
        ),
        StrokeKind::Inside,
    );
    let x = egui::lerp(rect.left() + 9.0..=rect.right() - 9.0, t);
    let knob = if enabled {
        p.muted.lerp_to_gamma(p.on_accent, t)
    } else {
        p.muted
    };
    painter.circle_filled(egui::pos2(x, rect.center().y), 5.5, knob);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// A dialog in the house style: paper surface, hairline, generous margins.
pub fn modal(id: &str, ctx: &egui::Context) -> egui::Modal {
    let p = ctx
        .data(|d| d.get_temp::<Palette>(egui::Id::new("paper-palette")))
        .unwrap_or_else(|| theme::palette(theme::Skin::Paper, false));
    egui::Modal::new(egui::Id::new(id)).frame(
        egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.hairline))
            .corner_radius(8)
            .inner_margin(egui::Margin::same(16)),
    )
}

