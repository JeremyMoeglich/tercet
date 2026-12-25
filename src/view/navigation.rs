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

    /// The version and line of the caret or change that is in view, or else of
    /// the top of the window, as with a heading that sticks there.
    pub fn here(&self, t: &Text) -> Option<(usize, usize)> {
        let (t, at) = self.spot(t);
        let row = self.rows(t).get(at.row)?;
        let line = |side| Some((side, t.source_position(side, row.line(side)?, 0).0));
        line(at.side).or_else(|| line(1 - at.side))
    }

    /// The nearest place to that in one version.
    pub fn here_on(&self, t: &Text, side: usize) -> Option<(usize, usize)> {
        let (t, at) = self.spot(t);
        let column = if at.side == side { at.column } else { 0 };
        self.nearest(t, at.row, side, column)
    }

    fn spot<'a>(&'a self, t: &'a Text) -> (&'a Text, crate::wrap::Anchor) {
        let point = match self.selection {
            Some(s) => Some((s.head_page, s.head.0)),
            None => self.focus.map(|row| (t.page, row)),
        };
        // What is out of view isn't read either.
        let pages = self.paging.neighbors.iter().flatten().map(|t| &**t);
        let read = std::iter::once(t)
            .chain(pages)
            .find(|t| t.page == self.reading_page);
        read.filter(|t| point == Some((t.page, self.reading.row)))
            .map_or((t, self.anchor), |t| (t, self.reading))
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
        let prose = !crate::lsp::supported(language) || self.quoted(t, side, n, at);
        crate::links::at(raw, at, prose)
    }

    // Whether this is in a comment or a string.
    fn quoted(&self, t: &Text, side: usize, n: usize, at: usize) -> bool {
        let styles = t.styles(self.options.language_of(t.file_info));
        let spans = styles.as_ref().and_then(|styles| styles.get(side, n));
        spans.is_some_and(|spans| {
            let i = spans.partition_point(|(end, _)| *end <= at);
            (spans.get(i)).is_some_and(|(_, ink)| matches!(*ink, STRING | COMMENT))
        })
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
        let raw = &t.lines[side][n].raw;
        let (column, word) = language.identifier(raw, col)?;
        let (line, start) = t.position(side, n);
        let at = crate::selection::byte_at(raw, col);
        Some(Position {
            language,
            line,
            column: start + column,
            word,
            base: side == 0,
            prose: !language.code() || self.quoted(t, side, n, at),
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
            self.land_change(t, self.rows(t).iter().position(|r| r.changed), false);
        }
    }

    // The first row of a change, or its last row on the way back.
    fn land_change(&mut self, t: &Text, row: Option<usize>, back: bool) {
        self.focus = row.filter(|_| !self.whole());
        self.selection = None;
        self.preferred_column = None;
        self.offset = None;
        self.anchor = crate::wrap::Anchor::near(row.unwrap_or(0), 0.);
        self.anchor.above = back;
        let Some(row) = row.filter(|_| !back) else {
            return;
        };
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

    /// Whether the text on screen is where the last jump or step leads.
    pub fn settled(&self, t: &Text) -> bool {
        let paging = &self.paging;
        self.rows(t).is_empty()
            || !self.anchor.jumping()
                && self.offset.is_none()
                && paging.landing.is_none()
                && paging.target.is_none()
    }

    // A file on its own was added or deleted as a whole, unless marks beside
    // it say what changed.
    fn whole(&self) -> bool {
        self.mode != Mode::Compare && self.gutter.is_none()
    }

    fn changed(&self, t: &Text, row: usize) -> bool {
        let row = self.rows(t)[row];
        match &self.gutter {
            Some(gutter) => row.b.is_some_and(|n| gutter.covers(t.number(1, n))),
            None => row.changed || self.whole(),
        }
    }

    // The next row that begins a change, or on the way back ends one.
    fn next_change(&self, t: &Text, at: Option<usize>, back: bool) -> Option<usize> {
        let count = self.rows(t).len();
        let changed = |i| self.changed(t, i);
        if back {
            let ends = |&i: &usize| changed(i) && (i + 1 == count || !changed(i + 1));
            (0..at.unwrap_or(count)).rev().find(ends)
        } else {
            let first = t.book.as_ref().is_none_or(|b| !b.continued(t.page));
            let starts = |&i: &usize| changed(i) && if i == 0 { first } else { !changed(i - 1) };
            (at.map_or(0, |i| i + 1)..count).find(starts)
        }
    }

    // The lines that fit completely, counted from the top of this page.
    fn lines(&self) -> Range<isize> {
        let bottom = (self.scroll.y + self.height) / HEIGHT;
        (self.scroll.y / HEIGHT).ceil() as isize..bottom.floor() as isize
    }

    // Where the next step starts: the marked row, or else the edge of the
    // window that a reader coming from the other direction has reached.
    fn standing(&self, t: &Arc<Text>, back: bool) -> usize {
        let Some(flow) = self.layouts.shown(t) else {
            return self.focus.unwrap_or(self.top());
        };
        let lines = self.lines();
        let last = self.rows(t).len().saturating_sub(1);
        let row = |line: isize| flow.row(line.max(0) as usize).min(last);
        let (first, last) = (self.top().min(last), row(lines.end - 1));
        self.focus
            .filter(|row| (first..=last).contains(row))
            .unwrap_or(if back { last } else { first })
    }

    /// The line of the newer version where the next step starts.
    pub fn standing_line(&self, t: &Arc<Text>, back: bool) -> Option<usize> {
        let row = self.rows(t).get(self.standing(t, back))?;
        Some(t.number(1, row.b?))
    }

    // Whether nothing follows this page.
    fn last_page(&self, t: &Text) -> bool {
        let side = usize::from(self.mode != Mode::Previous);
        t.book.as_ref().is_none_or(|b| b.at_end(side, t.page))
    }

    // Whether there is another page, and the change at the edge of this one
    // goes on there up to a line counted from the seam.
    fn crosses(&self, t: &Text, line: isize, back: bool) -> bool {
        let next = &self.paging.neighbors[usize::from(!back)];
        let shown = |t| Some((t, self.layouts.shown(t)?));
        let Some((next, flow)) = next.as_ref().and_then(shown) else {
            // Not read yet, so nothing of it is on screen.
            return if back { t.page > 0 } else { !self.last_page(t) };
        };
        let count = self.rows(next).len();
        let line = if back {
            flow.start(count) as isize + line
        } else {
            line
        };
        if !(0..flow.start(count) as isize).contains(&line) {
            return false;
        }
        let row = flow.row(line as usize);
        let mut rest = if back { row..count } else { 0..row + 1 };
        rest.all(|i| self.changed(next, i))
    }

    // Turn a page within a change that goes on past the window. Two lines
    // stay in sight to connect the pages.
    fn read_on(&mut self, t: &Arc<Text>, back: bool) -> bool {
        let Some(flow) = self.layouts.shown(t).filter(|_| !t.is_hex()) else {
            return false;
        };
        let lines = self.lines();
        let count = self.rows(t).len();
        let total = flow.start(count) as isize;
        let line = if back { lines.start - 1 } else { lines.end };
        let inside = (0..total).contains(&line);
        let edge = match inside {
            true => flow.row(line as usize),
            false if back => 0,
            false => count - 1,
        };
        let from = self.standing(t, back);
        let seam = if back { 0 } else { total };
        if !(from.min(edge)..=from.max(edge)).all(|i| self.changed(t, i))
            || !inside && !self.crosses(t, line - seam, back)
        {
            return false;
        }
        let height = lines.len() as isize;
        let top = if back {
            let top = (lines.start + 2 - height).min(lines.start - 1);
            if t.page == 0 { top.max(0) } else { top }
        } else {
            (lines.end - 2).max(lines.start + 1)
        };
        let mut y = top as f32 * HEIGHT;
        if !back && self.last_page(t) {
            y = y.min(total as f32 * HEIGHT - self.height);
        }
        self.focus = (!self.whole()).then_some(edge);
        self.selection = None;
        self.preferred_column = None;
        self.offset = Some(vec2(self.scroll.x, y));
        true
    }

    /// Show more of this change or else the next one. False if that isn't on
    /// this page, or only the marks beside the text know where it is.
    pub fn step(&mut self, t: &Arc<Text>, back: bool) -> bool {
        if self.read_on(t, back) {
            return true;
        }
        if self.gutter.is_some() {
            return false;
        }
        let row = self.next_change(t, Some(self.standing(t, back)), back);
        if row.is_some() {
            self.land_change(t, row, back);
            self.anchor.step();
        }
        row.is_some()
    }

    // On the way back a change that fits looks the same as on the way there.
    // A longer one is read from its end.
    pub(super) fn arrive_above(&mut self, t: &Text, flow: &Flow, height: f32) {
        let end = self.anchor.row;
        let fits = |start| (flow.start(end + 1) - flow.start(start)) as f32 * HEIGHT <= height;
        let mut start = end;
        while start > 0 && fits(start) && self.changed(t, start - 1) {
            start -= 1;
        }
        if fits(start) {
            let from = self.anchor;
            self.land_change(t, Some(start), false);
            self.anchor.same_way(from);
        } else {
            self.anchor.row = start;
            self.anchor.reach((end + 2).min(self.rows(t).len() - 1));
        }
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
            Jump::Gutter { line, back } => {
                let row = self.point(t, 1, line, 0).map(|(row, _)| row);
                self.land_change(t, row, back);
                if self.reading_page == t.page {
                    self.anchor.step();
                }
            }
            Jump::Change { back } => {
                if let Some((side, line, column, text)) =
                    matched.and_then(|text| self.changed_text(t, text))
                {
                    self.jump(t, Some(line), side == 0, column);
                    self.mark_result(t, side, line, column, text);
                } else {
                    self.land_change(t, self.next_change(t, None, back), back);
                }
            }
        }
    }

    // Where a change first mentions this text.
    fn changed_text<'a>(&self, t: &'a Text, text: &str) -> Option<(usize, usize, usize, &'a str)> {
        let re = regex::RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .build()
            .ok()?;
        let whole = self.whole();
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
