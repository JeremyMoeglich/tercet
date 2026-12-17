//! Tercet's ink surfaces and the contrasting ink used on the foil selection.
use eframe::egui::*;

const fn rgb(hex: u32) -> Color32 {
    let [_, r, g, b] = hex.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

pub const BG: Color32 = rgb(0x10111a);
pub const FIELD: Color32 = rgb(0x0f101a);
pub const HEADER: Color32 = rgb(0x151522);
pub const PANEL: Color32 = rgb(0x181925);
pub const BAR: Color32 = rgb(0x1c1c2b);
pub const POPUP: Color32 = rgb(0x1d1e2e);
pub const BORDER: Color32 = rgb(0x303146);
pub const HOVER: Color32 = rgb(0x292a3f);
pub const FG: Color32 = rgb(0xeeedf8);
pub const DIM: Color32 = rgb(0xa6a9c2);
pub const ACCENT: Color32 = rgb(0xcbc0ff);
pub const PLUS: Color32 = rgb(0x7de5b1);
pub const MINUS: Color32 = rgb(0xff969d);

pub struct RowInk {
    pub file_tint: Color32,
    pub fg: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub plus: Color32,
    pub minus: Color32,
}

pub const ON_DARK: RowInk = RowInk {
    file_tint: Color32::WHITE,
    fg: FG,
    dim: DIM,
    accent: ACCENT,
    plus: PLUS,
    minus: MINUS,
};
pub const ON_FOIL: RowInk = RowInk {
    file_tint: rgb(0x9996b6),
    fg: rgb(0x141632),
    dim: rgb(0x363452),
    accent: rgb(0x33265a),
    plus: rgb(0x004333),
    minus: rgb(0x711135),
};

pub const CODE: Color32 = rgb(0xdaddee);
pub const GUTTER: Color32 = rgb(0x84869f);
pub const LINE_FOCUS: Color32 = Color32::from_rgba_premultiplied(16, 16, 23, 23);
pub const CARET: Color32 = rgb(0xf3edff);
pub const SELECTION: Color32 = rgb(0x413b6a);
pub const MATCH: Color32 = rgb(0x483921);
pub const CURRENT_MATCH: Color32 = rgb(0x5c3f1b);
pub const MATCH_EDGE: Color32 = rgb(0xffd58c);

pub struct DiffInk {
    pub line: Color32,
    pub word: Color32,
    pub number: Color32,
    pub sign: Color32,
}

pub const DIFF: [DiffInk; 2] = [
    DiffInk {
        line: rgb(0x391f2b),
        word: rgb(0x612b3c),
        number: rgb(0xdf98a6),
        sign: MINUS,
    },
    DiffInk {
        line: rgb(0x11312d),
        word: rgb(0x134c40),
        number: rgb(0x85c7b0),
        sign: PLUS,
    },
];

/// The syntax worker uses the same foreground as the first, unstyled frame.
/// Leave red and green to the diff markers.
pub fn syntax() -> syntect::highlighting::Theme {
    use syntect::highlighting::{Color, StyleModifier, Theme, ThemeItem};
    let syn_color = |c: Color32| Color {
        r: c.r(),
        g: c.g(),
        b: c.b(),
        a: 255,
    };
    let mut theme = Theme::default();
    theme.settings.foreground = Some(syn_color(CODE));
    let palette = [
        ("comment, punctuation.definition.comment", rgb(0xadb2c9)),
        ("keyword, storage, variable.language", rgb(0xd5afff)),
        ("keyword.operator, punctuation.accessor", rgb(0xb2b6d2)),
        (
            "entity.name.function, support.function, variable.function, meta.function-call",
            rgb(0x9ec6ff),
        ),
        (
            "entity.name.type, entity.name.class, support.type, support.class, storage.type.primitive, entity.other.inherited-class",
            rgb(0x88dce4),
        ),
        ("string, markup.inline.raw", rgb(0xeed99e)),
        ("constant, entity.name.tag, markup.heading", rgb(0xffbd99)),
        (
            "constant.character.escape, entity.other.attribute-name, support.constant, variable.parameter",
            rgb(0xf1b6d9),
        ),
    ];
    theme.scopes = palette
        .into_iter()
        .map(|(scope, color)| ThemeItem {
            scope: scope.parse().expect("valid syntax scope"),
            style: StyleModifier {
                foreground: Some(syn_color(color)),
                ..Default::default()
            },
        })
        .collect();
    theme
}

pub fn label(t: impl Into<String>, c: Color32) -> RichText {
    RichText::new(t).color(c).size(13.)
}

pub fn button(ui: &mut Ui, t: impl Into<String>, on: bool) -> Response {
    ui.add(
        Button::new(label(t, if on { ACCENT } else { FG }))
            .selected(on)
            .frame_when_inactive(on)
            .stroke(Stroke::NONE)
            .min_size(vec2(0., 27.)),
    )
}

pub fn install(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    for (family, path, key) in [
        (
            FontFamily::Monospace,
            "/usr/share/fonts/TTF/Hack-Regular.ttf",
            "Hack",
        ),
        (
            FontFamily::Proportional,
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "Noto",
        ),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            defs.font_data
                .insert(key.into(), std::sync::Arc::new(FontData::from_owned(bytes)));
            defs.families
                .get_mut(&family)
                .unwrap()
                .insert(0, key.into());
        }
    }
    if let Ok(bytes) = std::fs::read("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc") {
        defs.font_data.insert(
            "CJK".into(),
            std::sync::Arc::new(FontData::from_owned(bytes)),
        );
        for family in [FontFamily::Monospace, FontFamily::Proportional] {
            defs.families.get_mut(&family).unwrap().push("CJK".into());
        }
    }
    ctx.set_fonts(defs);
    ctx.set_theme(Theme::Dark);
    ctx.global_style_mut(|s| {
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = POPUP;
        v.window_stroke = Stroke::new(1., BORDER);
        v.extreme_bg_color = FIELD;
        v.override_text_color = Some(FG);
        v.weak_text_color = Some(DIM);
        v.selection.bg_fill = rgb(0x393453);
        v.selection.stroke.color = ACCENT;
        v.hyperlink_color = ACCENT;
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1., BORDER);
        // Keep the content rect fixed when pressing or opening a control.
        for (state, fill) in [
            (&mut w.inactive, rgb(0x232437)),
            (&mut w.hovered, BORDER),
            (&mut w.active, rgb(0x383651)),
            (&mut w.open, rgb(0x383651)),
        ] {
            state.expansion = 0.;
            state.bg_stroke = Stroke::NONE;
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.fg_stroke.color = DIM;
            state.corner_radius = CornerRadius::same(5);
        }
        w.active.fg_stroke.color = FG;
        w.inactive.bg_fill = rgb(0x41435d);
        s.spacing.scroll.kinetic.rubber_band = false;
        s.spacing.button_padding = vec2(9., 4.);
        s.spacing.item_spacing = vec2(6., 5.);
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readable(text: Color32, bg: Color32) {
        let luminance = |c| {
            let c = Rgba::from(c);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
        };
        let ratio = luminance(text) / luminance(bg);
        let contrast = ratio.max(1.0 / ratio);
        assert!(
            contrast >= 4.5,
            "{text:?} on {bg:?} has {contrast:.2}:1 contrast"
        );
    }

    #[test]
    fn tree_and_picker_ink() {
        for (ink, backgrounds) in [
            (ON_DARK, [PANEL, POPUP, HOVER]),
            // Darkest stops in foil.wgsl. The etching only adds light.
            (ON_FOIL, [rgb(0x8ca1ff), rgb(0xc5a5ff), Color32::WHITE]),
        ] {
            for color in [ink.fg, ink.dim, ink.accent, ink.plus, ink.minus] {
                for bg in backgrounds {
                    readable(color, bg);
                }
            }
        }
    }

    #[test]
    fn syntax_survives_highlights() {
        let mut backgrounds = vec![BG, BG.blend(LINE_FOCUS), MATCH, CURRENT_MATCH, SELECTION];
        readable(GUTTER, BG.blend(LINE_FOCUS));
        for diff in DIFF {
            let focus = diff.line.blend(LINE_FOCUS);
            readable(diff.number, focus);
            readable(diff.sign, focus);
            backgrounds.extend([diff.line, focus, diff.word]);
        }
        let theme = syntax();
        for color in theme
            .scopes
            .iter()
            .filter_map(|s| s.style.foreground)
            .chain(theme.settings.foreground)
        {
            for &bg in &backgrounds {
                readable(Color32::from_rgb(color.r, color.g, color.b), bg);
            }
        }
    }
}
