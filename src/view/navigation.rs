//! Keep source locations and caret movement independent of painting.
use super::*;
use crate::{
    document::Row,
    scroll::{Extent, Position as PagePosition, Target as PageTarget},
    selection::PageMove,
    wrap::Flow,
};
use std::sync::Arc;

// A rendered block, its rows and wrapping, and its vertical origin.
type Layout<'a> = (&'a Text, &'a [Row], &'a Flow, f32);
impl View {
    pub fn active_side(&self, t: &Text) -> Option<usize> {
        self.source_cell(t, false).map(|(_, side, _, _)| side)
    }

    pub fn location(&self, t: &Text) -> Option<(usize, usize)> {
        self.source_position(t).map(|(side, line, _)| (side, line))
    }

    pub fn source_position(&self, t: &Text) -> Option<(usize, usize, usize)> {
        let (text, side, n, column) = self.source_cell(t, true)?;
        let (line, column) = text.source_position(side, n, column);
        Some((side, line, column))
    }

    pub(super) fn source_cell<'a>(
        &'a self,
        t: &'a Text,
        implicit: bool,
    ) -> Option<(&'a Text, usize, usize, usize)> {
        let (text, row, pane, column) = if let Some(sel) = self.selection {
            let text = if sel.head_page == t.page {
                t
            } else {
                self.paging
                    .neighbors
                    .iter()
                    .flatten()
                    .find(|other| other.page == sel.head_page)?
            };
            (text, sel.head.0, sel.pane, sel.head.1)
        } else if self.find.open
            && let Some((row, side, col)) = self.find.active(t, self.rows(t))
            && self.focus == Some(row)
        {
            (t, row, Some(side), col)
        } else if implicit {
            (t, self.focus.unwrap_or(self.top()), None, 0)
        } else {
            return None;
        };
        let row = self.rows(text).get(row)?;
        let side = pane.unwrap_or_else(|| row.side());
        Some((text, side, row.line(side)?, column))
    }

    pub fn symbol(
        &self,
        t: &Text,
        hit: &Hit,
        snapshot: Option<&crate::git::Snapshot>,
    ) -> Option<Position> {
        if t.book.as_ref().is_some_and(|b| b.hex)
            || self.options.format == crate::pages::Format::JsonFormatted
            || self
                .selection
                .is_some_and(|s| s.kind == SelectionKind::Dragging)
        {
            return None;
        }
        let (text, side, n, col) = self.source_cell(t, false)?;
        let at = |i| self.symbol_at(text, hit, snapshot, side, n, i);
        // A double-click leaves the caret just past the selected name.
        // Look inside the selection in either direction. A lone caret can
        // also sit at the trailing edge of an identifier.
        if let Some(sel) = self.selection.filter(|s| !s.empty()) {
            return sel
                .single_line()
                .then(|| at(sel.head.1.min(sel.anchor.1)))?;
        }
        at(col).or_else(|| at(col.checked_sub(1)?))
    }

    pub(super) fn symbol_at(
        &self,
        t: &Text,
        hit: &Hit,
        snapshot: Option<&crate::git::Snapshot>,
        side: usize,
        n: usize,
        col: usize,
    ) -> Option<Position> {
        let (column, word) = identifier(&t.lines[side][n].raw, col)?;
        let (line, start) = t.position(side, n);
        Some(Position {
            language: self.options.language.unwrap_or(t.file_info.language),
            line,
            column: start + column,
            word,
            base: side == 0,
            path: crate::files::relative(hit.path_on_side(snapshot, side == 0)).into_owned(),
        })
    }

    pub fn resume(&mut self, t: &Text, page: usize) -> bool {
        let count = self.rows(t).len();
        if t.page < page || self.anchor.row >= count {
            // Show the last real line with context, without arming an edit
            // at a location that no longer exists.
            let insertion = t.editable && !t.missing_newline(1);
            self.focus = count.checked_sub(1 + usize::from(insertion));
            self.anchor = crate::wrap::Anchor::near(self.focus.unwrap_or(0), 0.);
        } else if self.focus.is_some_and(|row| row >= count) {
            self.focus = None;
        } else {
            return true;
        }
        false
    }

    fn point(&self, t: &Text, side: usize, line: usize, column: usize) -> Option<(usize, usize)> {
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
        target
    }

    pub fn place(&mut self, t: &Text, line: usize, base: bool, column: usize) {
        let side = usize::from(self.mode != Mode::Previous && !base);
        let target = self.point(t, side, line, column);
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

    // Keep the head at the beginning so Back, line origin and Ctrl+F use
    // the same location. A live file may have changed since the search.
    pub fn mark_result(&mut self, t: &Text, side: usize, line: usize, column: usize, word: &str) {
        let Some(mut s) = self.selection.take() else {
            return;
        };
        let Some(n) = self.rows(t)[s.head.0].line(side) else {
            return;
        };
        if t.source_position(side, n, s.head.1) != (line, column) {
            return;
        }
        let end = column + word.encode_utf16().count();
        let Some(tail) = self.point(t, side, line, end) else {
            return;
        };
        s.anchor = tail;
        s.kind = SelectionKind::Search;
        if s.text(t) == word {
            self.selection = Some(s);
        }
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
    // Mark the whole change when navigating without a caret. Only a
    // screenful on either side can be visible, even in a huge rewrite.
    pub(super) fn focused_change(&self, t: &Text, height: f32) -> std::ops::Range<usize> {
        let rows = self.rows(t);
        let Some(i) = self.focus else {
            return 0..0;
        };
        if self.selection.is_some() || self.find.open || !rows.get(i).is_some_and(|r| r.changed) {
            return 0..0;
        }
        let limit = (height / HEIGHT) as usize + 1;
        let mut range = i..i + 1;
        while range.start > i.saturating_sub(limit) && rows[range.start - 1].changed {
            range.start -= 1;
        }
        while range.end - i <= limit && rows.get(range.end).is_some_and(|r| r.changed) {
            range.end += 1;
        }
        range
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
        if !from_edge {
            self.anchor.step();
        }
        self.offset = None;
        true
    }

    pub fn change_page(&mut self, old: &Arc<Text>, new: &Text) {
        self.paging.neighbors = [None, None];
        if old.page.abs_diff(new.page) == 1 {
            self.paging.neighbors[usize::from(old.page > new.page)] = Some(old.clone());
        }
        self.paging.arrive(new.page);
        self.offset = Some(vec2(self.scroll.x, 0.));
        self.focus = None;
        self.anchor = Default::default();
        if !matches!(self.paging.landing, Some(PagePosition::Caret(_))) {
            self.preferred_column = None;
            if self.selection.is_some_and(|s| {
                s.empty() && s.kind != SelectionKind::Dragging && s.head_page != new.page
            }) {
                self.selection = None;
            }
        }
        self.find.turn_page(new.page);
    }

    pub fn land(&mut self, t: &Text, jump: crate::document::Jump, matched: Option<&str>) {
        use crate::document::Jump;
        self.paging.landing = None;
        self.paging.target = None;
        self.paging.motions.clear();
        match jump {
            Jump::Start | Jump::JsonField { .. } => self.jump(t, None, false, 0),
            Jump::Lines { side, first, .. } => self.jump(t, Some(first), side == 0, 0),
            Jump::Selection(selection) => {
                self.focus = Some(selection.head.0);
                self.selection = Some(selection);
                self.offset = None;
                self.anchor = crate::wrap::Anchor::near(selection.head.0, 0.);
                self.anchor.side = usize::from(self.mode != Mode::Previous);
                self.preferred_column = None;
            }
            Jump::Line { side, line, column } => {
                self.jump(t, Some(line), side == 0, column);
                if let Some(word) = matched {
                    self.mark_result(t, side, line, column, word);
                }
            }
            Jump::History {
                page,
                line,
                base,
                column,
                caret,
            } => {
                if self.resume(t, page) {
                    self.place(t, line, base, column);
                    self.check_caret(t, caret);
                }
            }
            Jump::Version {
                side,
                line,
                column,
                caret,
            } => {
                self.place(t, line, side == 0, column);
                self.offset = None;
                self.anchor = self.reading;
                self.anchor.restore();
                self.anchor.side = side;
                if let Some(s) = self.selection {
                    (self.anchor.row, self.anchor.column) = s.head;
                }
                self.check_caret(t, caret);
                if self
                    .selection
                    .is_some_and(|s| s.pane.is_none() && self.rows(t)[s.head.0].side() != side)
                {
                    self.selection = None;
                }
            }
            Jump::Gutter(line) => {
                self.jump(t, Some(line), false, 0);
                if self.reading_page == t.page {
                    self.anchor.step();
                }
                self.selection = None;
            }
            Jump::Change { back } => {
                if !self.step(t, back, true) {
                    self.jump(t, None, false, 0);
                }
            }
        }
    }

    pub(super) fn move_cursor<'a>(
        &mut self,
        ui: &Ui,
        keys: bool,
        extent: Extent,
        last_page: usize,
        page_at: impl Fn(usize) -> Option<Layout<'a>>,
    ) -> bool {
        let (t, rows, flow, _) = page_at(extent.page).unwrap();
        let count = extent.count;
        let split = self.split && self.mode == Mode::Compare;
        let visible = ((extent.visible / HEIGHT) as usize)
            .saturating_sub(1)
            .max(1);
        let mut moved = std::mem::take(&mut self.reveal_caret);
        let initial = self.focus.unwrap_or(self.top()).min(rows.len() - 1);
        // Reading a line must never arm it for editing.
        let implicit = self.selection.is_none()
            && !matches!(self.paging.landing, Some(PagePosition::Caret(_)));
        let mut cursor = self.selection.unwrap_or_else(|| {
            Selection::reading(t.page, split.then_some(rows[initial].side()), (initial, 0))
        });
        if let Some(PagePosition::Caret(movement)) = self.paging.landing {
            self.paging.target = cursor
                .enter(t, flow, movement)
                .and_then(|next| PageTarget::adjacent(t.page, count, next));
            self.focus = Some(cursor.head.0);
        }
        if !keys || cursor.kind == SelectionKind::Dragging {
            self.paging.motions.clear();
        } else {
            // Later keys in the same frame are relative to the destination,
            // even when Ctrl+End has to wait for the last block.
            ui.input(|input| {
                self.paging.motions.extend(
                    crate::keys::presses(input)
                        .filter(|(key, m, _)| !m.alt && crate::selection::motion(*key))
                        .map(|(key, m, _)| (key, m)),
                );
            });
            while !matches!(
                self.paging.target,
                Some(PageTarget {
                    position: PagePosition::Caret(_),
                    ..
                })
            ) && let Some((key, modifiers)) = self.paging.motions.pop_front()
            {
                let edge = modifiers.command && matches!(key, Key::Home | Key::End);
                if page_at(cursor.head_page).is_none() || (cursor.head_page != t.page && edge) {
                    cursor.enter(t, flow, PageMove::edge(false, modifiers.shift));
                }
                let Some((text, _, map, _)) = page_at(cursor.head_page) else {
                    continue;
                };
                let movement = cursor.move_key(
                    text,
                    key,
                    modifiers,
                    (visible, map),
                    &mut self.preferred_column,
                );
                if edge && t.book.is_some() {
                    let end = key == Key::End;
                    let page = if end { last_page } else { 0 };
                    if page != t.page {
                        self.paging.target = Some(PageTarget {
                            page,
                            position: PagePosition::Caret(PageMove::edge(end, modifiers.shift)),
                        });
                    }
                } else if let Some(movement) = movement
                    && let Some(target) = PageTarget::adjacent(text.page, count, movement)
                {
                    self.paging.target = if let Some((dest, _, layout, _)) = page_at(target.page) {
                        cursor
                            .enter(dest, layout, movement)
                            .and_then(|next| PageTarget::adjacent(dest.page, count, next))
                    } else {
                        Some(target)
                    };
                }
                moved = true;
            }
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
        }
        self.selection =
            (!implicit || moved || (keys && ui.input(text_menu::select_all))).then_some(cursor);
        moved
    }
}
