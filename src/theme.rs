//! Dark surfaces and foregrounds shared by the UI and syntax worker.
use eframe::egui::*;

const fn rgb(hex: u32) -> Color32 {
    let [_, r, g, b] = hex.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

pub const BG: Color32 = rgb(0x08090e);
pub const FIELD: Color32 = rgb(0x07080d);
pub const HEADER: Color32 = rgb(0x0c0d15);
pub const PANEL: Color32 = rgb(0x0f1019);
pub const BAR: Color32 = rgb(0x12131e);
pub const POPUP: Color32 = rgb(0x141521);
pub const BORDER: Color32 = rgb(0x272938);
pub const HOVER: Color32 = rgb(0x1d1f2e);
pub const FG: Color32 = rgb(0xeeedf8);
pub const DIM: Color32 = rgb(0xa6a9c2);
pub const ACCENT: Color32 = rgb(0xcbc0ff);
pub const PLUS: Color32 = rgb(0x7de5b1);
pub const MINUS: Color32 = rgb(0xff969d);

pub const BOLD: &str = "bold";

pub struct RowInk {
    pub fg: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub plus: Color32,
    pub minus: Color32,
}

pub const NORMAL: RowInk = RowInk {
    fg: FG,
    dim: DIM,
    accent: ACCENT,
    plus: PLUS,
    minus: MINUS,
};
pub const SELECTED: RowInk = RowInk {
    fg: Color32::WHITE,
    dim: rgb(0xced3ec),
    accent: rgb(0xe4ddff),
    plus: rgb(0x91f6c3),
    minus: rgb(0xffbdc1),
};

pub const CODE: Color32 = rgb(0xe2e6f4);
pub const GUTTER: Color32 = rgb(0x84869f);
pub const KNOWN: Color32 = rgb(0x151b27);
pub const MOVE_INK: Color32 = rgb(0x9eb7d5);
pub const LINE_FOCUS: Color32 = Color32::from_rgba_premultiplied(16, 16, 23, 23);
pub const CARET: Color32 = rgb(0xf3edff);
pub const OCCURRENCE: Color32 = rgb(0x263954);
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
        line: rgb(0x301924),
        word: rgb(0x592536),
        number: rgb(0xdf98a6),
        sign: MINUS,
    },
    DiffInk {
        line: rgb(0x0c2925),
        word: rgb(0x104638),
        number: rgb(0x85c7b0),
        sign: PLUS,
    },
];

// Keep the same roles in file contents, hover signatures and structured views.
pub const COMMENT: Color32 = rgb(0xaab3c8);
pub const KEYWORD: Color32 = rgb(0xff90b9);
pub const MODIFIER: Color32 = rgb(0xc9a4ff);
pub const TYPE: Color32 = rgb(0xffcf80);
pub const FUNCTION: Color32 = rgb(0x61e3eb);
pub const MEMBER: Color32 = rgb(0x84baff);
pub const PARAMETER: Color32 = rgb(0xf6a7ea);
pub const CONSTANT: Color32 = rgb(0xff9f74);
pub const STRING: Color32 = rgb(0xc6e98e);
pub const PUNCTUATION: Color32 = rgb(0xabb5cd);

/// One of the 256 colors a program can choose from. The first ones are named,
/// so they take the ink that fits here.
pub fn terminal(color: u8) -> Color32 {
    let cube = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
    match color {
        0 | 8 => DIM,
        1 | 9 => MINUS,
        2 | 10 => PLUS,
        3 | 11 => TYPE,
        4 | 12 => MEMBER,
        5 | 13 => PARAMETER,
        6 | 14 => FUNCTION,
        7 | 15 => CODE,
        16..=231 => {
            let n = color - 16;
            legible(Color32::from_rgb(
                cube(n / 36),
                cube(n / 6 % 6),
                cube(n % 6),
            ))
        }
        _ => legible(Color32::from_gray(8 + 10 * (color - 232))),
    }
}

/// Lighten a color from elsewhere until it can be read on a dark surface.
pub fn legible(color: Color32) -> Color32 {
    (0..=10)
        .map(|n| color.lerp_to_gamma(FG, n as f32 / 10.))
        .find(|c| Rgba::from(*c).intensity() > 0.25)
        .unwrap_or(FG)
}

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
        ("comment, punctuation.definition.comment", COMMENT),
        (
            "punctuation.separator, punctuation.terminator, punctuation.accessor, punctuation.section, punctuation.definition.generic, punctuation.definition.block, punctuation.brackets, meta.brace",
            PUNCTUATION,
        ),
        ("keyword, storage, entity.name.tag", KEYWORD),
        (
            "storage.modifier, variable.language, keyword.operator, storage.type.string",
            MODIFIER,
        ),
        (
            "entity.name.function, support.function, variable.function, support.macro, variable.annotation, entity.name.attribute, meta.function-call.identifier",
            FUNCTION,
        ),
        (
            "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.impl, entity.name.union, entity.name.namespace, support.type, support.class, storage.type.primitive, storage.type.c, storage.type.go, entity.other.inherited-class, entity.name.table.toml",
            TYPE,
        ),
        (
            "variable.other.member, variable.other.readwrite.member, variable.object.property, variable.other.property, support.variable.property, meta.object-literal.key, entity.other.attribute-name, entity.name.tag.yaml, entity.name.tag.toml, meta.tag.key.toml string, variable.other.env, variable.parameter.name.nix",
            MEMBER,
        ),
        (
            "variable.parameter, meta.annotation.parameters, constant.other.placeholder, punctuation.definition.template-expression",
            PARAMETER,
        ),
        ("string, markup.raw.inline", STRING),
        ("meta.embedded.line, meta.interpolation", CODE),
        ("constant, support.constant, markup.heading", CONSTANT),
        ("constant.character.escape", KEYWORD),
        ("markup.inserted", PLUS),
        ("markup.deleted", MINUS),
        ("meta.diff.range", FUNCTION),
        ("meta.diff.header", MEMBER),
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

pub fn size_label(n: u64) -> String {
    for (unit, bytes) in [("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)] {
        if n >= bytes {
            return format!("{:.1} {unit}", n as f64 / bytes as f64);
        }
    }
    format!("{n} B")
}

pub fn measure(ui: &Ui, text: &str) -> f32 {
    measure_at(ui, text, 13.)
}

pub fn measure_at(ui: &Ui, text: &str, size: f32) -> f32 {
    measure_font(ui, text, FontId::proportional(size))
}

pub fn measure_font(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, FG)
        .size()
        .x
}

/// The width of a picker or dialog. Leaves room for its frame and for some of
/// the window around it.
pub fn picker_width(ctx: &Context, most: f32) -> f32 {
    (ctx.content_rect().width() - 56.).clamp(0., most)
}

/// A file can have a line break in its name, which must not spill into the
/// row below.
pub fn one_line(name: &str) -> std::borrow::Cow<'_, str> {
    if !name.chars().any(char::is_control) {
        return name.into();
    }
    let mut text = String::new();
    for c in name.chars() {
        if c.is_control() {
            text.extend(c.escape_default());
        } else {
            text.push(c);
        }
    }
    text.into()
}

// Keep the beginning. A sentence says less from the middle on.
pub fn cut(ui: &Ui, text: &str, width: f32, size: f32, color: Color32) -> std::sync::Arc<Galley> {
    let font = FontId::proportional(size);
    let mut job = text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = text::TextWrapping::truncate_at_width(width.max(0.));
    ui.painter().layout_job(job)
}

pub fn fit(ui: &Ui, text: &str, width: f32) -> String {
    fit_at(ui, text, width, 13.)
}

/// A name such as `Cart::add`. Its type goes first where there is no room, and
/// a few letters say less than nothing.
pub fn fit_within(ui: &Ui, name: &str, width: f32, size: f32) -> Option<String> {
    if measure_at(ui, name, size) <= width {
        return Some(name.to_owned());
    }
    let own = match crate::usage::title(name) {
        true => name,
        false => name.rsplit(['.', ':']).next().unwrap_or(name),
    };
    (width >= 90.).then(|| fit_at(ui, own, width, size))
}

// Keep both ends of a name, clipping at grapheme boundaries. Balance
// their visual widths even when the two sides use different scripts.
pub fn fit_at(ui: &Ui, text: &str, width: f32, size: f32) -> String {
    fit_font(ui, text, width, FontId::proportional(size))
}

pub fn fit_font(ui: &Ui, text: &str, width: f32, font: FontId) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let text = &*one_line(text);
    if measure_font(ui, text, font.clone()) <= width {
        return text.to_owned();
    }
    let mut parts = text.grapheme_indices(true);
    let (mut start, mut end) = (0, text.len());
    let room = width - measure_font(ui, "…", font.clone());
    if room < 0. {
        return String::new();
    }
    ui.fonts_mut(|fonts| {
        let room = room - 2.;
        let (mut left, mut right) = (0., 0.);
        while let Some((pos, grapheme)) = if left <= right {
            parts.next()
        } else {
            parts.next_back()
        } {
            let advance = grapheme
                .chars()
                .map(|c| fonts.glyph_width(&font, c))
                .sum::<f32>();
            if left + right + advance > room {
                break;
            }
            if pos == start {
                start += grapheme.len();
                left += advance;
            } else {
                end = pos;
                right += advance;
            }
        }
    });
    format!("{}…{}", &text[..start], &text[end..])
}

pub fn label(t: impl Into<String>, c: Color32) -> RichText {
    RichText::new(t).color(c).size(13.)
}

/// Text to click. Its letters can't be selected, or else Ctrl+C would go on
/// copying them after the click.
pub fn link(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    let link = Label::new(text).selectable(false).sense(Sense::click());
    ui.add(link).on_hover_cursor(CursorIcon::PointingHand)
}

// ScrollArea hashes its salt before passing it to make_persistent_id.
pub fn scroll_top(ui: &Ui, salt: impl AsIdSalt) -> f32 {
    let id = ui.make_persistent_id(IdSalt::new(salt));
    scroll_area::State::load(ui.ctx(), id).map_or(0., |s| s.clamped_offset().y)
}

// Reveal the selected row without moving its neighbours unnecessarily.
// Wheel scrolling remains independent of the selection.
pub fn row_list(
    ui: &Ui,
    salt: impl AsIdSalt,
    height: f32,
    viewport: f32,
    reveal: Option<usize>,
) -> ScrollArea {
    let list = ScrollArea::vertical().id_salt(&salt);
    let Some(row) = reveal else {
        return list;
    };
    let offset = scroll_top(ui, salt);
    let top = row as f32 * height;
    let room = (viewport - height).max(0.);
    list.vertical_scroll_offset(offset.clamp((top - room).max(0.), top))
}

// Opening Find or a picker selects its seed. A quick replacement should
// work the same from the keyboard in each of these fields.
pub fn search_field(ui: &mut Ui, edit: TextEdit<'_>, focus: bool) -> Response {
    // Up and Down belong to the results. The text would jump to its ends.
    let arrows: Vec<_> = ui.input_mut(|i| {
        let arrow = |e: &mut Event| {
            crate::keys::press(e).is_some_and(|(key, modifiers, _)| {
                matches!(key, Key::ArrowUp | Key::ArrowDown) && modifiers.is_none()
            })
        };
        i.events.extract_if(.., arrow).collect()
    });
    let mut field = edit.show(ui);
    ui.input_mut(|i| i.events.extend(arrows));
    let response = field.response.response;
    if focus {
        response.request_focus();
        // A reused field can already have accepted the next keystrokes.
        // Its galley can still describe the empty input from before them.
        if !response.changed() {
            field
                .state
                .cursor
                .set_char_range(Some(text::CCursorRange::select_all(&field.galley)));
            field.state.store(ui.ctx(), response.id);
        }
    }
    response
}

/// An entry of a menu to choose one value from. egui closes the menu on a
/// click, but not on Enter.
pub fn menu_value<'a, T: PartialEq>(
    ui: &mut Ui,
    value: &mut T,
    this: T,
    text: impl IntoAtoms<'a>,
) -> Response {
    let item = ui.selectable_value(value, this, text);
    if item.clicked() {
        ui.close();
    }
    // Both are filled. The outline tells the keyboard's entry from the value.
    if item.has_focus() {
        let stroke = Stroke::new(1., ACCENT);
        (ui.painter()).rect_stroke(item.rect, 4, stroke, StrokeKind::Inside);
    }
    item
}

/// A tooltip that doesn't cover the rows below.
pub fn beside(response: &Response, row: Rect) -> Tooltip<'_> {
    let mut tip = Tooltip::for_enabled(response);
    tip.popup = tip.popup.anchor(row).align(RectAlign::RIGHT_START);
    tip
}

/// Room for the longest of these texts.
pub fn widest(ui: &Ui, texts: &[String]) -> f32 {
    let widths = texts.iter().map(|text| measure(ui, text));
    widths.fold(0., f32::max) + 4.
}

/// Text that can change without moving what follows it.
pub fn steady(ui: &mut Ui, text: RichText, width: f32) -> Response {
    let layout = Layout::left_to_right(Align::Center);
    ui.allocate_ui_with_layout(vec2(width, 27.), layout, |ui| {
        ui.set_min_width(width);
        ui.add(Label::new(text).truncate())
    })
    .inner
}

/// Shows that something is still running.
pub fn spinner(ui: &mut Ui, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_spinner(ui, rect);
    response
}

// Turn in steps. Each one redraws the whole window, and whatever we are
// waiting for needs the processor more than a smooth motion does.
pub fn paint_spinner(ui: &Ui, rect: Rect) {
    const DOTS: usize = 8;
    if !ui.is_rect_visible(rect) {
        return;
    }
    let turn = ui.input(|i| i.time) * DOTS as f64;
    // egui wakes up to a frame early.
    let step = (turn + 0.2).floor();
    ui.ctx()
        .request_repaint_after_secs(((step + 1. - turn) / DOTS as f64) as f32);
    let dot = rect.height().min(rect.width()) / 10.;
    let radius = 4. * dot;
    for i in 0..DOTS {
        let angle = Vec2::angled(std::f32::consts::TAU * i as f32 / DOTS as f32);
        let age = (step as usize + DOTS - i) % DOTS;
        let ink = ACCENT.gamma_multiply(1. - 0.8 * (age as f32 / DOTS as f32).sqrt());
        ui.painter()
            .circle_filled(rect.center() + radius * angle, dot, ink);
    }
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
    // egui bundles Hack and asks the OS for missing glyphs on demand.
    defs.font_data.insert(
        "Noto".into(),
        std::sync::Arc::new(FontData::from_static(include_bytes!(
            "../assets/NotoSans-Regular.ttf"
        ))),
    );
    defs.font_data.insert(
        "Noto Bold".into(),
        std::sync::Arc::new(FontData::from_static(include_bytes!(
            "../assets/NotoSans-Bold.ttf"
        ))),
    );
    let regular = defs.families.get_mut(&FontFamily::Proportional).unwrap();
    let mut bold = regular.clone();
    regular.insert(0, "Noto".into());
    bold.insert(0, "Noto Bold".into());
    defs.families.insert(FontFamily::Name(BOLD.into()), bold);
    ctx.set_fonts(defs);
    ctx.set_theme(Theme::Dark);
    ctx.options_mut(|o| {
        // A notch of the wheel moves three rows or zooms by an eighth.
        let notch = 3. * crate::view::HEIGHT;
        o.input_options.line_scroll_speed = notch;
        o.input_options.scroll_zoom_speed = 1.125_f32.ln() / notch;
    });
    ctx.global_style_mut(|s| {
        s.animation_time = 0.;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = POPUP;
        v.window_stroke = Stroke::new(1., BORDER);
        v.extreme_bg_color = FIELD;
        v.override_text_color = Some(FG);
        v.weak_text_color = Some(DIM);
        v.selection.bg_fill = rgb(0x2d2946);
        v.selection.stroke.color = ACCENT;
        v.hyperlink_color = ACCENT;
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1., BORDER);
        // Keep the content rect fixed when pressing or opening a control.
        for (state, fill) in [
            (&mut w.inactive, rgb(0x1b1d2b)),
            (&mut w.hovered, BORDER),
            (&mut w.active, rgb(0x2f2c46)),
            (&mut w.open, rgb(0x2f2c46)),
        ] {
            state.expansion = 0.;
            state.bg_stroke = Stroke::NONE;
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.fg_stroke.color = DIM;
            state.corner_radius = CornerRadius::same(5);
        }
        w.active.fg_stroke.color = FG;
        w.inactive.bg_fill = rgb(0x35384e);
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
    fn names_stay_on_one_line() {
        assert_eq!(one_line("a \"b\"\n\tc\u{1b}"), r#"a "b"\n\tc\u{1b}"#);
    }

    #[test]
    fn tree_and_picker_ink() {
        for (ink, backgrounds) in [
            (NORMAL, [PANEL, POPUP, HOVER]),
            // Interior of the selected row, including a margin for the moving light.
            (SELECTED, [rgb(0x554f93), rgb(0x343b5e), rgb(0x62477c)]),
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
        let mut backgrounds = vec![
            BG,
            BG.blend(LINE_FOCUS),
            MATCH,
            CURRENT_MATCH,
            OCCURRENCE,
            SELECTION,
        ];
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
