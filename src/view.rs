mod images;
pub use images::{Background, ImageZoom, images};

use crate::{
    document::{Line, Mode, Text},
    lsp::{Position, Target},
    moves::{self, Link},
    search::Hit,
    selection::Selection,
    text_menu::{self, Action},
    theme::*,
};
use eframe::egui::{text::LayoutJob, *};

pub const HEIGHT: f32 = 22.;

pub struct Hover {
    pub target: Position,
    pub since: std::time::Instant,
    pub requested: bool,
    pub text: Option<std::sync::Arc<LayoutJob>>,
}

#[derive(Default)]
pub struct View {
    pub gutter: Option<crate::gutter::Gutter>,
    pub hover: Option<Hover>,
    pub wrap: bool,
    pub whitespace: bool,
    pub collapse: bool,
    pub ignore_space: bool,
    pub minimap: bool,
    pub anchor: crate::wrap::Anchor,
    pub reading: crate::wrap::Anchor,
    pub reading_page: usize,
    pub layouts: crate::wrap::Cache,
    pub overview: crate::minimap::Overview,
    pub mode: Mode,
    pub split: bool,
    pub split_fraction: f32,
    pub offset: Option<Vec2>,
    pub scroll: Vec2,
    pub paging: crate::scroll::Paging,
    pub turn: i8,
    pub landing: Option<(bool, usize)>,
    pub copying: Option<Selection>,
    pub follow: Option<(Link, usize)>,
    pub line_action: Option<(Action, usize, usize)>,
    pub focus: Option<usize>,
    pub find: crate::find::Find,
    pub options: crate::pages::Options,
    pub wipe: bool,
    pub zoom: ImageZoom,
    pub background: Background,
    pub fraction: f32,
    pub preferred_column: Option<usize>,
    pub selection: Option<Selection>,
    pub clicks: crate::selection::Clicks,
    pub reveal_caret: bool,
    pub occurrences: crate::selection::Occurrences,
}
impl View {
    pub fn top(&self) -> usize {
        self.anchor.row
    }
    pub fn rows<'a>(&self, t: &'a Text) -> &'a [crate::document::Row] {
        if self.split && self.mode == Mode::Compare {
            &t.split
        } else {
            &t.unified
        }
    }
    pub fn change_split(&mut self, t: &Text, split: bool) {
        let before = self.rows(t);
        let after = if split { &t.split } else { &t.unified };
        let remap = |i: usize, pane: Option<usize>| {
            let row = *before.get(i)?;
            let side = pane.unwrap_or(row.side());
            let n = row.line(side)?;
            after.iter().position(|r| r.line(side) == Some(n))
        };
        if self.reading_page == t.page {
            self.anchor = self.reading;
        }
        self.anchor.row = remap(self.anchor.row, Some(self.anchor.side))
            .or_else(|| remap(self.anchor.row, None))
            .unwrap_or_default();
        self.focus = self
            .focus
            .and_then(|i| remap(i, self.selection.and_then(|s| s.pane)));
        self.selection = self.selection.and_then(|mut s| {
            if s.head_page != t.page || s.anchor_page != t.page {
                return None;
            }
            let side = s.pane.unwrap_or(before.get(s.head.0)?.side());
            let original = s;
            s.anchor.0 = remap(s.anchor.0, Some(side))?;
            s.head.0 = remap(s.head.0, Some(side))?;
            let unified = if split { original } else { s };
            let (a, b) = (unified.anchor.0, unified.head.0);
            // Never silently add deleted text to a selection or move an
            // old-side selection onto the editable copy.
            if s.whole.is_none()
                && t.unified[a.min(b)..=a.max(b)]
                    .iter()
                    .any(|r| r.side() != side)
            {
                return None;
            }
            s.pane = split.then_some(side);
            Some(s)
        });
        self.find.invalidate();
        self.preferred_column = None;
        self.split = split;
    }
    pub fn toggle_context(&mut self, t: &Text) {
        self.collapse ^= true;
        self.offset = None;
        self.anchor.jump = true;
        if self.collapse {
            // Keep the active hunk. A caret left in unchanged text should
            // not immediately open the interval we just collapsed.
            self.focus = self
                .focus
                .filter(|&i| self.rows(t).get(i).is_some_and(|r| r.changed));
        }
    }

    pub fn open_find(&mut self, t: &Text) {
        let origin = self.selection.take().filter(|s| s.whole.is_none());
        let seed = origin
            .filter(|s| s.single_line() && s.head_page == t.page)
            .map(|s| s.text(t, self.rows(t)));
        self.find.show(seed, origin);
    }
    pub fn json_source(&self, t: &Text) -> bool {
        self.options.format != crate::pages::Format::JsonFormatted
            && !t.book.as_ref().is_some_and(|b| b.hex)
            && self.options.language.unwrap_or(t.file_info.language)
                == crate::language::Language::JSON
    }

    pub fn location(&self, t: &Text) -> Option<(usize, usize)> {
        self.source_position(t).map(|(side, line, _)| (side, line))
    }

    pub fn source_position(&self, t: &Text) -> Option<(usize, usize, usize)> {
        let (text, row, side, column) = if self.find.open
            && self.selection.is_none()
            && let Some((row, side, col)) = self.find.active(t, self.rows(t))
        {
            (t, row, side, col)
        } else {
            let cursor = self.selection.as_ref();
            let text = cursor
                .and_then(|sel| {
                    self.paging
                        .neighbors
                        .iter()
                        .flatten()
                        .find(|other| other.page == sel.head_page)
                })
                .map_or(t, |other| other.as_ref());
            let (index, col) =
                cursor.map_or_else(|| (self.focus.unwrap_or(self.top()), 0), |s| s.head);
            let row = self.rows(text).get(index)?;
            let side = cursor.and_then(|s| s.pane).unwrap_or(row.side());
            (text, index, side, col)
        };
        let row = self.rows(text).get(row)?;
        let n = row.line(side)?;
        let (line, column) = text.source_position(side, n, column);
        Some((side, line, column))
    }

    pub fn resume(&mut self, t: &Text, page: usize, caret: Option<(usize, bool, usize)>) {
        let count = self.rows(t).len();
        if t.page < page || self.anchor.row >= count {
            // Show the last real line with context, without arming an edit
            // at a location that no longer exists.
            let insertion = t.editable && !t.missing_newline(1);
            self.focus = count.checked_sub(1 + usize::from(insertion));
            self.anchor = crate::wrap::Anchor::near(self.focus.unwrap_or(0), 0.);
        } else if self.focus.is_some_and(|row| row >= count) {
            self.focus = None;
        } else if let Some((line, base, column)) = caret {
            // History can restore a caret independently of the viewport.
            self.place(t, line, base, column);
        }
    }

    pub fn place(&mut self, t: &Text, line: usize, base: bool, column: usize) {
        let side = usize::from(self.mode != Mode::Previous && !base);
        let mut target = None;
        for (i, row) in self.rows(t).iter().enumerate() {
            let Some(n) = row.line(side) else {
                continue;
            };
            target = Some((i, 0));
            let (number, start) = t.position(side, n);
            if number < line
                || t.positions[side]
                    .get(n + 1)
                    .is_some_and(|p| *p <= (line, column))
            {
                continue;
            }
            // Source coordinates use UTF-16. Layout counts characters after expanding tabs.
            let mut remaining = column.saturating_sub(start);
            let mut col = 0;
            for ch in t.lines[side][n].raw.chars() {
                let Some(rest) = remaining.checked_sub(ch.len_utf16()) else {
                    break;
                };
                remaining = rest;
                col += if ch == '\t' { 4 } else { 1 };
            }
            target = Some((i, col));
            break;
        }
        self.focus = target.map(|(i, _)| i);
        self.selection = target.map(|point| {
            Selection::caret(
                t.page,
                (self.split && self.mode == Mode::Compare).then_some(side),
                point,
            )
        });
        self.preferred_column = None;
    }

    pub fn jump(&mut self, t: &Text, line: Option<usize>, base: bool, column: usize) {
        if let Some(line) = line {
            self.place(t, line, base, column);
        } else {
            self.focus = self.rows(t).iter().position(|r| r.changed);
            self.selection = None;
            self.preferred_column = None;
        }
        self.offset = None;
        self.anchor = crate::wrap::Anchor::near(self.focus.unwrap_or(0), 0.);
        self.anchor.side = usize::from(self.mode != Mode::Previous && !base);
        self.anchor.column = self.selection.map_or(0, |s| s.head.1);
    }
    pub fn step(&mut self, t: &Text, back: bool, from_edge: bool) -> bool {
        let rows = self.rows(t);
        let pos = self.focus.unwrap_or(self.top()).min(rows.len());
        let first = t.book.as_ref().is_none_or(|b| !b.continued(t.page));
        let start =
            |&i: &usize| rows[i].changed && if i == 0 { first } else { !rows[i - 1].changed };
        let row = if back {
            (0..if from_edge { rows.len() } else { pos })
                .rev()
                .find(start)
        } else {
            ((if from_edge { 0 } else { pos + 1 })..rows.len()).find(start)
        };
        let Some(row) = row else {
            return false;
        };
        self.focus = Some(row);
        self.selection = None;
        self.preferred_column = None;
        self.anchor = crate::wrap::Anchor::near(row, self.scroll.x);
        self.offset = None;
        true
    }

    pub fn land(&mut self, t: &Text, jump: crate::document::Jump) {
        use crate::document::Jump;
        self.paging.landing = None;
        self.paging.target = None;
        match jump {
            Jump::Start => self.jump(t, None, false, 0),
            Jump::Lines { side, first, .. } => self.jump(t, Some(first), side == 0, 0),
            Jump::Selection(selection) => {
                self.focus = Some(selection.head.0);
                self.selection = Some(selection);
                self.offset = None;
                self.anchor = crate::wrap::Anchor::near(selection.head.0, 0.);
                self.anchor.side = usize::from(self.mode != Mode::Previous);
                self.preferred_column = None;
            }
            Jump::Line { side, line, column } => self.jump(t, Some(line), side == 0, column),
            Jump::Version {
                side,
                line,
                column,
                caret,
            } => {
                self.place(t, line, side == 0, column);
                self.offset = None;
                self.anchor = self.reading;
                self.anchor.side = side;
                if let Some(s) = self.selection {
                    (self.anchor.row, self.anchor.column) = s.head;
                }
                if !caret
                    || self
                        .selection
                        .is_some_and(|s| s.pane.is_none() && self.rows(t)[s.head.0].side() != side)
                {
                    self.selection = None;
                }
            }
            Jump::Change { back } => {
                self.step(t, back, true);
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: &std::sync::Arc<Text>,
        hit: &Hit,
        snapshot: Option<&crate::git::Snapshot>,
        links: &[Link],
        active: bool,
    ) -> Option<(Position, Target)> {
        let change = hit.change(snapshot);
        let old = change.and_then(|c| c.old.as_deref()).unwrap_or(&hit.path);
        let mut jump = None;
        let mut select_all = false;
        let mut copy = false;
        let popup_open = Popup::is_any_open(ui.ctx());
        let mut pointed = None;
        let rows = self.rows(t);
        if rows.is_empty() {
            self.hover = None;
            if let Some(gutter) = &self.gutter {
                let r = Rect::from_min_size(ui.next_widget_position(), vec2(10., HEIGHT));
                gutter.paint(ui.painter(), r, 0, true, false);
            }
            ui.centered_and_justified(|ui| ui.label("Empty file"));
            return None;
        }
        let split = self.split && self.mode == Mode::Compare;
        let unified = !split && self.mode == Mode::Compare;
        let language = self.options.language.unwrap_or(t.file_info.language);
        let hex = t.book.as_ref().is_some_and(|b| b.hex);
        let symbol_at = |t: &Text, side: usize, n: usize, col: usize| {
            let (column, word) = identifier(&t.lines[side][n].raw, col)?;
            let (line, start) = t.position(side, n);
            Some(Position {
                language,
                line,
                column: start + column,
                word,
                base: side == 0,
                path: if side == 0 {
                    old.into()
                } else {
                    hit.relative().into_owned()
                },
            })
        };
        let wrap = self.wrap && !hex;
        let outer = ui.available_rect_before_wrap();
        let rail = if self.minimap {
            (outer.width() * 0.095).clamp(46., 112.)
        } else {
            14.
        };
        let (viewport, track) =
            outer.split_left_right_at_x((outer.right() - rail).max(outer.left()));
        let w = viewport.width();
        let left = viewport.left();
        let split_at = divider_position(viewport, self.split_fraction);
        let [prev, next] = self.paging.neighbors.clone();
        let texts = [prev.as_ref(), Some(t), next.as_ref()]
            .into_iter()
            .flatten();
        let max_width = texts.clone().map(|t| t.max_width).max().unwrap_or_default();
        let digits = texts
            .flat_map(|t| {
                (0..2).map(move |s| {
                    t.positions[s]
                        .last()
                        .map_or(t.lines[s].len(), |(n, _)| n + 1)
                })
            })
            .max()
            .unwrap_or(1)
            .max(1)
            .ilog10()
            + 1;
        let column = 11. + 7. * digits.max(3) as f32;
        let gutter = if hex {
            20.
        } else if unified {
            column * 2. + 19.
        } else {
            column + 19.
        };
        let widths = if wrap {
            let advance = ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(14.), 'M'));
            let columns = |width: f32| ((width - gutter - 12.) / advance).floor().max(4.) as usize;
            if split {
                [
                    columns(split_at - left),
                    columns(viewport.right() - split_at),
                ]
            } else {
                [columns(w), 0]
            }
        } else {
            [0, usize::from(split)]
        };
        let collapsed = self.collapse && self.mode == Mode::Compare && t.book.is_none();
        let mut flow = self.layouts.get(t, widths, collapsed);
        let prev_flow = prev.as_ref().map(|t| self.layouts.get(t, widths, false));
        let next_flow = next.as_ref().map(|t| self.layouts.get(t, widths, false));
        let reveal = std::mem::take(&mut self.find.reveal);
        let found = reveal.then(|| self.find.active(t, rows)).flatten();
        if collapsed
            && let Some(row) = found.map(|p| p.0).or(self.focus)
            && flow.hidden(row).is_some()
        {
            flow = self.layouts.reveal(t, row);
        }
        self.scroll = flow.resolve(self.anchor);
        if wrap {
            self.scroll.x = 0.;
        }
        let visible = ((viewport.height() / HEIGHT) as usize)
            .saturating_sub(1)
            .max(1);
        if let Some((row, side, column)) = found {
            // Moving to a match must not leave the previous typing target
            // active behind it. A click in the document sets a new one.
            self.selection = None;
            self.focus = Some(row);
            let y = flow.visual(row, side, column) as f32 * HEIGHT;
            if y < self.scroll.y || y + HEIGHT > self.scroll.y + viewport.height() {
                self.offset = Some(vec2(self.scroll.x, (y - 6. * HEIGHT).max(0.)));
            }
        }
        let keys = active && !popup_open && !ui.ctx().egui_wants_keyboard_input();
        let mut moved = std::mem::take(&mut self.reveal_caret);
        let top = self.top();
        let initial = self
            .focus
            .filter(|&row| {
                row >= top
                    && row < rows.len()
                    && flow.start(row) as f32 * HEIGHT < self.scroll.y + viewport.height()
            })
            .unwrap_or(top)
            .min(rows.len() - 1);
        let (count, tail_rows) = t
            .book
            .as_ref()
            .and_then(|b| {
                let (count, done) = b.count().ok()?;
                Some((
                    count,
                    if done && count > 1 {
                        b.tail_rows(count)
                    } else {
                        crate::pages::ROWS
                    },
                ))
            })
            .unwrap_or((1, 0));
        let height = |text: &Text, flow: &crate::wrap::Flow| {
            flow.start(self.rows(text).len()) as f32 * HEIGHT
        };
        let extent = crate::scroll::Extent {
            page: t.page,
            count,
            tail_rows,
            height: height(t, &flow),
            visible: viewport.height(),
            previous: prev
                .as_deref()
                .zip(prev_flow.as_deref())
                .map(|(t, f)| height(t, f)),
        };
        // Opening a change near EOF should still use the available space
        // for context. Enter the extra space only through manual scrolling.
        if self.anchor.jump && extent.page + 1 == extent.count {
            self.scroll.y = self.scroll.y.min((extent.height - extent.visible).max(0.));
        }
        let page_rows = [
            prev.as_deref()
                .zip(prev_flow.as_deref())
                .map(|(t, f)| (t, self.rows(t), f, -extent.previous.unwrap_or(0.))),
            Some((t.as_ref(), rows, flow.as_ref(), 0.)),
            next.as_deref()
                .zip(next_flow.as_deref())
                .map(|(t, f)| (t, self.rows(t), f, extent.height)),
        ];
        let page_at = |page| {
            page_rows
                .into_iter()
                .flatten()
                .find(|(text, _, _, _)| text.page == page)
        };
        // An initial scroll target is not a user-placed caret. A stray
        // keystroke after opening a file must never change the file.
        let implicit = self.selection.is_none() && self.landing.is_none();
        let cursor = self.selection.get_or_insert_with(|| {
            Selection::caret(t.page, split.then_some(rows[initial].side()), (initial, 0))
        });
        if let Some(position) = self.paging.landing
            && let Some((extend, col)) = self.landing.take()
        {
            cursor.enter(
                t,
                rows,
                &flow,
                matches!(position, crate::scroll::Position::Bottom),
                extend,
                col,
            );
            self.focus = Some(cursor.head.0);
        }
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
                        && crate::selection::motion(*key)
                    {
                        if page_at(cursor.head_page).is_none()
                            || (cursor.head_page != t.page
                                && modifiers.command
                                && matches!(key, Key::Home | Key::End))
                        {
                            cursor.enter(t, rows, &flow, false, modifiers.shift, 0);
                        }
                        let Some((text, lines, map, _)) = page_at(cursor.head_page) else {
                            continue;
                        };
                        self.turn = cursor.move_key(
                            text,
                            lines,
                            *key,
                            *modifiers,
                            (visible, map),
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
                            if self.turn.abs() == 1
                                && let Some(page) = text.page.checked_add_signed(self.turn as isize)
                                && let Some((dest, rows, layout, _)) = page_at(page)
                            {
                                cursor.enter(
                                    dest,
                                    rows,
                                    layout,
                                    self.turn < 0,
                                    modifiers.shift,
                                    col,
                                );
                                self.turn = 0;
                            } else if t.book.is_some() {
                                self.landing = Some((modifiers.shift, col));
                            }
                        }
                        moved = true;
                    }
                }
            });
            if moved && let Some((_, lines, map, origin)) = page_at(cursor.head_page) {
                let row = cursor.head.0;
                self.focus = (cursor.head_page == t.page).then_some(row);
                let side = cursor.pane.unwrap_or(lines[row].side());
                let y = origin + map.visual(row, side, cursor.head.1) as f32 * HEIGHT;
                let top = self.scroll.y.clamp(y - (visible - 1) as f32 * HEIGHT, y);
                if top != self.scroll.y {
                    self.offset = Some(vec2(self.scroll.x, top));
                }
            }
            if !hex
                && let Some(target) = ui.input(text_menu::navigation)
                && let Some((t, rows, _, _)) = page_at(cursor.head_page)
            {
                let (i, col) = cursor.head;
                let r = rows[i];
                let side = cursor.pane.unwrap_or(r.side());
                jump = r
                    .line(side)
                    .and_then(|n| symbol_at(t, side, n, col))
                    .map(|p| (p, target));
            }
        }
        if implicit && !moved && !(keys && ui.input(text_menu::select_all)) {
            self.selection = None;
        }
        let mut offset = self.offset.take().unwrap_or(self.scroll);
        if let Some(position) = self.paging.landing.take() {
            offset.y = extent.offset(position);
        }
        if ui.rect_contains_pointer(outer) {
            offset.y -= ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y));
        }
        let y = self.paging.scroll(extent, self.scroll.y, offset.y);
        let scroll = ScrollArea::new([!wrap, false])
            .auto_shrink([false, false])
            .max_width(w)
            .horizontal_scroll_offset(if wrap { 0. } else { offset.x })
            .id_salt(("code", &hit.path, self.mode, wrap));
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let pane_width = if split {
            (split_at - left).min(viewport.right() - split_at)
        } else {
            w
        };
        let width = if wrap {
            w
        } else {
            w + (gutter + 8. + max_width as f32 * 8.6 - pane_width).max(0.)
        };
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let pressing = ui.input(|i| i.pointer.primary_pressed());
        let down = ui.input(|i| i.pointer.primary_down());
        let current = t.page;
        let mut expand = None;
        let out = scroll.show_viewport(ui, |ui, area| {
            ui.set_min_size(vec2(width, viewport.height()));
            let top = y;
            let visible = page_rows
                .into_iter()
                .flatten()
                .flat_map(|(page, rows, map, origin)| {
                    let first = ((top - origin) / HEIGHT).floor() as usize;
                    let end = ((top + area.height() - origin) / HEIGHT).ceil() as usize;
                    (first..end.min(map.start(rows.len()))).map(move |visual| {
                        let i = map.row(visual);
                        (
                            page,
                            rows[i],
                            i,
                            origin + visual as f32 * HEIGHT,
                            map,
                            visual - map.start(i),
                        )
                    })
                });
            let mut occurrences = [Vec::new(), Vec::new()];
            let mut marks = [Vec::new(), Vec::new()];
            let mut marked = [None, None];
            for (t, row, i, start, map, part) in visible {
                let painter = ui.painter();
                let rect =
                    Rect::from_min_size(pos2(left, viewport.top() + start - top), vec2(w, HEIGHT));
                if let Some(gap) = map.hidden(i) {
                    let chosen = self
                        .selection
                        .is_some_and(|s| (0..2).any(|side| s.range(t.page, i, side).is_some()));
                    if gap_button(ui, rect, gap, chosen) {
                        expand = Some(gap.start);
                    }
                    continue;
                }
                let sides = if split {
                    0..2
                } else if row.b.is_some() {
                    1..2
                } else {
                    0..1
                };
                for side in sides {
                    let n = if side == 0 { row.a } else { row.b };
                    let dx = area.left();
                    let r = if split {
                        pane(rect, split_at, side)
                    } else {
                        rect
                    };
                    let link = n
                        .filter(|_| !hex && (row.changed || self.mode != Mode::Compare))
                        .and_then(|n| moves::at(links, side, t.number(side, n)));
                    let changed = row.changed || (link.is_some() && self.gutter.is_none());
                    if changed {
                        painter.rect_filled(
                            r,
                            0,
                            match (n, side) {
                                (None, _) => PANEL,
                                (_, side) => DIFF[side].line,
                            },
                        );
                    }
                    if current == t.page && self.focus == Some(i) {
                        painter.rect_filled(r, 0, LINE_FOCUS);
                        painter.rect_filled(
                            Rect::from_min_size(r.min, vec2(2., HEIGHT)),
                            0,
                            ACCENT,
                        );
                    }
                    let Some(n) = n else { continue };
                    if let Some(gutter) = &self.gutter {
                        let number = t.number(1, n);
                        let first = part == 0 && (n == 0 || t.number(1, n - 1) != number);
                        let last = n + 1 == t.lines[1].len()
                            && part + 1 == map.pieces(i, 1)
                            && t.book.as_ref().is_none_or(|b| {
                                b.count()
                                    .is_ok_and(|(count, done)| done && t.page + 1 == count)
                            });
                        gutter.paint(painter, r, number, first, last);
                    }
                    let at = |x: f32| pos2(r.left() + x, r.center().y);
                    for (j, m) in [row.a, row.b].into_iter().enumerate() {
                        if part != 0 || hex || (split && j != side) {
                            continue;
                        }
                        if let Some(m) = m {
                            painter.text(
                                at(column - 2. + if unified { column * j as f32 } else { 0. }),
                                Align2::RIGHT_CENTER,
                                (t.number(j, m) + 1).to_string(),
                                FontId::monospace(11.5),
                                if changed { DIFF[side].number } else { GUTTER },
                            );
                        }
                    }
                    if changed && part == 0 {
                        painter.text(
                            at(gutter - 10.),
                            Align2::CENTER_CENTER,
                            if side == 0 { "−" } else { "+" },
                            FontId::monospace(14.),
                            DIFF[side].sign,
                        );
                    }
                    let line = &t.lines[side][n];
                    let parts = map.pieces(i, side);
                    let piece = map.piece(i, side, part.min(parts - 1), line.raw.len());
                    let padding = part >= parts;
                    let styles = t.styles(language);
                    let spans = styles.as_ref().and_then(|s| s.lines[side][n].get());
                    let galley = painter.layout_job(layout(line, piece.bytes.clone(), spans));
                    let origin = pos2(
                        r.left() + gutter + 4. - dx,
                        r.center().y - galley.size().y * 0.5,
                    );
                    let response = ui
                        .interact(
                            r,
                            ui.scope_id().with((t.page, i, part, side)),
                            Sense::click_and_drag(),
                        )
                        .on_hover_cursor(CursorIcon::Text);
                    let mut over_link = false;
                    if let Some(link) = link {
                        let color = DIFF[side].sign;
                        painter.vline(
                            r.left() + if self.gutter.is_some() { 10. } else { 6. },
                            r.y_range(),
                            Stroke::new(2., color),
                        );
                        if let Some(pointer) = response.hover_pos() {
                            let line = t.number(side, n);
                            over_link = pointer.x < r.left() + gutter;
                            if over_link {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                if response.clicked() {
                                    self.follow = Some((link.clone(), link.destination(line)));
                                }
                            }
                            if active
                                && !popup_open
                                && !down
                                && (over_link
                                    || (!padding && pointer.x < origin.x + galley.size().x))
                            {
                                response.clone().on_hover_ui_at_pointer(|ui| {
                                    ui.set_max_width(ui.spacing().tooltip_width);
                                    let direction = if side == 0 { "to" } else { "from" };
                                    ui.label(label(
                                        format!(
                                            "Moved {direction} {}:{}",
                                            link.path,
                                            link.destination(line) + 1
                                        ),
                                        color,
                                    ));
                                    ui.label(label(
                                        format!(
                                            "Lines {}–{} {direction} {}–{}{}",
                                            link.here.start + 1,
                                            link.here.end,
                                            link.there.start + 1,
                                            link.there.end,
                                            if link.edited { "  · edited" } else { "" }
                                        ),
                                        DIM,
                                    ));
                                });
                            }
                        }
                    }
                    let column = |p: Pos2| -> usize {
                        if padding {
                            return crate::selection::columns(&line.raw);
                        }
                        piece.start
                            + usize::from(
                                galley
                                    .cursor_from_pos(vec2(p.x - origin.x, galley.size().y / 2.))
                                    .index,
                            )
                    };
                    // Caret placement snaps to the nearest edge. Word selection
                    // and symbol lookup need the glyph under the pointer.
                    let glyph = |p: Pos2, col: usize| {
                        if !padding
                            && col > piece.start
                            && galley
                                .pos_from_cursor(text::CCursor::new(col - piece.start))
                                .left()
                                > p.x - origin.x
                        {
                            col - 1
                        } else {
                            col
                        }
                    };
                    if pressing
                        && !over_link
                        && (response.is_pointer_button_down_on() || response.clicked())
                        && !ui.input(|s| s.modifiers.command)
                        && let Some(ptr) = ui.input(|s| s.pointer.press_origin()).or(pointer)
                    {
                        self.focus = (current == t.page).then_some(i);
                        self.preferred_column = None;
                        if ui.input(|s| s.modifiers.shift)
                            && let Some(sel) = &mut self.selection
                            && sel.pane == split.then_some(side)
                        {
                            self.clicks = Default::default();
                            sel.dragging = true;
                        } else {
                            self.clicks.press(ui, response.id, ptr);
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
                        let past_end = y >= r.bottom()
                            && t.page + 1 == extent.count
                            && n + 1 == t.lines[side].len()
                            && part + 1 == parts;
                        if past_end || (r.top() <= y && y < r.bottom()) {
                            sel.whole = None;
                            sel.head_page = t.page;
                            sel.head = (
                                i,
                                if past_end {
                                    crate::selection::columns(&line.raw)
                                } else {
                                    column(ptr)
                                },
                            );
                            self.clicks.drag(sel, &line.raw, glyph(ptr, sel.head.1));
                        }
                    }
                    if padding {
                        continue;
                    }
                    let right_click = active && response.secondary_clicked();
                    let menu =
                        right_click || (active && popup_open && response.context_menu_opened());
                    // The pointer moves over the menu. Keep the original glyph
                    // as the definition target until the menu closes.
                    let pointer = if right_click {
                        response.interact_pointer_pos()
                    } else if menu {
                        Popup::position_of_id(ui.ctx(), Popup::default_response_id(&response))
                    } else if active && !popup_open {
                        response.hover_pos()
                    } else {
                        None
                    };
                    let mut symbol = None;
                    if let Some(ptr) = pointer {
                        let col = column(ptr);
                        let idx = glyph(ptr, col);
                        if right_click
                            && !self.selection.as_ref().is_some_and(|s| {
                                s.range(t.page, i, side)
                                    .is_some_and(|range| range.contains(&idx))
                            })
                        {
                            self.focus = (current == t.page).then_some(i);
                            self.preferred_column = None;
                            self.selection =
                                Some(Selection::caret(t.page, split.then_some(side), (i, col)));
                        }
                        if !hex
                            && ptr.x >= (r.left() + gutter).max(origin.x)
                            && ptr.x < origin.x + galley.size().x
                        {
                            symbol = symbol_at(t, side, n, idx);
                        }
                    }
                    if menu {
                        let selection = self.selection.filter(|s| !s.empty());
                        let copy_action = if selection.is_some() {
                            Action::Copy
                        } else {
                            Action::CopyLine
                        };
                        let source =
                            !hex && self.options.format != crate::pages::Format::JsonFormatted;
                        let git = source && !hit.disk;
                        let hosted = snapshot.and_then(|s| {
                            Some((&s.remote.as_ref()?.project, s.revision(side == 0)?))
                        });
                        let writable = side == 1
                            && t.editable
                            && self
                                .selection
                                .is_some_and(|s| s.editable_range(t, rows).is_some());
                        let patch = git
                            && change.is_some_and(|c| c.has_patch(true))
                            && t.comparison != crate::document::Comparison::Same
                            && (row.changed || self.mode != Mode::Compare);
                        match text_menu::show(
                            &response,
                            copy_action,
                            &[
                                (writable && selection.is_some()).then_some(Action::Cut),
                                writable.then_some(Action::Paste),
                                source.then_some(Action::CopyLocation),
                                (git && hosted.is_some()).then_some(Action::Permalink),
                                self.json_source(t).then_some(Action::Explore),
                                patch.then_some(Action::CopyHunk),
                                git.then_some(Action::Origin),
                                selection
                                    .is_some_and(|s| s.single_line())
                                    .then_some(Action::Find),
                                (symbol.is_some() && !self.json_source(t))
                                    .then_some(Action::Navigate(Target::Definition)),
                                symbol
                                    .is_some()
                                    .then_some(Action::Navigate(Target::References)),
                            ],
                        ) {
                            Some(Action::Cut) => {
                                ui.ctx().send_viewport_cmd(ViewportCommand::RequestCut)
                            }
                            Some(Action::Paste) => {
                                ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste)
                            }
                            Some(Action::Copy) => copy = true,
                            Some(Action::CopyLine) => {
                                let mut line = Selection::caret(t.page, Some(side), (i, 0));
                                line.head.1 = usize::MAX;
                                self.copying = Some(line);
                            }
                            Some(
                                action @ (Action::Origin | Action::CopyHunk | Action::Explore),
                            ) => {
                                self.line_action = Some((action, side, t.number(side, n)));
                            }
                            Some(action @ (Action::CopyLocation | Action::Permalink)) => {
                                let path = if side == 0 { old } else { &hit.path };
                                let line = t.number(side, n);
                                let text = if action == Action::Permalink
                                    && let Some((project, id)) = hosted
                                {
                                    let lines = selection
                                        .and_then(|sel| sel.source_lines(t, rows, side, i))
                                        .unwrap_or((line, line));
                                    project.permalink(id, path, lines)
                                } else {
                                    format!("{path}:{}", line + 1)
                                };
                                ui.ctx().copy_text(text);
                            }
                            Some(Action::SelectAll) => select_all = true,
                            Some(Action::Find) => self.open_find(t),
                            Some(Action::Navigate(target)) => jump = symbol.map(|p| (p, target)),
                            _ => {}
                        }
                    } else if let Some(p) = symbol {
                        let cmd = ui.input(|s| s.modifiers.command);
                        if cmd {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if cmd && response.clicked() {
                            jump = Some((p, Target::Definition));
                        } else if !p.base && !down && !cmd && crate::lsp::supported(language) {
                            if let Some(hover) = &self.hover
                                && hover.target == p
                                && let Some(text) = &hover.text
                            {
                                Tooltip::for_widget(&response)
                                    .at_pointer()
                                    .gap(10.)
                                    .width(520.)
                                    .show(|ui| {
                                        ui.set_max_width(520.);
                                        ui.add(Label::new(text.clone()).wrap());
                                    });
                            }
                            pointed = Some(p);
                        }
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
                    for range in &line.highlights {
                        let Some(span) = piece.local(range.clone()) else {
                            continue;
                        };
                        code.rect_filled(
                            Rect::from_x_y_ranges(x(span.start)..=x(span.end), r.y_range()),
                            2,
                            DIFF[side].word,
                        );
                    }
                    if marked[side] != Some((t.page, i)) {
                        self.occurrences.ranges(
                            t,
                            side,
                            n,
                            |p| page_at(p).map(|v| v.0),
                            &mut occurrences[side],
                        );
                        marks[side].clear();
                        self.find.paint(t, i, side, n, |start, end, active| {
                            marks[side].push((start, end, active));
                        });
                        marked[side] = Some((t.page, i));
                    }
                    let matches = &occurrences[side];
                    let first = matches.partition_point(|range| range.end <= piece.start);
                    for range in &matches[first..] {
                        if range.start >= piece.end {
                            break;
                        }
                        if let Some(span) = piece.local(range.clone()) {
                            let a = x(span.start);
                            if a > clip.right() {
                                break;
                            }
                            let b = x(span.end);
                            if b > clip.left() {
                                code.rect_filled(
                                    Rect::from_x_y_ranges(a..=b, r.y_range()).shrink2(vec2(0., 1.)),
                                    2,
                                    OCCURRENCE,
                                );
                            }
                        }
                    }
                    let first_mark = marks[side].partition_point(|&(_, end, _)| end < piece.start);
                    for &(start, end, active) in &marks[side][first_mark..] {
                        if start >= piece.end {
                            break;
                        }
                        let Some(span) = piece.local(start..end) else {
                            continue;
                        };
                        let (a, b) = (x(span.start), x(span.end));
                        let mark = Rect::from_x_y_ranges(a..=b.max(a + 2.), r.y_range())
                            .shrink2(vec2(0., 1.));
                        code.rect_filled(mark, 2, if active { CURRENT_MATCH } else { MATCH });
                        if active {
                            code.rect_stroke(
                                mark,
                                2,
                                Stroke::new(1., MATCH_EDGE),
                                StrokeKind::Inside,
                            );
                            if !wrap && reveal && (a < clip.left() || b > clip.right()) {
                                self.offset =
                                    Some(vec2((dx + a - clip.left() - 24.).max(0.), self.scroll.y));
                                ui.ctx().request_repaint();
                            }
                        }
                    }
                    if let Some(span) = self
                        .selection
                        .as_ref()
                        .and_then(|s| s.range(t.page, i, side))
                        .and_then(|range| piece.local(range))
                    {
                        code.rect_filled(
                            Rect::from_x_y_ranges(x(span.start)..=x(span.end), r.y_range()),
                            0,
                            SELECTION,
                        );
                    }
                    if keys
                        && let Some(sel) = &self.selection
                        && sel.head_page == t.page
                        && sel.whole.is_none()
                        && sel.head.0 == i
                        && sel.pane.is_none_or(|s| s == side)
                        && map.visual(i, side, sel.head.1) == map.start(i) + part
                    {
                        let cx = x(if sel.head.1 == usize::MAX {
                            usize::MAX
                        } else {
                            sel.head.1 - piece.start
                        });
                        code.vline(
                            cx,
                            (r.top() + 2.)..=(r.bottom() - 2.),
                            Stroke::new(1.5, CARET),
                        );
                        if !wrap
                            && (moved || self.anchor.jump)
                            && (cx < clip.left() + 2. || cx > clip.right() - 8.)
                        {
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
                    if self.whitespace && !hex {
                        whitespace(&code, line, &piece, r.center().y, x);
                    }
                    code.galley(origin, galley, CODE);
                }
            }
        });
        self.scroll = vec2(out.state.clamped_offset().x, y);
        self.anchor = flow.anchor(self.scroll);
        if let Some(row) = expand {
            // Keep the first revealed line where the button was.
            self.anchor.row = self.anchor.row.min(row);
            self.layouts.reveal(t, row);
            ui.ctx().request_repaint();
        } else if moved
            && let Some(row) = self.focus
            && flow.hidden(row).is_some()
        {
            self.anchor = crate::wrap::Anchor::near(row, self.scroll.x);
            ui.ctx().request_repaint();
        }
        // A visible selection or the middle of the viewport can belong to
        // either adjacent page while the top row still belongs to this one.
        let caret = self.selection.and_then(|s| {
            if s.whole.is_some() || (s.head_page == current && self.focus.is_none() && s.empty()) {
                return None;
            }
            let (_, lines, layout, origin) = page_at(s.head_page)?;
            let (row, column) = s.head;
            let r = lines.get(row)?;
            let side = s.pane.unwrap_or(r.side());
            let top = self.scroll - vec2(0., origin);
            let point = layout.caret_anchor(top, viewport.height(), row, side, column)?;
            Some((s.head_page, point))
        });
        (self.reading_page, self.reading) = caret.unwrap_or_else(|| {
            let middle = self.scroll.y + viewport.height() * 0.5;
            let (page, lines, layout, origin) = page_rows
                .into_iter()
                .flatten()
                .find(|(_, lines, layout, origin)| {
                    middle >= *origin
                        && middle < *origin + layout.start(lines.len()) as f32 * HEIGHT
                })
                .unwrap_or((t, rows, &flow, 0.));
            let top = self.scroll - vec2(0., origin);
            (
                page.page,
                layout.center_anchor(top, viewport.height(), lines),
            )
        });
        let map = self.minimap.then(|| {
            ui.painter().rect_filled(track, 0, HEADER);
            ui.painter()
                .vline(track.left(), track.y_range(), Stroke::new(1., BORDER));
            let (rail, content) = extent.minimap(track);
            self.overview.paint(
                ui,
                content,
                (t, t.styles(language).as_deref()),
                split,
                &flow,
                extent,
            );
            rail
        });
        self.paging.bar(ui, track, map, extent, y);
        if t.book.is_none()
            && let Some(target) = self.paging.target.take()
        {
            self.paging.landing = Some(target.position);
        }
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
                    self.offset = Some(vec2(
                        self.scroll.x,
                        self.scroll.y + dy.clamp(-HEIGHT * 3., HEIGHT * 3.),
                    ));
                }
                ui.ctx().request_repaint();
            }
        }
        if keys {
            select_all |= ui.input(text_menu::select_all);
            copy |= ui.input(|i| i.events.contains(&Event::Copy));
        }
        if select_all && let Some(s) = &mut self.selection {
            s.whole = Some(s.pane.unwrap_or(usize::from(self.mode != Mode::Previous)));
            s.dragging = false;
            ui.ctx().request_repaint();
        }
        if self.occurrences.update(self.selection, |p| {
            page_at(p).map(|(t, rows, _, _)| (t, rows))
        }) {
            ui.ctx().request_repaint();
        }
        if copy {
            self.copying = self.selection.filter(|s| !s.empty());
        }
        if self.hover.as_ref().map(|h| &h.target) != pointed.as_ref() {
            self.hover = pointed.map(|target| Hover {
                target,
                since: std::time::Instant::now(),
                requested: false,
                text: None,
            });
        }
        jump
    }
}

fn gap_button(ui: &Ui, rect: Rect, gap: &std::ops::Range<usize>, selected: bool) -> bool {
    let response = ui
        .interact(
            rect,
            ui.scope_id().with(("context", gap.start)),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    let hover = response.hovered();
    let fill = if selected {
        SELECTION
    } else if hover {
        HOVER
    } else {
        BAR
    };
    ui.painter()
        .rect_filled(rect.shrink2(vec2(0., 1.)), 0, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        format!("Show {} unchanged lines", gap.len()),
        FontId::proportional(12.),
        if hover || selected { ACCENT } else { DIM },
    );
    response.clicked()
}

fn whitespace(
    p: &Painter,
    line: &Line,
    piece: &crate::wrap::Piece,
    y: f32,
    x: impl Fn(usize) -> f32,
) {
    let raw = &line.raw[piece.bytes.clone()];
    let last = piece.bytes.end == line.raw.len();
    let trailing = if last {
        raw.trim_end_matches([' ', '\t']).len()
    } else {
        raw.len()
    };
    let mut col = 0;
    for (i, ch) in raw.char_indices() {
        let start = col;
        col += if ch == '\t' { 4 } else { 1 };
        if !matches!(ch, ' ' | '\t') {
            continue;
        }
        let a = x(start);
        if a > p.clip_rect().right() {
            break;
        }
        let b = x(col);
        if b < p.clip_rect().left() {
            continue;
        }
        let color = if i >= trailing {
            MINUS
        } else {
            GUTTER.gamma_multiply(0.75)
        };
        if ch == '\t' {
            let right = pos2(b - 4., y);
            p.line_segment([pos2(a + 4., y), right], Stroke::new(1., color));
            for dy in [-3., 3.] {
                p.line_segment([right, right + vec2(-4., dy)], Stroke::new(1., color));
            }
        } else {
            p.circle_filled(pos2((a + b) * 0.5, y), 1.15, color);
        }
    }
    if last && !line.ending.is_empty() {
        let ending = if line.ending == "\r\n" { "CRLF" } else { "LF" };
        p.text(
            pos2(x(usize::MAX), y),
            Align2::LEFT_CENTER,
            ending,
            FontId::monospace(9.5),
            GUTTER,
        );
    }
}

fn layout(
    line: &Line,
    bytes: std::ops::Range<usize>,
    spans: Option<&Vec<(usize, Color32)>>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut append = |s: &str, c: Color32| {
        job.append(
            &s.replace('\t', "    "),
            0.,
            TextFormat::simple(FontId::monospace(14.), c),
        )
    };
    let mut start = bytes.start;
    for &(end, color) in spans.into_iter().flatten() {
        let end = end.min(bytes.end);
        if start < end {
            append(&line.raw[start..end], color);
            start = end;
        }
        if start == bytes.end {
            break;
        }
    }
    if start < bytes.end || bytes.is_empty() {
        append(&line.raw[start..bytes.end], CODE);
    }
    job
}
pub fn identifier(line: &str, index: usize) -> Option<(usize, String)> {
    let mut offset = 0;
    let (byte, c) = line.char_indices().find(|(_, c)| {
        offset += if *c == '\t' { 4 } else { 1 };
        offset > index
    })?;
    let valid = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    if !valid(c) {
        return None;
    }
    let start = line[..byte].trim_end_matches(valid).len();
    let end = line[byte..]
        .find(|c| !valid(c))
        .map_or(line.len(), |i| byte + i);
    Some((
        line[..start].encode_utf16().count(),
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
