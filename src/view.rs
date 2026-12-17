use crate::{
    document::{Line, Mode, Picture, Text},
    lsp::Position,
    moves::{self, Link},
    search::Hit,
    selection::Selection,
};
use eframe::egui::{text::LayoutJob, *};

pub const BG: Color32 = Color32::from_rgb(19, 22, 28);
pub const PANEL: Color32 = Color32::from_rgb(25, 29, 36);
pub const BORDER: Color32 = Color32::from_rgb(46, 52, 63);
pub const FG: Color32 = Color32::from_rgb(220, 225, 236);
pub const DIM: Color32 = Color32::from_rgb(145, 156, 175);
pub const ACCENT: Color32 = Color32::from_rgb(158, 181, 255);
pub const SELECT: Color32 = Color32::from_rgb(43, 55, 80);
pub const PLUS: Color32 = Color32::from_rgb(111, 217, 169);
pub const MINUS: Color32 = Color32::from_rgb(255, 144, 148);
pub const HEIGHT: f32 = 22.;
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
pub fn fonts(ctx: &Context) {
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
        s.visuals.panel_fill = BG;
        s.visuals.window_fill = PANEL;
        s.visuals.extreme_bg_color = BG;
        s.visuals.override_text_color = Some(FG);
        s.visuals.selection.bg_fill = SELECT;
        s.visuals.selection.stroke.color = ACCENT;
        s.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1., BORDER);
        s.visuals.widgets.hovered.weak_bg_fill = BORDER;
        // egui compensates for frame strokes by reducing its inner margin.
        // Overriding the stroke later on the button used to shrink it on press.
        s.visuals.widgets.active.bg_stroke = Stroke::NONE;
        s.visuals.widgets.hovered.bg_stroke = Stroke::NONE;
        s.spacing.scroll.kinetic.rubber_band = false;
        s.visuals.widgets.inactive.weak_bg_fill = BORDER;
        s.visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        s.spacing.button_padding = vec2(9., 4.);
        s.spacing.item_spacing = vec2(6., 5.);
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.));
    });
}
#[derive(Default)]
pub struct View {
    pub mode: Mode,
    pub split: bool,
    pub split_fraction: f32,
    pub offset: Option<Vec2>,
    pub scroll: Vec2,
    pub turn: i8,
    pub landing: Option<(bool, usize)>,
    pub copying: bool,
    pub follow: Option<(Link, usize)>,
    pub focus: Option<usize>,
    pub find: crate::find::Find,
    pub options: crate::pages::Options,
    pub wipe: bool,
    pub fraction: f32,
    pub preferred_column: Option<usize>,
    pub selection: Option<Selection>,
}
impl View {
    pub fn top(&self) -> usize {
        (self.scroll.y / HEIGHT) as usize
    }
    pub fn rows<'a>(&self, t: &'a Text) -> &'a [crate::document::Row] {
        if self.split && self.mode == Mode::Compare {
            &t.split
        } else {
            &t.unified
        }
    }
    pub fn jump(&mut self, t: &Text, line: Option<usize>) {
        let rows = self.rows(t);
        self.focus = if let Some(n) = line {
            rows.iter().position(|r| {
                if self.mode == Mode::Previous {
                    r.a.is_some_and(|i| t.number(0, i) == n)
                } else {
                    r.b.is_some_and(|i| t.number(1, i) == n)
                }
            })
        } else {
            rows.iter().position(|r| r.changed)
        };
        self.offset = Some(vec2(
            0.,
            self.focus.unwrap_or(0).saturating_sub(6) as f32 * HEIGHT,
        ));
    }
    pub fn step(&mut self, t: &Text, back: bool) {
        let rows = self.rows(t);
        if rows.is_empty() {
            return;
        }
        let pos = self.focus.unwrap_or(self.top()).min(rows.len() - 1);
        for k in 1..=rows.len() {
            let i = if back {
                (pos + rows.len() - k) % rows.len()
            } else {
                (pos + k) % rows.len()
            };
            let r = rows[i];
            if r.changed && (i == 0 || !rows[i - 1].changed) {
                self.focus = Some(i);
                self.selection = None;
                self.offset = Some(vec2(self.scroll.x, i.saturating_sub(6) as f32 * HEIGHT));
                break;
            }
        }
    }
    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: &Text,
        hit: &Hit,
        old: &str,
        links: &[Link],
        active: bool,
    ) -> Option<Position> {
        let mut jump = None;
        let rows = self.rows(t);
        if rows.is_empty() {
            ui.centered_and_justified(|ui| ui.label("Empty file"));
            return None;
        }
        let split = self.split && self.mode == Mode::Compare;
        let unified = !split && self.mode == Mode::Compare;
        let hex = t.book.as_ref().is_some_and(|b| b.hex);
        let w = ui.available_width();
        let left = ui.available_rect_before_wrap().left();
        let reveal = std::mem::take(&mut self.find.reveal);
        if reveal && let Some(row) = self.find.active_row() {
            self.focus = None;
            let visible = (ui.available_height() / HEIGHT) as usize;
            if row < self.top() || row >= self.top() + visible.saturating_sub(1) {
                self.offset = Some(vec2(self.scroll.x, row.saturating_sub(6) as f32 * HEIGHT));
            }
        }
        let keys = active && !ui.ctx().egui_wants_keyboard_input();
        let mut moved = false;
        let visible = ((ui.available_height() / HEIGHT) as usize)
            .saturating_sub(1)
            .max(1);
        let top = self.top();
        let initial = self
            .focus
            .filter(|&row| row >= top && row < top + visible)
            .or(self.focus.filter(|_| self.offset.is_some()))
            .unwrap_or(top)
            .min(rows.len() - 1);
        let cursor = self.selection.get_or_insert_with(|| {
            Selection::caret(
                t.page,
                split.then_some(usize::from(rows[initial].b.is_some())),
                (initial, 0),
            )
        });
        if keys && !cursor.dragging {
            ui.input(|input| {
                for event in &input.events {
                    if let Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                        && !modifiers.alt
                        && matches!(
                            key,
                            Key::ArrowLeft
                                | Key::ArrowRight
                                | Key::ArrowUp
                                | Key::ArrowDown
                                | Key::Home
                                | Key::End
                                | Key::PageUp
                                | Key::PageDown
                        )
                    {
                        if cursor.head_page != t.page {
                            cursor.enter(t, rows, false, modifiers.shift, 0);
                            if cursor.head_page != t.page {
                                continue;
                            }
                        }
                        self.turn = cursor.move_key(
                            t,
                            rows,
                            *key,
                            *modifiers,
                            visible,
                            &mut self.preferred_column,
                        );
                        if modifiers.command
                            && matches!(key, Key::Home | Key::End)
                            && t.book.is_some()
                        {
                            self.turn = if *key == Key::Home { -2 } else { 2 };
                        }
                        if self.turn != 0 {
                            let col = match key {
                                Key::ArrowLeft | Key::End => usize::MAX,
                                Key::ArrowRight | Key::Home => 0,
                                _ => self.preferred_column.unwrap_or(cursor.head.1),
                            };
                            self.landing = Some((modifiers.shift, col));
                        }
                        moved = true;
                    }
                }
            });
            if moved {
                let row = cursor.head.0;
                self.focus = Some(row);
                if row < top || row >= top + visible {
                    self.offset = Some(vec2(
                        self.scroll.x,
                        if row < top { row } else { row + 1 - visible } as f32 * HEIGHT,
                    ));
                }
            }
            if !hex && cursor.head_page == t.page && ui.input(|i| i.key_pressed(Key::F12)) {
                let (i, col) = cursor.head;
                let r = rows[i];
                let side = cursor.pane.unwrap_or(usize::from(r.b.is_some()));
                if let Some(n) = [r.a, r.b][side]
                    && let Some((column, word)) = identifier(&t.lines[side][n].raw, col)
                {
                    jump = Some(Position {
                        line: t.number(side, n),
                        column,
                        word,
                        base: side == 0,
                        path: if side == 0 {
                            old.to_owned()
                        } else {
                            hit.path.clone()
                        },
                    });
                }
            }
        }
        let mut scroll = ScrollArea::both()
            .auto_shrink([false, false])
            .id_salt(("code", &hit.path, self.mode));
        if let Some(i) = self.offset.take() {
            scroll = scroll.scroll_offset(i);
        }
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let split_at = divider_position(ui.available_rect_before_wrap(), self.split_fraction);
        let widths = if split {
            [split_at - left, left + w - split_at]
        } else {
            [w; 2]
        };
        let notes = move_columns(links, self.mode, unified, hex, widths);
        // Keep space for code in split panes, including when a move label
        // and a long line number are both present.
        let min_digits = if notes == [0.; 2] { 5 } else { 3 };
        let digits = (0..2)
            .map(|s| t.numbers[s].last().map_or(t.lines[s].len(), |n| n + 1))
            .max()
            .unwrap_or(0)
            .max(1)
            .ilog10()
            + 1;
        let column = 11. + 7. * digits.max(min_digits) as f32;
        let numbers = if hex {
            20.
        } else if unified {
            column * 2. + 19.
        } else {
            column + 19.
        };
        let code_width = (0..2)
            .map(|s| widths[s] - numbers - notes[s])
            .fold(w, f32::min);
        let width = w + (8. + t.max_width as f32 * 8.6 - code_width).max(0.);
        let viewport = ui.available_rect_before_wrap();
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let pressing = ui.input(|i| i.pointer.primary_pressed());
        let down = ui.input(|i| i.pointer.primary_down());
        let wheel = if ui.rect_contains_pointer(viewport) {
            ui.input(|i| i.smooth_scroll_delta.y)
        } else {
            0.
        };
        let out = scroll.show_rows(ui, HEIGHT, rows.len(), |ui, range| {
            ui.set_min_width(width);
            // Label each run once. When scrolled into the middle of a move,
            // keep its destination on the first fully visible line.
            let mut labeled = [None; 2];
            for i in range {
                let row = rows[i];
                let (rect, _) = ui.allocate_exact_size(vec2(width, HEIGHT), Sense::hover());
                let painter = ui.painter();
                let sides = if split {
                    0..2
                } else if row.b.is_some() {
                    1..2
                } else {
                    0..1
                };
                for side in sides {
                    let n = if side == 0 { row.a } else { row.b };
                    let dx = left - rect.left();
                    let mut r = Rect::from_min_size(pos2(left, rect.top()), vec2(w, HEIGHT));
                    if split {
                        r = pane(r, split_at, side);
                    }
                    let note = notes[side];
                    let gutter = numbers + note;
                    let link = n
                        .filter(|_| note > 0. && (row.changed || self.mode != Mode::Compare))
                        .and_then(|n| moves::at(links, side, t.number(side, n)));
                    // Single-revision views have no diff rows. Show the sign of
                    // a moved range there as well, including added/deleted files.
                    let changed = row.changed || link.is_some();
                    if changed {
                        painter.rect_filled(
                            r,
                            0,
                            match (n, side) {
                                (None, _) => PANEL,
                                (_, 0) => Color32::from_rgb(56, 33, 40),
                                _ => Color32::from_rgb(22, 51, 43),
                            },
                        );
                    }
                    if self.focus == Some(i) {
                        painter.rect_filled(
                            r,
                            0,
                            Color32::from_rgba_unmultiplied(133, 160, 240, 20),
                        );
                        painter.rect_filled(
                            Rect::from_min_size(r.min, vec2(2., HEIGHT)),
                            0,
                            ACCENT,
                        );
                    }
                    let Some(n) = n else { continue };
                    let at = |x: f32| pos2(r.left() + x, r.center().y);
                    for (j, m) in [row.a, row.b].into_iter().enumerate() {
                        if hex || (split && j != side) {
                            continue;
                        }
                        if let Some(m) = m {
                            painter.text(
                                at(note + column - 2.
                                    + if unified { column * j as f32 } else { 0. }),
                                Align2::RIGHT_CENTER,
                                (t.number(j, m) + 1).to_string(),
                                FontId::monospace(11.5),
                                Color32::from_rgb(116, 129, 150),
                            );
                        }
                    }
                    if changed {
                        painter.text(
                            at(gutter - 10.),
                            Align2::CENTER_CENTER,
                            if side == 0 { "−" } else { "+" },
                            FontId::monospace(14.),
                            if side == 0 { MINUS } else { PLUS },
                        );
                    }
                    let line = &t.lines[side][n];
                    let galley = painter.layout_job(layout(line));
                    let origin = pos2(
                        r.left() + gutter + 4. - dx,
                        r.center().y - galley.size().y * 0.5,
                    );
                    let response = ui
                        .interact(r, ui.scope_id().with((i, side)), Sense::click_and_drag())
                        .on_hover_cursor(CursorIcon::Text);
                    let mut over_link = false;
                    if let Some(link) = link {
                        let line = t.number(side, n);
                        let show = labeled[side] != Some(link.here.start)
                            && r.top() >= ui.clip_rect().top() - 0.5;
                        if show {
                            labeled[side] = Some(link.here.start);
                        }
                        let mut margin = r;
                        margin.max.x = margin.left() + note;
                        move_note(painter, margin, link, line, show);
                        if response
                            .hover_pos()
                            .is_some_and(|p| p.x < r.left() + gutter)
                        {
                            over_link = true;
                            response
                                .clone()
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(link.label());
                            if response.clicked() {
                                self.follow = Some((link.clone(), link.destination(line)))
                            }
                        }
                    }
                    let column = |p: Pos2| -> usize {
                        galley
                            .cursor_from_pos(vec2(p.x - origin.x, galley.size().y / 2.))
                            .index
                            .into()
                    };
                    if pressing
                        && !over_link
                        && (response.is_pointer_button_down_on() || response.clicked())
                        && !ui.input(|s| s.modifiers.command)
                        && let Some(ptr) = ui.input(|s| s.pointer.press_origin()).or(pointer)
                    {
                        self.focus = Some(i);
                        self.preferred_column = None;
                        if ui.input(|s| s.modifiers.shift)
                            && let Some(sel) = &mut self.selection
                            && sel.pane == split.then_some(side)
                        {
                            sel.dragging = true;
                        } else {
                            self.selection = Some(Selection::start(
                                t.page,
                                split.then_some(side),
                                (i, column(ptr)),
                            ));
                        }
                    }
                    if let Some(sel) = &mut self.selection
                        && sel.dragging
                        && sel.pane.is_none_or(|s| s == side)
                        && let Some(ptr) = pointer
                    {
                        let y = ptr.y.clamp(viewport.top(), viewport.bottom() - 0.1);
                        if r.top() <= y && y < r.bottom() {
                            sel.whole = None;
                            sel.head_page = t.page;
                            sel.head = (i, column(ptr));
                            if response.triple_clicked() {
                                sel.anchor.1 = 0;
                                sel.head.1 = usize::MAX;
                            } else if response.double_clicked() {
                                sel.word(&line.raw);
                            }
                        }
                    }
                    if !hex
                        && response.hovered()
                        && let Some(ptr) = response.hover_pos()
                        && ptr.x >= r.left() + gutter
                        && ptr.x < origin.x + galley.size().x
                    {
                        let idx = galley.cursor_from_pos(ptr - origin).index;
                        if let Some((column, word)) = identifier(&line.raw, idx.into()) {
                            let cmd = ui.input(|s| s.modifiers.command);
                            if cmd {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            let base = side == 0;
                            let p = Position {
                                line: t.number(side, n),
                                column,
                                word,
                                base,
                                path: if base {
                                    old.to_owned()
                                } else {
                                    hit.path.clone()
                                },
                            };
                            if cmd && response.clicked() {
                                jump = Some(p);
                            }
                        }
                    }
                    if response.secondary_clicked() {
                        ui.ctx().copy_text(line.raw.clone());
                    }
                    let mut clip = r;
                    clip.min.x += gutter;
                    let code = painter.with_clip_rect(clip);
                    let x = |index: usize| {
                        if index == usize::MAX {
                            origin.x + galley.size().x + 5.
                        } else {
                            origin.x + galley.pos_from_cursor(text::CCursor::new(index)).left()
                        }
                    };
                    if let Some((from, to)) = line.highlight {
                        code.rect_filled(
                            Rect::from_x_y_ranges(x(from)..=x(to), r.y_range()),
                            2,
                            if side == 0 {
                                Color32::from_rgb(99, 47, 54)
                            } else {
                                Color32::from_rgb(31, 83, 62)
                            },
                        );
                    }
                    self.find.paint(i, side, &line.raw, |start, end, active| {
                        let (a, b) = (x(start), x(end));
                        let mark = Rect::from_x_y_ranges(a..=b.max(a + 2.), r.y_range())
                            .shrink2(vec2(0., 1.));
                        code.rect_filled(
                            mark,
                            2,
                            if active {
                                Color32::from_rgb(125, 77, 18)
                            } else {
                                Color32::from_rgb(78, 66, 34)
                            },
                        );
                        if active {
                            code.rect_stroke(
                                mark,
                                2,
                                Stroke::new(1., Color32::from_rgb(251, 194, 88)),
                                StrokeKind::Inside,
                            );
                            if reveal && (a < clip.left() || b > clip.right()) {
                                self.offset =
                                    Some(vec2((dx + a - clip.left() - 24.).max(0.), self.scroll.y));
                                ui.ctx().request_repaint();
                            }
                        }
                    });
                    if let Some(span) = self
                        .selection
                        .as_ref()
                        .and_then(|s| s.range(t.page, i, side))
                    {
                        code.rect_filled(
                            Rect::from_x_y_ranges(x(span.start)..=x(span.end), r.y_range()),
                            0,
                            Color32::from_rgb(50, 81, 135),
                        );
                    }
                    if keys
                        && let Some(sel) = &self.selection
                        && sel.head_page == t.page
                        && sel.whole.is_none()
                        && sel.head.0 == i
                        && sel.pane.is_none_or(|s| s == side)
                    {
                        let cx = x(sel.head.1);
                        code.vline(
                            cx,
                            (r.top() + 2.)..=(r.bottom() - 2.),
                            Stroke::new(1.5, Color32::from_rgb(206, 221, 255)),
                        );
                        if moved && (cx < clip.left() + 2. || cx > clip.right() - 8.) {
                            let margin = if cx < clip.left() + 2. {
                                24.
                            } else {
                                (clip.width() - 28.).max(0.)
                            };
                            self.offset = Some(vec2(
                                (dx + cx - clip.left() - margin).max(0.),
                                self.scroll.y,
                            ));
                            ui.ctx().request_repaint();
                        }
                    }
                    code.galley(origin, galley, FG);
                }
            }
        });
        if t.book.is_some() {
            if wheel < 0. && self.scroll.y + out.inner_rect.height() >= out.content_size.y - 1. {
                self.turn = 1;
            } else if wheel > 0. && self.scroll.y <= 0. {
                self.turn = -1;
            }
        }
        self.scroll = out.state.clamped_offset();
        if let Some(offset) = &mut self.offset {
            offset.y = self.scroll.y;
        }
        if split {
            divider(ui, out.inner_rect, split_at, &mut self.split_fraction);
        }
        if let Some(sel) = &mut self.selection
            && sel.dragging
        {
            if !down {
                sel.dragging = false;
                ui.ctx().request_repaint();
            } else if let Some(ptr) = pointer {
                ui.ctx().set_cursor_icon(CursorIcon::Text);
                let dy = ptr.y - ptr.y.clamp(viewport.top(), viewport.bottom());
                if dy != 0. {
                    if dy > 0. && self.scroll.y + out.inner_rect.height() >= out.content_size.y - 1.
                    {
                        self.turn = 1;
                    } else if dy < 0. && self.scroll.y <= 0. {
                        self.turn = -1;
                    }
                    self.offset = Some(vec2(
                        self.scroll.x,
                        (self.scroll.y + dy.clamp(-HEIGHT * 3., HEIGHT * 3.)).max(0.),
                    ));
                }
                ui.ctx().request_repaint();
            }
        }
        if keys {
            if ui.input(|i| {
                i.events.iter().any(|e| {
                matches!(e,Event::Key{key:Key::A,pressed:true,modifiers,..} if modifiers.command)
            })
            }) && let Some(s) = &mut self.selection
            {
                s.whole = Some(s.pane.unwrap_or(usize::from(self.mode != Mode::Previous)));
                s.dragging = false;
                ui.ctx().request_repaint();
            }
            self.copying = ui.input(|i| i.events.contains(&Event::Copy))
                && self.selection.as_ref().is_some_and(|s| !s.empty());
        }
        jump
    }
}

// Reserve space only on sides with moves. Unified rows share an origin
// even when all links are in one direction. Links are sorted by side.
fn move_columns(
    links: &[Link],
    mode: Mode,
    unified: bool,
    hex: bool,
    widths: [f32; 2],
) -> [f32; 2] {
    if hex || links.is_empty() {
        return [0.; 2];
    }
    let sides = [links[0].side == 0, links[links.len() - 1].side == 1];
    std::array::from_fn(|i| {
        let side = match mode {
            Mode::Previous => 0,
            Mode::Current => 1,
            Mode::Compare => i,
        };
        if unified || sides[side] {
            (widths[i] * 0.25).clamp(48., 154.).round()
        } else {
            0.
        }
    })
}

fn move_note(painter: &Painter, margin: Rect, link: &Link, line: usize, show: bool) {
    let (direction, color) = if link.side == 0 {
        ("To", MINUS)
    } else {
        ("From", PLUS)
    };
    let x = margin.right() - 2.;
    painter.vline(
        x,
        margin.y_range(),
        Stroke::new(2., color.gamma_multiply(0.65)),
    );
    if !show {
        return;
    }
    let font = FontId::proportional(12.);
    let at = pos2(x - 8., margin.center().y);
    let align = Align2::RIGHT_CENTER;
    if margin.width() < 85. {
        painter.text(at, align, direction, font, color);
        return;
    }
    // Keep the destination line legible even for long paths. The tooltip
    // and Moves menu always expose the complete path and both ranges.
    let number = painter.text(
        at,
        align,
        format!(":{}", link.destination(line) + 1),
        font.clone(),
        color,
    );
    let layout = |path: &str| {
        let mut job =
            LayoutJob::simple_singleline(format!("{direction} {path}"), font.clone(), color);
        job.wrap =
            text::TextWrapping::truncate_at_width((number.left() - margin.left() - 8.).max(1.));
        painter.layout_job(job)
    };
    let mut galley = layout(&link.path);
    if galley.elided
        && let Some((_, name)) = link.path.rsplit_once('/')
    {
        galley = layout(name);
    }
    let rect = align.anchor_size(number.left_center(), galley.size());
    painter.galley(rect.min, galley, color);
}

fn layout(line: &Line) -> LayoutJob {
    let mut job = LayoutJob::default();
    let raw = &line.raw[..line.raw.floor_char_boundary(16384.min(line.raw.len()))];
    let mut append = |s: &str, c: Color32| {
        job.append(
            &s.replace('\t', "    "),
            0.,
            TextFormat::simple(FontId::monospace(14.), c),
        )
    };
    let mut start = 0;
    for &(end, color) in line.colors.get().into_iter().flatten() {
        let end = end.min(raw.len());
        append(&raw[start..end], color);
        start = end;
    }
    append(&raw[start..], FG);
    if raw.len() < line.raw.len() {
        append("   … [line clipped]", DIM);
    }
    job
}
pub fn identifier(line: &str, index: usize) -> Option<(usize, String)> {
    let mut offset = 0;
    let (byte, c) = line.char_indices().find(|(_, c)| {
        offset += if *c == '\t' { 4 } else { 1 };
        offset > index
    })?;
    let valid = |c: char| c.is_alphanumeric() || c == '_';
    if !valid(c) {
        return None;
    }
    let start = line[..byte].trim_end_matches(valid).len();
    let end = line[byte..]
        .find(|c| !valid(c))
        .map_or(line.len(), |i| byte + i);
    Some((
        line[..byte].encode_utf16().count(),
        line[start..end].to_owned(),
    ))
}

fn divider_position(r: Rect, fraction: f32) -> f32 {
    let edge = 140_f32.min(r.width() / 2.);
    r.left() + (fraction * r.width()).clamp(edge, r.width() - edge)
}

fn pane(mut r: Rect, x: f32, side: usize) -> Rect {
    if side == 0 {
        r.max.x = x;
    } else {
        r.min.x = x;
    }
    r
}

fn divider(ui: &Ui, r: Rect, x: f32, fraction: &mut f32) {
    let handle = Rect::from_x_y_ranges(x - 5. ..=x + 5., r.y_range());
    let res = ui
        .interact(
            handle,
            ui.scope_id().with("split-divider"),
            Sense::click_and_drag(),
        )
        .on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
    if res.double_clicked() {
        *fraction = 0.5;
        ui.ctx().request_repaint();
    } else if res.dragged()
        && let Some(ptr) = res.interact_pointer_pos()
    {
        *fraction = (divider_position(r, (ptr.x - r.left()) / r.width()) - r.left()) / r.width();
        ui.ctx().request_repaint();
    }
    let stroke = if res.hovered() || res.dragged() {
        Stroke::new(2., ACCENT)
    } else {
        Stroke::new(1., BORDER)
    };
    ui.painter().vline(x, r.y_range(), stroke);
}

pub fn images(ui: &mut Ui, pics: &[Option<Picture>; 2], view: &mut View) {
    let (r, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let p = ui.painter();
    let both = pics.iter().all(Option::is_some);
    let wipe = view.wipe && both;
    if wipe && let Some(pos) = response.interact_pointer_pos() {
        view.fraction = ((pos.x - r.left()) / r.width()).clamp(0., 1.);
    }
    let x = r.left() + r.width() * view.fraction;
    let split_at = divider_position(r, view.split_fraction);
    let width = if both && !wipe {
        (split_at - r.left()).min(r.right() - split_at)
    } else {
        r.width()
    };
    let max = pics
        .iter()
        .flatten()
        .map(|pic| pic.size)
        .fold(Vec2::ZERO, |a, b| a.max(b));
    for (i, pic) in pics.iter().enumerate() {
        let Some(pic) = pic else { continue };
        let mut cell = r;
        if both && !wipe {
            cell = pane(r, split_at, i);
        }
        let scale = ((width - 48.) / max.x)
            .min((cell.height() - 90.) / max.y)
            .clamp(0.01, 6.);
        let image = Rect::from_center_size(cell.center(), pic.size * scale);
        let mut clip = cell;
        if wipe {
            if i == 0 {
                clip.max.x = x
            } else {
                clip.min.x = x
            }
        }
        let layer = p.with_clip_rect(clip);
        layer.rect_filled(image, 3, Color32::from_rgb(44, 49, 58));
        layer.image(
            pic.id,
            image,
            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
            Color32::WHITE,
        );
        let caption = format!(
            "{}    {} × {}",
            if i == 0 { "Before" } else { "After" },
            pic.size.x,
            pic.size.y
        );
        p.text(
            if wipe && i == 1 {
                cell.right_top() + vec2(-20., 22.)
            } else {
                cell.left_top() + vec2(20., 22.)
            },
            if wipe && i == 1 {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            },
            caption,
            FontId::proportional(13.),
            DIM,
        );
    }
    if wipe {
        p.vline(x, r.y_range(), Stroke::new(2., ACCENT));
        response.on_hover_cursor(CursorIcon::ResizeHorizontal);
    } else if both {
        divider(ui, r, split_at, &mut view.split_fraction);
    }
}
