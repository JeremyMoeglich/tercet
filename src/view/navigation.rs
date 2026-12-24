//! Keep source locations and caret movement independent of painting.
use super::*;
use crate::{
    document::{Row, size},
    scroll::{Extent, Position as PagePosition, Target as PageTarget},
    selection::{PageMove, indentation},
    wrap::Flow,
};
use std::{ops::Range, sync::Arc};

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

    // The nearest line of one version. A row that only the other version has
    // leads to the next row below it, or above it at the end.
    pub fn line_on(&self, t: &Text, side: usize) -> Option<(usize, usize)> {
        let (text, row, pane, column) = self.cell(t, true)?;
        let pane = pane.or_else(|| Some(self.rows(text).get(row)?.side()))?;
        self.nearest(text, row, side, if pane == side { column } else { 0 })
    }

    // The same for the caret if it is in view, or else the middle of the screen.
    pub fn reading_on(&self, t: &Arc<Text>, side: usize) -> Option<(usize, usize)> {
        let reading = self.capture_reading(t)?;
        let at = reading.point;
        let column = if at.side == side { at.column } else { 0 };
        self.nearest(&reading.text, at.row, side, column)
    }

    fn nearest(&self, t: &Text, row: usize, side: usize, column: usize) -> Option<(usize, usize)> {
        let rows = self.rows(t);
        let line = |row: &Row| row.line(side);
        if let Some(n) = line(rows.get(row)?) {
            return Some(t.source_position(side, n, column));
        }
        let below = rows[row..].iter().find_map(line);
        let n = below.or_else(|| rows[..row].iter().rev().find_map(line))?;
        Some(t.source_position(side, n, 0))
    }

    pub(super) fn source_cell<'a>(
        &'a self,
        t: &'a Text,
        implicit: bool,
    ) -> Option<(&'a Text, usize, usize, usize)> {
        let (text, row, pane, column) = self.cell(t, implicit)?;
        let row = self.rows(text).get(row)?;
        let side = pane.unwrap_or_else(|| row.side());
        Some((text, side, row.line(side)?, column))
    }

    // The row the reader is on, in the version they chose if there are two.
    fn cell<'a>(
        &'a self,
        t: &'a Text,
        implicit: bool,
    ) -> Option<(&'a Text, usize, Option<usize>, usize)> {
        if let Some(sel) = self.selection {
            let text = if sel.head_page == t.page {
                t
            } else {
                self.paging
                    .neighbors
                    .iter()
                    .flatten()
                    .find(|other| other.page == sel.head_page)?
            };
            Some((text, sel.head.0, sel.pane, sel.head.1))
        } else if self.find.open
            && let Some((row, side, col)) = self.find.active(t, self.rows(t))
            && self.focus == Some(row)
        {
            Some((t, row, Some(side), col))
        } else {
            implicit.then(|| (t, self.focus.unwrap_or(self.top()), None, 0))
        }
    }

    pub fn symbol(
        &self,
        t: &Text,
        hit: &Hit,
        snapshot: Option<&crate::git::Snapshot>,
    ) -> Option<Position> {
        if t.is_hex()
            || self.options.format == crate::format::Format::JsonFormatted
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

    pub fn stand(&mut self, at: Selection, page: usize) {
        self.focus = (at.head_page == page).then_some(at.head.0);
        self.preferred_column = None;
        self.selection = Some(at);
    }

    // Paths and web links at the caret.
    pub fn links(&self, t: &Text) -> Option<Candidates> {
        let (text, side, n, col) = self.source_cell(t, false)?;
        let at = |col| self.candidates(text, side, n, col);
        at(col).or_else(|| at(col.checked_sub(1)?))
    }

    pub(super) fn candidates(
        &self,
        t: &Text,
        side: usize,
        n: usize,
        col: usize,
    ) -> Option<Candidates> {
        if t.is_hex() {
            return None;
        }
        let raw = &t.lines[side][n].raw;
        let at = crate::selection::byte_at(raw, col);
        let language = self.options.language_of(t.file_info);
        let prose = !crate::lsp::supported(language)
            || t.styles(language).is_some_and(|styles| {
                styles.get(side, n).is_some_and(|spans| {
                    let i = spans.partition_point(|(end, _)| *end <= at);
                    spans
                        .get(i)
                        .is_some_and(|(_, ink)| matches!(*ink, STRING | COMMENT))
                })
            });
        crate::links::at(raw, at, prose)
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
        if !t.file_info.source_lines() {
            return None;
        }
        let language = self.options.language_of(t.file_info);
        let (column, word) = language.identifier(&t.lines[side][n].raw, col)?;
        let (line, start) = t.position(side, n);
        Some(Position {
            language,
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

    // Select from here to the caret.
    pub fn extend(&mut self, t: &Text, line: usize, column: usize) {
        if let Some(point) = self.point(t, 1, line, column)
            && let Some(s) = &mut self.selection
        {
            s.anchor = point;
        }
    }

    // Where typing starts from the marked reading position.
    pub fn reading_caret(&self, t: &Text) -> Option<Selection> {
        let split = self.split && self.mode == Mode::Compare;
        if let Some(s) = self.selection {
            return Some(Selection::caret(s.head_page, s.pane, s.head));
        }
        let rows = self.rows(t);
        let row = self.focus?;
        let (row, side, column) = match self.find.active(t, rows) {
            Some(found) if found.0 == row => found,
            _ => {
                // A change starts with what it removes. Type into what
                // replaced it, at the first difference.
                let row = (row..rows.len()).find(|&i| rows[i].b.is_some())?;
                let line = &t.lines[1][rows[row].b?];
                let start = line.highlights.first().map(|r| r.start);
                (row, 1, start.unwrap_or(indentation(&line.raw)))
            }
        };
        let pane = split.then_some(side);
        Some(Selection::caret(t.page, pane, (row, column)))
    }

    // Where a line of the working copy is on the screen.
    pub fn pin(&self, t: &Arc<Text>, line: usize) -> Option<crate::wrap::Anchor> {
        let (row, _) = self.point(t, 1, line, 0)?;
        Some(self.layouts.shown(t)?.pin(self.scroll, row, 1, 0))
    }

    // Keep a line there after an edit, or else the first visible row. A
    // watcher refresh can arrive before the first paint, so the reading
    // position must exist even when the edit removed rows.
    pub fn hold(&mut self, t: &Text, pin: Option<(usize, crate::wrap::Anchor)>) {
        if let Some((line, pin)) = pin
            && let Some((row, _)) = self.point(t, 1, line, 0)
        {
            self.anchor = pin;
            self.anchor.row = row;
        }
        let rows = self.rows(t);
        let row = self.anchor.row.min(rows.len().saturating_sub(1));
        let side = rows.get(row).map_or(1, |r| r.side());
        self.anchor.row = row;
        self.reading = self.anchor;
        self.reading.side = side;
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
            if column == 0
                && let Some((text, side, n, _)) = self.source_cell(t, false)
            {
                let start = indentation(&text.lines[side][n].raw);
                if let Some(s) = &mut self.selection {
                    (s.head.1, s.anchor.1) = (start, start);
                }
            }
            self.offset = None;
            self.anchor = crate::wrap::Anchor::near(self.focus.unwrap_or(0), 0.);
            self.anchor.side = usize::from(self.mode != Mode::Previous && !base);
            self.anchor.column = self.selection.map_or(0, |s| s.head.1);
        } else {
            self.land_change(t, self.rows(t).iter().position(|r| r.changed));
        }
    }

    fn land_change(&mut self, t: &Text, row: Option<usize>) {
        self.focus = row;
        self.selection = None;
        self.preferred_column = None;
        self.offset = None;
        self.anchor = crate::wrap::Anchor::near(row.unwrap_or(0), 0.);
        let Some(row) = row else { return };
        // A single line can span many screens. Prefer the actual edit,
        // including a pure insertion marked only on the following + row.
        let rows = self.rows(t);
        for i in row..=(row + 1).min(rows.len() - 1) {
            let r = rows[i];
            if i != row && (!r.changed || r.a.is_some() || rows[row].b.is_some()) {
                break;
            }
            for side in [1, 0] {
                if let Some(n) = r.line(side)
                    && let Some(mark) = t.lines[side][n].highlights.first()
                {
                    self.focus = Some(i);
                    self.anchor.row = i;
                    self.anchor.side = side;
                    self.anchor.column = mark.start;
                    return;
                }
            }
        }
    }

    // Mark the whole change when navigating without a caret. Only a
    // screenful on either side can be visible, even in a huge rewrite.
    pub(super) fn focused_change(&self, t: &Text, height: f32) -> Range<usize> {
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

    // What undoes the change around this row: the bytes of the working copy
    // that it added and the old lines that go there instead.
    pub fn original(&self, t: &Text, row: usize) -> Option<(Range<usize>, String)> {
        let rows = self.rows(t);
        if !t.editable || !rows.get(row)?.changed {
            return None;
        }
        let edge = |r: &Row| !r.changed;
        let start = rows[..row].iter().rposition(edge).map_or(0, |i| i + 1);
        let change = &rows[start..];
        let change = &change[..change.iter().position(edge).unwrap_or(change.len())];
        let lines = &t.lines[1];
        let first = start.checked_sub(1).and_then(|i| rows[i].b);
        let first = first.map_or(0, |n| n + 1);
        let last = change.iter().rev().find_map(|r| r.b);
        let at = size(&lines[..first]);
        let range = at..at + size(&lines[first..last.map_or(first, |n| n + 1)]);
        // A file converted between LF and CRLF stays that way.
        let crlf = t.endings.map(|ending| ending.ends_with("CRLF"));
        let converted = (crlf[0] != crlf[1] && !t.endings.contains(&""))
            .then_some(["\n", "\r\n"][usize::from(crlf[1])]);
        let mut old = String::new();
        for line in change.iter().filter_map(|r| r.a).map(|n| &t.lines[0][n]) {
            old += &line.raw;
            old += converted
                .filter(|_| !line.ending.is_empty())
                .unwrap_or(line.ending);
        }
        Some((range, old))
    }

    // The row a command about the change being read refers to.
    pub fn marked(&self, t: &Text) -> Option<usize> {
        self.selection
            .map(|s| s.head.0)
            .or(self.focus)
            .filter(|&i| t.editable && self.rows(t).get(i).is_some_and(|r| r.changed))
    }

    pub fn step(&mut self, t: &Text, back: bool, from_edge: bool) -> bool {
        let rows = self.rows(t);
        let mut pos = self.focus.unwrap_or(self.top()).min(rows.len());
        // We may have landed on an added line after its deleted counterpart.
        if back
            && !from_edge
            && self.selection.is_none()
            && rows.get(pos).is_some_and(|r| r.changed)
        {
            while pos > 0 && rows[pos - 1].changed {
                pos -= 1;
            }
        }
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
        self.land_change(t, Some(row));
        if !from_edge {
            self.anchor.step();
        }
        true
    }

    pub(super) fn remember_position(
        &mut self,
        height: f32,
        pages: [Option<Layout<'_>>; 3],
        visible: Option<Selection>,
        wrap: bool,
    ) {
        // Follow a visible selection or hunk before falling back to the
        // middle of the viewport. The point can be in an adjacent page.
        let current_page = pages[1].unwrap();
        let current = current_page.0.page;
        let point = self
            .selection
            .filter(|s| s.head_page != current || self.focus.is_some() || !s.empty())
            .or(visible)
            .or_else(|| {
                self.focus
                    .map(|row| Selection::reading(current, None, (row, 0)))
            });
        let caret = point.and_then(|s| {
            if s.whole.is_some() {
                return None;
            }
            let (_, lines, layout, origin) = pages
                .into_iter()
                .flatten()
                .find(|(t, ..)| t.page == s.head_page)?;
            let (row, column) = s.head;
            let r = lines.get(row)?;
            let side = s.pane.unwrap_or(r.side());
            let top = self.scroll - vec2(0., origin);
            let point = layout.caret_anchor(top, height, row, side, column)?;
            Some((s.head_page, point))
        });
        (self.reading_page, self.reading) = caret.unwrap_or_else(|| {
            let middle = self.scroll.y + height * 0.5;
            let (page, lines, layout, origin) = pages
                .into_iter()
                .flatten()
                .find(|(_, lines, layout, origin)| {
                    middle >= *origin
                        && middle < *origin + layout.start(lines.len()) as f32 * HEIGHT
                })
                .unwrap_or(current_page);
            let top = self.scroll - vec2(0., origin);
            let mut center = layout.center_anchor(top, height, lines);
            // Toggling wrap after a horizontal pan should keep the exact
            // column, even when it falls in the middle of a wrapped row.
            if wrap
                && page.page == self.reading_page
                && (center.row, center.side) == (self.reading.row, self.reading.side)
                && layout.visual(center.row, center.side, self.reading.column)
                    == layout.visual(center.row, center.side, center.column)
            {
                center.column = self.reading.column;
            }
            (page.page, center)
        });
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
            Jump::Start | Jump::Related { .. } | Jump::JsonField { .. } => {
                self.jump(t, None, false, 0)
            }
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
                    self.place(t, line, side == 0, column);
                    self.mark_result(t, side, line, column, word);
                }
            }
            Jump::Restore {
                side,
                line,
                column,
                caret,
                ..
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
                if let Some((side, line, column, text)) =
                    matched.and_then(|text| self.changed_text(t, text))
                {
                    self.jump(t, Some(line), side == 0, column);
                    self.mark_result(t, side, line, column, text);
                } else if !self.step(t, back, true) {
                    self.jump(t, None, false, 0);
                }
            }
        }
    }

    // Where a change first mentions this text. A file on its own was added
    // or deleted as a whole.
    fn changed_text<'a>(&self, t: &'a Text, text: &str) -> Option<(usize, usize, usize, &'a str)> {
        let re = regex::RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .build()
            .ok()?;
        let whole = self.mode != Mode::Compare;
        let rows = self.rows(t).iter().filter(|row| row.changed || whole);
        rows.flat_map(|row| [0, 1].map(|side| (side, row.line(side))))
            .find_map(|(side, n)| {
                let raw = &t.lines[side][n?].raw;
                let found = re.find(raw)?;
                let column = raw[..found.start()].encode_utf16().count();
                let (line, start) = t.position(side, n?);
                Some((side, line, start + column, found.as_str()))
            })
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

#[test]
fn reverting_every_change_restores_the_old_file() {
    let undo = |old: &str, new: &str, split| {
        let mut t = Text::new(old, new, "rs");
        t.allow_input(Mode::Compare);
        let view = View {
            split,
            ..Default::default()
        };
        // From the last, so that the ranges before it stay valid.
        let mut text = new.to_owned();
        let mut done = text.len() + 1;
        for row in (0..view.rows(&t).len()).rev() {
            if let Some((range, lines)) = view.original(&t, row)
                && range.start < done
            {
                done = range.start;
                text.replace_range(range, &lines);
            }
        }
        text
    };
    for split in [false, true] {
        for (old, new) in [
            ("a\nb\nc\nd\n", "new\na\nB1\nB2\nd\nend"),
            ("one\r\ntwo\r\nthree\r\nend", "one\r\nTWO\nthree\r\n"),
            ("gone\n", ""),
            ("a\nb", "a"),
        ] {
            assert_eq!(undo(old, new, split), old);
        }
        let converted = undo("a\nb\nc\nd\n", "a\r\nB\r\nc\r\nd\r\n", split);
        assert_eq!(converted, "a\r\nb\r\nc\r\nd\r\n");
    }
}
