//! The look: neutral greys, one accent, IBM Plex, small corners.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke, TextStyle};

/// The accent colours to choose from: key, name, colour.
pub const ACCENTS: [(&str, &str, u32); 8] = [
    ("blue", "Blue", 0x3F8CFF),
    ("lavender", "Lavender", 0x8E72F0),
    ("blossom", "Pink", 0xDB5C98),
    ("cherry", "Red", 0xE5484D),
    ("apricot", "Orange", 0xE2672C),
    ("saffron", "Amber", 0xBC7F14),
    ("forest", "Green", 0x27A67C),
    ("lagoon", "Teal", 0x2299A8),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeChoice {
    Dark,
    Light,
    System,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System];

    pub fn key(self) -> &'static str {
        match self {
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
            ThemeChoice::System => "system",
        }
    }

    pub fn from_key(k: &str) -> ThemeChoice {
        Self::ALL.into_iter().find(|t| t.key() == k).unwrap_or(ThemeChoice::Dark)
    }

    pub fn is_dark(self, ctx: &egui::Context) -> bool {
        match self {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::System => ctx.system_theme() != Some(egui::Theme::Light),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Palette {
    pub dark: bool,
    /// The page.
    pub card: Color32,
    /// The strips around it: tabs, the bottom line, menus.
    pub bar: Color32,
    /// What's typed in or chosen from.
    pub field: Color32,
    /// Set into the page: pictures that aren't there yet, areas of text.
    pub sunken: Color32,
    /// Raised from the page: hovers, what's selected, buttons.
    pub pill: Color32,
    pub line: Color32,
    /// Unfilled progress, switches that are off.
    pub track: Color32,
    pub ink: Color32,
    pub sub: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub danger: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub fn accent(key: &str) -> Color32 {
    hex(ACCENTS.iter().find(|a| a.0 == key).unwrap_or(&ACCENTS[0]).2)
}

pub fn palette(accent_key: &str, dark: bool) -> Palette {
    let accent = accent(accent_key);
    if dark {
        Palette {
            dark,
            card: hex(0x1B1C1E),
            bar: hex(0x232527),
            field: hex(0x141517),
            sunken: hex(0x141517),
            pill: hex(0x2D3033),
            line: hex(0x303336),
            track: hex(0x3A3D41),
            ink: hex(0xE8E9EA),
            sub: hex(0xA6A9AD),
            faint: hex(0x8B8F94),
            accent,
            ok: hex(0x5DBB78),
            warn: hex(0xF0954A),
            danger: hex(0xFF6B66),
        }
    } else {
        Palette {
            dark,
            card: hex(0xFFFFFF),
            bar: hex(0xF1F2F4),
            field: hex(0xFFFFFF),
            sunken: hex(0xEDEFF1),
            pill: hex(0xE4E7EB),
            line: hex(0xDCDFE3),
            track: hex(0xCDD2D8),
            ink: hex(0x1C1E21),
            sub: hex(0x5B6066),
            faint: hex(0x6E747B),
            accent: mix(accent, Color32::BLACK, 0.1),
            ok: hex(0x22753F),
            warn: hex(0xA84F0B),
            danger: hex(0xC02B31),
        }
    }
}

impl Palette {
    /// What's selected: a hint of the accent, so that text on it stays easy to
    /// read.
    pub fn chosen(&self, over: bool) -> Color32 {
        mix(self.card, self.accent, if self.dark { 0.16 } else { 0.12 } + if over { 0.05 } else { 0.0 })
    }

    /// A box on the page, for things that belong together.
    pub fn boxed(&self) -> Color32 {
        mix(self.card, self.bar, if self.dark { 1.0 } else { 0.7 })
    }
}

/// `a` blended toward `b` by `t` (0..1).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

// ── Type ─────────────────────────────────────────────────────────────────────

pub fn sans(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// For figures and status lines.
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Fonts for Arabic, Hebrew, Japanese and others, as the system has them. They
/// are large, so they're only mapped, and read once such a letter turns up.
fn other_scripts() -> Vec<(&'static [u8], u32)> {
    let want = ["Noto Sans Arabic,sans:lang=ar", "Noto Sans Hebrew,sans:lang=he", "Noto Sans CJK JP,sans:lang=ja", "Noto Sans CJK SC,sans:lang=zh-cn", "Noto Sans CJK KR,sans:lang=ko", "Noto Sans Devanagari,sans:lang=hi", "Noto Sans Thai,sans:lang=th", "Noto Sans Bengali,sans:lang=bn"];
    let asked: Vec<_> = want.iter().map(|w| std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}", w]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn()).collect();
    let mut seen: Vec<String> = vec![];
    let mut out = vec![];
    for c in asked.into_iter().flatten() {
        let Ok(o) = c.wait_with_output() else { continue };
        let s = String::from_utf8_lossy(&o.stdout).into_owned();
        let Some((file, index)) = s.split_once('\n') else { continue };
        if seen.contains(&s) {
            continue;
        }
        let Ok(f) = std::fs::File::open(file) else { continue };
        // Installed fonts are replaced when they're updated, not written to.
        let Ok(map) = (unsafe { memmap2::Mmap::map(&f) }) else { continue };
        let known = matches!(map.get(..4), Some([0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf"));
        // The upper half says which variant of a variable font it is.
        let index = index.trim().parse::<u32>().unwrap_or(0) & 0xffff;
        if known && (index == 0 || map.starts_with(b"ttcf")) {
            out.push((&*Box::leak(Box::new(map)) as &'static [u8], index));
            seen.push(s);
        }
    }
    out
}

/// The words in the order they're seen in, for scripts that go from right to
/// left: egui puts all of them from left to right.
pub fn in_order(text: &str) -> std::borrow::Cow<'_, str> {
    if !unicode_bidi::BidiInfo::new(text, None).has_rtl() {
        return text.into();
    }
    let info = unicode_bidi::BidiInfo::new(text, None);
    let mut out = String::with_capacity(text.len());
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for r in runs {
            let part = &text[r.clone()];
            if levels[r.start].is_ltr() {
                out.push_str(part);
                continue;
            }
            // Letters stay as they are: those are turned around with their shapes.
            let mut words: Vec<&str> = vec![];
            let mut from = 0;
            let mut was = None;
            for (i, c) in part.char_indices() {
                // Marks belong to the letter before them.
                let word = c.is_alphabetic() || !c.is_ascii() && !c.is_whitespace() && !c.is_ascii_punctuation() && !"«»،؛؟".contains(c);
                if was.is_some_and(|w| w != word || !word) {
                    words.push(&part[from..i]);
                    from = i;
                }
                was = Some(word);
            }
            words.push(&part[from..]);
            for w in words.iter().rev() {
                out.push_str(match *w {
                    "(" => ")", ")" => "(", "[" => "]", "]" => "[", "{" => "}", "}" => "{", "<" => ">", ">" => "<", "«" => "»", "»" => "«",
                    w => w,
                });
            }
        }
    }
    out.into()
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let files: [(&str, &'static [u8]); 5] = [
        ("plex", include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf")),
        ("plex-medium", include_bytes!("../../assets/fonts/IBMPlexSans-Medium.ttf")),
        ("plex-semibold", include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf")),
        ("plex-mono", include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf")),
        ("noto", include_bytes!("../../assets/fonts/NotoSans-Regular.ttf")),
    ];
    for (name, bytes) in files {
        fonts.font_data.insert(name.into(), FontData::from_static(bytes).into());
    }
    // Noto and egui's own fonts fill in what Plex lacks, for odd file names.
    let mut rest = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    // The system's own, for the scripts that none of these know.
    for (i, (bytes, index)) in other_scripts().into_iter().enumerate() {
        let name = format!("system-{i}");
        fonts.font_data.insert(name.clone(), FontData { index, ..FontData::from_static(bytes) }.into());
        rest.push(name);
    }
    for (family, first) in [
        (FontFamily::Proportional, "plex"),
        (FontFamily::Name("medium".into()), "plex-medium"),
        (FontFamily::Name("semibold".into()), "plex-semibold"),
        (FontFamily::Monospace, "plex-mono"),
    ] {
        let list = [first, "noto"].into_iter().map(String::from).chain(rest.iter().cloned()).collect();
        fonts.families.insert(family, list);
    }
    ctx.set_fonts(fonts);
}

/// Puts the palette and type into egui's own styles.
pub fn apply(ctx: &egui::Context, p: &Palette) {
    ctx.set_theme(if p.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, semibold(15.0)),
            (TextStyle::Body, sans(13.0)),
            (TextStyle::Button, sans(12.5)),
            (TextStyle::Small, sans(12.0)),
            (TextStyle::Monospace, mono(11.5)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.interact_size.y = 22.0;
        s.spacing.scroll = egui::style::ScrollStyle { bar_width: 5.0, floating_width: 3.0, ..egui::style::ScrollStyle::floating() };
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.4;
        let v = &mut s.visuals;
        v.dark_mode = p.dark;
        v.panel_fill = p.card;
        v.window_fill = p.bar;
        v.extreme_bg_color = p.sunken;
        v.window_stroke = Stroke::new(1.0, p.track);
        v.window_corner_radius = CornerRadius::same(8);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = Shadow::NONE;
        v.popup_shadow = Shadow::NONE;
        v.override_text_color = Some(p.ink);
        v.selection.bg_fill = p.accent.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, p.ink);
        v.hyperlink_color = p.accent;
        v.error_fg_color = p.danger;
        v.warn_fg_color = p.warn;
        for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.bg_fill = p.track;
            w.weak_bg_fill = p.pill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.0, p.ink);
            w.corner_radius = CornerRadius::same(6);
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let lum = |c: Color32| {
            let l = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * l(c.r()) + 0.7152 * l(c.g()) + 0.0722 * l(c.b())
        };
        let (x, y) = (lum(a) + 0.05, lum(b) + 0.05);
        x.max(y) / x.min(y)
    }

    #[test]
    fn every_accent_reads() {
        for (key, name, _) in ACCENTS {
            for dark in [true, false] {
                let p = palette(key, dark);
                let what = format!("{name}, dark: {dark}");
                assert!(contrast(p.ink, p.card) >= 7.0, "{what}: ink");
                assert!(contrast(p.sub, p.card) >= 4.5, "{what}: sub");
                assert!(contrast(p.faint, p.card) >= 4.2, "{what}: faint");
                assert!(contrast(p.accent, p.card) >= 3.0, "{what}: accent");
                assert!(contrast(Color32::WHITE, p.accent) >= 3.0, "{what}: white on accent {}", contrast(Color32::WHITE, p.accent));
            }
        }
    }
}
