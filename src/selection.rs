mod bytes;
use crate::{
    document::{Row, Text, size},
    language::Language,
};
use eframe::egui::{Id, Key, Modifiers, Pos2, Response};
use std::{borrow::Cow, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

// Columns use the galley's character indices, including four spaces per tab.
// Keep the original text for the clipboard and for language server positions.
pub fn columns(s: &str) -> usize {
    s.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

// Where the text of a line starts, for Home and for a jump to the line.
pub fn indentation(raw: &str) -> usize {
    columns(&raw[..raw.len() - raw.trim_start_matches([' ', '\t']).len()])
}

pub fn motion(key: Key) -> bool {
    matches!(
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
}

pub fn byte_at(s: &str, column: usize) -> usize {
    let mut x = 0;
    for (byte, c) in s.char_indices() {
        let w = if c == '\t' { 4 } else { 1 };
        if column < x + w {
            return if w == 4 && column >= x + 2 {
                byte + 1
            } else {
                byte
            };
        }
        x += w;
    }
    s.len()
}

// Arrow movement and deletion must agree on what one character means.
// Ctrl+Left crosses separators then an identifier, Ctrl+Right the reverse.
pub fn step(text: &str, at: usize, back: bool, word: bool) -> usize {
    let mut parts = if back {
        text[..at].graphemes(true)
    } else {
        text[at..].graphemes(true)
    };
    let mut end = at;
    let mut crossed = false;
    while let Some(g) = if back {
        parts.next_back()
    } else {
        parts.next()
    } {
        let newline = g.ends_with('\n');
        if newline && end != at {
            break;
        }
        if g.starts_with(|c| Language::PLAIN.name_char(c)) == back {
            crossed = true;
        } else if crossed {
            break;
        }
        end = if back { end - g.len() } else { end + g.len() };
        if !word || newline {
            break;
        }
    }
    end
}

type Point = (usize, usize);

// egui's public double_clicked() is only true on release. Count presses
// within this row so a held second press selects the word immediately.
#[derive(Default)]
pub struct Clicks {
    last: Option<(Id, Pos2, f64, u8)>,
    unit: Option<Selection>,
}

impl Clicks {
    pub fn press(
        &mut self,
        hit: &Response,
        t: &Text,
        position: Pos2,
        number: bool,
        previous: Option<Selection>,
        mut start: Selection,
    ) -> Selection {
        let now = hit.ctx.input(|s| s.time);
        let cells = start.cells().filter(|_| t.is_hex() && !number);
        if let Some(cells) = cells {
            let byte = start.byte(t, start.head, cells, false).anchor;
            (start.anchor, start.head) = (byte, byte);
        }
        let shift = crate::keys::held(&hit.ctx).shift;
        self.unit = None;
        if shift && let Some(sel) = previous.filter(|s| s.pane == start.pane) {
            self.unit = cells.map(|_| sel.first_byte(t));
            start.anchor_page = sel.anchor_page;
            start.anchor = sel.anchor;
            if number {
                start.fragments[0] = sel.fragments[0];
            }
        }
        let count = if number {
            3
        } else if !shift
            && let Some((prev, at, time, count)) = self.last
            && hit.id == prev
            && count < 3
            && hit.ctx.options(|o| {
                now - time < o.input_options.max_double_click_delay
                    && at.distance(position) < o.input_options.max_click_dist
            })
        {
            count + 1
        } else {
            1
        };
        self.last = Some((hit.id, position, now, count));
        // A line-number click is a triple click. Shift extends from the
        // original row, including all of it even when dragging backwards.
        if number && shift {
            let row = Selection::caret(start.anchor_page, start.pane, start.anchor);
            self.unit = Some(row.line());
        }
        start
    }

    pub fn drag(
        &mut self,
        sel: &mut Selection,
        t: &Text,
        language: Language,
        raw: &str,
        glyph: usize,
    ) {
        let Some((_, _, _, count)) = self.last else {
            return;
        };
        let cells = sel.cells().filter(|_| t.is_hex());
        if count == 1 && cells.is_none() {
            return;
        }
        let mut unit = Selection::caret(sel.head_page, sel.pane, (sel.head.0, glyph));
        if let Some(cells) = cells.filter(|_| count < 3) {
            unit = unit.byte(t, unit.head, cells, count == 2);
        } else if count == 2 {
            unit.word(language, raw);
        } else {
            unit = unit.line();
        }
        let start = *self.unit.get_or_insert(unit);
        if (unit.head_page, unit.anchor) < (start.head_page, start.anchor) {
            sel.anchor = start.head;
            sel.head = unit.anchor;
        } else {
            sel.anchor = start.anchor;
            sel.head = unit.head;
        }
        if count == 3 {
            sel.include_segments(t);
        } else if count == 1 && unit == start {
            // Only the caret is on a byte until the pointer leaves it.
            sel.head = unit.anchor;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionKind {
    #[default]
    Active,
    Dragging,
    // Moving around the file or copying it is safe without clicking
    // into the text. A search result is also a reading selection.
    Reading,
    Search,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor_page: usize,
    pub head_page: usize,
    pub whole: Option<usize>,
    // At most the two end rows of a line selection may continue beyond
    // the displayed segments. Remember source coordinates only for those.
    pub fragments: [Option<(bool, usize)>; 2],
    // Unified view follows the displayed rows. Split view stays in one pane.
    pub pane: Option<usize>,
    pub anchor: Point,
    pub head: Point,
    pub kind: SelectionKind,
}
// A block boundary may be partway through a Page Up/Down gesture.
// The destination has its own wrap layout, so carry the remaining rows.
#[derive(Clone, Copy, Debug)]
pub struct PageMove {
    pub bottom: bool,
    extend: bool,
    column: usize,
    extra: usize,
}

impl PageMove {
    pub fn edge(bottom: bool, extend: bool) -> Self {
        Self {
            bottom,
            extend,
            column: if bottom { usize::MAX } else { 0 },
            extra: 0,
        }
    }
}

impl Selection {
    // A pane belongs only to split selections. Keep the same interpretation
    // of row indices for painting, navigation, editing and background copies.
    fn rows<'a>(&self, t: &'a Text) -> &'a [Row] {
        if self.pane.is_some() {
            &t.split
        } else {
            &t.unified
        }
    }

    // A permalink always opens a single side. Resolve both endpoints, even
    // when the last line is in a later block, and land on the first one.
    pub fn lines(start: &Text, end: &Text, side: usize, first: usize, last: usize) -> Option<Self> {
        let row = |t: &Text, i: usize| t.unified[i].line(side).map(|n| (n, t.number(side, n)));
        let head =
            (0..start.unified.len()).find(|&i| row(start, i).is_some_and(|(_, n)| n == first))?;
        let anchor = (0..end.unified.len())
            .rev()
            .find(|&i| row(end, i).is_some_and(|(_, n)| n == last))?;
        let col = columns(&end.lines[side][row(end, anchor)?.0].raw);
        Some(Self {
            anchor_page: end.page,
            head_page: start.page,
            anchor: (anchor, col),
            head: (head, 0),
            ..Default::default()
        })
    }

    pub fn caret(page: usize, pane: Option<usize>, point: Point) -> Self {
        Self {
            pane,
            head_page: page,
            anchor_page: page,
            head: point,
            anchor: point,
            ..Default::default()
        }
    }

    pub fn reading(page: usize, pane: Option<usize>, point: Point) -> Self {
        Self {
            kind: SelectionKind::Reading,
            ..Self::caret(page, pane, point)
        }
    }

    pub fn move_key(
        &mut self,
        t: &Text,
        key: Key,
        mods: Modifiers,
        (height, flow): (usize, &crate::wrap::Flow),
        preferred: &mut Option<usize>,
    ) -> Option<PageMove> {
        let rows = self.rows(t);
        if self.kind == SelectionKind::Search {
            self.kind = SelectionKind::Reading;
        }
        self.whole = None;
        self.fragments = [None; 2];
        let vertical = matches!(
            key,
            Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
        );
        if t.is_hex() && !vertical {
            *preferred = None;
            return self.move_byte(t, key, mods);
        }
        let cells = t.is_hex().then(|| self.enter_bytes());
        let side_at = |row: usize| self.pane.unwrap_or(rows[row].side());
        let line = |row: usize| {
            let r = rows.get(row)?;
            let side = side_at(row);
            Some(t.lines[side][r.line(side)?].raw.as_str())
        };
        let (row, col) = self.head;
        let raw = line(row).unwrap_or_default();
        let col = col.min(columns(raw));
        let byte = byte_at(raw, col);
        let mut next = (row, col);
        let mut turn = false;
        let mut extra = 0;
        if !vertical {
            *preferred = None;
        }
        let back = matches!(key, Key::Home | Key::PageUp | Key::ArrowUp | Key::ArrowLeft);
        let mut advance = |from: usize| {
            let found = if back {
                (0..from).rev().find(|&i| line(i).is_some())
            } else {
                (from + 1..rows.len()).find(|&i| line(i).is_some())
            };
            found.unwrap_or_else(|| {
                turn = true;
                from
            })
        };
        match key {
            Key::Home | Key::End => {
                if mods.command {
                    next.0 = if back {
                        (0..rows.len()).find(|&i| line(i).is_some())
                    } else {
                        (0..rows.len()).rev().find(|&i| line(i).is_some())
                    }
                    .unwrap_or(row);
                }
                let start = indentation(raw);
                next.1 = if !back {
                    columns(line(next.0).unwrap_or_default())
                } else if mods.command || col == start {
                    0
                } else {
                    start
                };
            }
            Key::ArrowLeft | Key::ArrowRight
                if self.anchor_page == self.head_page
                    && self.anchor != self.head
                    && !mods.shift
                    && !mods.command =>
            {
                next = if back {
                    self.anchor.min(self.head)
                } else {
                    self.anchor.max(self.head)
                };
            }
            Key::ArrowLeft | Key::ArrowRight => {
                let dest = step(raw, byte, back, mods.command);
                if byte != dest {
                    next.1 = columns(&raw[..dest]);
                } else {
                    next.0 = advance(row);
                    if next.0 != row {
                        next.1 = if back {
                            columns(line(next.0).unwrap())
                        } else {
                            0
                        };
                    }
                }
            }
            _ if vertical => {
                let distance = if matches!(key, Key::PageUp | Key::PageDown) {
                    height.max(1)
                } else {
                    1
                };
                let side = side_at(row);
                let mut part = flow.visual(row, side, col) - flow.start(row);
                let piece = flow.piece(row, side, part, raw.len());
                let goal = *preferred.get_or_insert(col - piece.start + piece.indent);
                let mut remaining = distance;
                while remaining > 0 {
                    let end = flow.pieces(next.0, side_at(next.0)) - 1;
                    let step = remaining.min(if back { part } else { end - part });
                    part = if back { part - step } else { part + step };
                    remaining -= step;
                    if remaining == 0 {
                        break;
                    }
                    let target = advance(next.0);
                    if target == next.0 {
                        break;
                    }
                    next.0 = target;
                    part = if back {
                        flow.pieces(target, side_at(target)) - 1
                    } else {
                        0
                    };
                    remaining -= 1;
                }
                extra = remaining.saturating_sub(1);
                let raw = line(next.0).unwrap_or_default();
                let piece = flow.piece(next.0, side_at(next.0), part, raw.len());
                let target = piece.target(goal);
                next.1 = columns(&raw[..byte_at(raw, target)]);
            }
            _ => {}
        }
        self.head = next;
        if let Some(cells) = cells {
            self.snap(t, cells, mods.shift);
        }
        if !mods.shift {
            self.anchor = self.head;
            self.anchor_page = self.head_page;
        }
        turn.then(|| PageMove {
            bottom: back,
            extend: mods.shift,
            column: match key {
                Key::ArrowLeft => usize::MAX,
                Key::ArrowRight => 0,
                _ => preferred.unwrap_or(next.1),
            },
            extra,
        })
    }

    pub fn start(page: usize, pane: Option<usize>, point: Point) -> Self {
        Self {
            kind: SelectionKind::Dragging,
            ..Self::caret(page, pane, point)
        }
    }
    pub fn include_segments(&mut self, t: &Text) {
        let rows = self.rows(t);
        let fragment = |i| {
            let row: &Row = rows.get(i)?;
            let side = self.pane.unwrap_or(row.side());
            let n = row.line(side)?;
            let &(line, col) = t.positions[side].get(n)?;
            let lines = &t.lines[side];
            let continues = lines[n].ending.is_empty()
                && (n + 1 < lines.len() || !t.book.as_ref()?.at_end(side, t.page));
            (col != 0 || continues).then_some((side == 1, line))
        };
        if self.anchor_page == t.page {
            self.fragments[0] = fragment(self.anchor.0);
        }
        if self.head_page == t.page {
            self.fragments[1] = fragment(self.head.0);
        }
    }
    pub fn line(mut self) -> Self {
        self.anchor.1 = 0;
        self.head.1 = usize::MAX;
        self
    }
    pub fn empty(&self) -> bool {
        self.whole.is_none() && self.anchor_page == self.head_page && self.anchor == self.head
    }
    pub fn single_line(&self) -> bool {
        self.whole.is_none()
            && self.fragments == [None; 2]
            && self.head_page == self.anchor_page
            && self.head.0 == self.anchor.0
            && self.head != self.anchor
    }
    pub fn enter(
        &mut self,
        t: &Text,
        flow: &crate::wrap::Flow,
        movement: PageMove,
    ) -> Option<PageMove> {
        let rows = self.rows(t);
        let PageMove {
            bottom,
            extend,
            column,
            extra,
        } = movement;
        let valid = |i: &usize| {
            self.pane
                .is_none_or(|s| [rows[*i].a, rows[*i].b][s].is_some())
        };
        let mut indices = (0..rows.len()).filter(valid);
        let Some(i) = (if bottom {
            indices.next_back()
        } else {
            indices.next()
        }) else {
            return Some(movement);
        };
        let row = rows[i];
        let side = self.pane.unwrap_or(row.side());
        let raw = &t.lines[side][row.line(side).unwrap()].raw;
        let part = if bottom { flow.pieces(i, side) - 1 } else { 0 };
        let piece = flow.piece(i, side, part, raw.len());
        let target = piece.target(column);
        let cells = t.is_hex().then(|| self.enter_bytes());
        self.head_page = t.page;
        self.head = (i, columns(&raw[..byte_at(raw, target)]));
        if let Some(cells) = cells {
            self.snap(t, cells, extend);
        }
        self.whole = None;
        self.fragments = [None; 2];
        if !extend {
            self.anchor = self.head;
            self.anchor_page = t.page;
        }
        if extra == 0 {
            return None;
        }
        self.move_key(
            t,
            if bottom { Key::PageUp } else { Key::PageDown },
            Modifiers {
                shift: extend,
                ..Default::default()
            },
            (extra, flow),
            &mut Some(column),
        )
    }
    // A permalink points at one revision. A unified selection containing
    // both added and deleted lines falls back to the clicked line.
    pub fn source_lines(self, t: &Text, side: usize, row: usize) -> Option<(usize, usize)> {
        if let Some(all) = self.whole {
            let last = t.lines[side].len().checked_sub(1)?;
            return (side == all && t.book.is_none()).then(|| (0, t.number(side, last)));
        }
        let selected = self.around(t, side, row)?;
        let number = |r: &Row| r.line(side).map(|n| t.number(side, n));
        if self.pane.is_none() && selected.iter().any(|r| number(r).is_none()) {
            return None;
        }
        Some((
            selected.iter().find_map(number)?,
            selected.iter().rev().find_map(number)?,
        ))
    }

    // The selected rows, if they are on this page and include this one.
    fn around<'a>(&self, t: &'a Text, side: usize, row: usize) -> Option<&'a [Row]> {
        if self.pane.is_some_and(|p| p != side)
            || self.head_page != t.page
            || self.anchor_page != t.page
        {
            return None;
        }
        let ((lo, _), (hi, col)) = (self.anchor.min(self.head), self.anchor.max(self.head));
        let hi = hi.saturating_sub(usize::from(col == 0 && hi > lo));
        (lo..=hi)
            .contains(&row)
            .then(|| self.rows(t).get(lo..=hi))?
    }

    // Whole lines with their numbers, to show someone else. A selection
    // over both versions reads as a patch.
    pub fn excerpt(&self, t: &Text, side: usize, row: usize) -> Option<Excerpt> {
        if self.whole.is_some() || self.empty() || self.kind == SelectionKind::Search {
            return None;
        }
        let rows = self.around(t, side, row)?;
        let patch = rows.iter().any(|r| r.line(side).is_none()) && self.pane.is_none();
        let mut code = String::new();
        for r in rows {
            let side = if patch { r.side() } else { side };
            let Some(n) = r.line(side) else { continue };
            if patch {
                code.push(match (r.changed, side) {
                    (false, _) => ' ',
                    (true, 0) => '-',
                    (true, _) => '+',
                });
            }
            code.push_str(&t.lines[side][n].raw);
            code.push('\n');
        }
        // Name lines that still exist where there are any.
        let side = if patch { 1 } else { side };
        let mut lines = rows
            .iter()
            .filter_map(|r| r.line(side).map(|n| t.number(side, n)));
        let first = lines.next()?;
        Some(Excerpt {
            side,
            lines: (first, lines.last().unwrap_or(first)),
            code,
            patch,
        })
    }

    // Source line and byte column of the two ends of an edit.
    fn ends(self, t: &Text) -> Option<[(usize, usize); 2]> {
        if !t.editable || self.pane == Some(0) {
            return None;
        }
        if let Some(side) = self.whole {
            return (side == 1).then_some([(0, 0), (t.lines[1].len(), 0)]);
        }
        let point = |(row, col): Point| {
            let n = self.rows(t).get(row)?.b?;
            Some((n, byte_at(&t.lines[1][n].raw, col)))
        };
        Some([
            point(self.anchor.min(self.head))?,
            point(self.anchor.max(self.head))?,
        ])
    }

    // Typing never replaces deleted lines along with the text around them.
    pub(super) fn edit_points(self, t: &Text) -> Option<[(usize, usize); 2]> {
        let rows = self.anchor.0.min(self.head.0)..=self.anchor.0.max(self.head.0);
        let clear = self.whole.is_some()
            || self.pane.is_some()
            || self.rows(t).get(rows)?.iter().all(|r| r.b.is_some());
        clear.then(|| self.ends(t))?
    }

    // Moving whole lines sideways leaves deleted lines between them alone.
    pub fn editable_range(self, t: &Text, lines: bool) -> Option<Range<usize>> {
        let [(first, start), (last, end)] = if lines {
            self.ends(t)?
        } else {
            self.edit_points(t)?
        };
        let offset = size(&t.lines[1][..first]);
        Some(offset + start..offset + size(&t.lines[1][first..last]) + end)
    }

    // Refresh can insert new text between unchanged selection endpoints.
    // Compare the actual bytes that typing would replace. For a bare caret,
    // include three context lines on each side so a common brace or blank
    // line doesn't become a typing target in an unrelated replacement.
    pub fn edit_target(self, t: &Text) -> Option<impl Iterator<Item = (bool, &str, &str)>> {
        let [(first, start), (last, end)] = self.edit_points(t)?;
        let context = if self.empty() { 3 } else { 0 };
        let rows = t.lines[1]
            .iter()
            .enumerate()
            .take(last + 1 + context)
            .skip(first.saturating_sub(context));
        Some(rows.map(move |(n, l)| {
            if context > 0 {
                return (n == first, l.raw.as_str(), l.ending);
            }
            let a = if n == first { start } else { 0 };
            let b = if n == last { end } else { l.raw.len() };
            (false, &l.raw[a..b], if n < last { l.ending } else { "" })
        }))
    }

    pub fn word(&mut self, language: Language, raw: &str) {
        let identifier = |g: &str| g.starts_with(|c| language.name_char(c));
        let byte = byte_at(raw, self.head.1);
        if byte == raw.len() {
            return;
        }
        let Some((mut a, g)) = raw
            .grapheme_indices(true)
            .take_while(|(i, _)| *i <= byte)
            .last()
        else {
            return;
        };
        let mut b = a + g.len();
        if identifier(g) {
            let cell = language.cell(raw, a);
            let before = raw[cell.start..a].graphemes(true).rev();
            for part in before.take_while(|s| identifier(s)) {
                a -= part.len();
            }
            let after = raw[b..cell.end.max(b)].graphemes(true);
            for part in after.take_while(|s| identifier(s)) {
                b += part.len();
            }
        }
        self.anchor.1 = columns(&raw[..a]);
        self.head.1 = columns(&raw[..b]);
    }
    // A changed line can share a prefix with the other revision in
    // unified view. Read those segments from the selected version too.
    fn fragment_side(&self, t: &Text, i: usize) -> Option<usize> {
        self.fragments.iter().flatten().find_map(|&(right, line)| {
            let side = usize::from(right);
            let n = self.rows(t).get(i)?.line(side)?;
            (t.number(side, n) == line).then_some(side)
        })
    }

    pub fn range(&self, t: &Text, row: usize, side: usize) -> Option<Range<usize>> {
        if let Some(which) = self.whole {
            return (which == side).then_some(0..usize::MAX);
        }
        if self.pane.is_some_and(|s| s != side) {
            return None;
        }
        if self.fragment_side(t, row).is_some() {
            return Some(0..usize::MAX);
        }
        let page = t.page;
        let a = (self.anchor_page, self.anchor);
        let b = (self.head_page, self.head);
        let ((ap, (ar, ac)), (bp, (br, bc))) = (a.min(b), a.max(b));
        if (page, row) < (ap, ar)
            || (page, row) > (bp, br)
            || (a == b && self.kind != SelectionKind::Search)
        {
            return None;
        }
        Some(
            (if (page, row) == (ap, ar) { ac } else { 0 })..(if (page, row) == (bp, br) {
                bc
            } else {
                usize::MAX
            }),
        )
    }
    pub fn pages(
        &self,
        t: &Text,
        cancel: impl Fn() -> bool,
    ) -> anyhow::Result<std::ops::RangeInclusive<usize>> {
        let mut lo = self.anchor_page.min(self.head_page);
        let mut hi = self.anchor_page.max(self.head_page);
        if let Some(book) = &t.book {
            for &(right, line) in self.fragments.iter().flatten() {
                let side = usize::from(right);
                lo = lo.min(book.page_for(side, (line, 0), &cancel)?);
                hi = hi.max(book.page_for(side, (line, usize::MAX), &cancel)?);
            }
        }
        Ok(lo..=hi)
    }
    pub fn write_page(&self, t: &Text, out: &mut impl std::io::Write) -> std::io::Result<()> {
        let rows = self.rows(t);
        if let Some(side) = self.whole {
            for l in &t.lines[side] {
                out.write_all(l.raw.as_bytes())?;
                out.write_all(l.ending.as_bytes())?;
            }
            return Ok(());
        }
        if t.is_hex()
            && let Some(cells) = self.cells()
        {
            return self.write_bytes(t, cells, out);
        }
        let a = (self.anchor_page, self.anchor.0);
        let b = (self.head_page, self.head.0);
        let (first, last) = (a.min(b), a.max(b));
        let segments = self.fragments != [None; 2];
        let from = if !segments && first.0 == t.page {
            first.1
        } else {
            0
        };
        let end = if !segments && last.0 == t.page {
            last.1 + 1
        } else {
            rows.len()
        };
        for (i, row) in rows.iter().enumerate().take(end).skip(from) {
            let side = self
                .pane
                .or_else(|| self.fragment_side(t, i))
                .unwrap_or(row.side());
            let Some(n) = row.line(side) else {
                continue;
            };
            let Some(range) = self.range(t, i, side) else {
                continue;
            };
            let line = &t.lines[side][n];
            let s = &line.raw;
            let a = if range.start == 0 {
                0
            } else {
                byte_at(s, range.start)
            };
            let b = if range.end == usize::MAX {
                s.len()
            } else {
                byte_at(s, range.end)
            };
            out.write_all(&s.as_bytes()[a..b])?;
            if (t.page, i) < last {
                out.write_all(line.ending.as_bytes())?;
            }
        }
        Ok(())
    }
    // Never load another block or allocate for the full selection just
    // to highlight it or to put a short selection on the clipboard.
    pub fn small_text<'a, 'b>(
        &self,
        page: impl Fn(usize) -> Option<&'a Text>,
        buf: &'b mut [u8],
    ) -> Option<&'b str> {
        let mut out = &mut *buf;
        let head = page(self.head_page)?;
        if self.whole.is_some() && head.book.is_some() {
            return None;
        }
        for p in self.pages(head, || true).ok()? {
            self.write_page(page(p)?, &mut out).ok()?;
        }
        let left = out.len();
        std::str::from_utf8(&buf[..buf.len() - left]).ok()
    }

    fn cuts_word(&self, language: Language, t: &Text, row: usize, column: usize) -> bool {
        self.rows(t).get(row).is_some_and(|r| {
            let side = self.pane.unwrap_or(r.side());
            r.line(side).is_some_and(|n| {
                let raw = &t.lines[side][n].raw;
                within_word(language, raw, byte_at(raw, column))
            })
        })
    }

    pub fn text(&self, t: &Text) -> String {
        let mut buf = vec![];
        self.write_page(t, &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }
}

pub struct Excerpt {
    pub side: usize,
    pub lines: (usize, usize),
    pub code: String,
    pub patch: bool,
}

pub const SMALL_TEXT_LIMIT: usize = 16 * 1024;

// Every byte stays where it is.
fn fold(language: Language, text: &str) -> Cow<'_, str> {
    match language.case_sensitive() {
        true => text.into(),
        false => text.to_ascii_lowercase().into(),
    }
}

// Whether a word goes on across this point of a line.
fn within_word(language: Language, line: &str, at: usize) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let cell = language.cell(line, at);
    cell.start < at && at < cell.end && line[..at].ends_with(word) && line[at..].starts_with(word)
}

// Keep only the selected literal when scrolling its page out of memory.
// Copy and Select all remain independent of this bounded, visual aid.
#[derive(Default)]
pub struct Occurrences {
    selection: Option<Selection>,
    language: Language,
    query: String,
    // The selection cuts through no word, so neither does another occurrence.
    whole: bool,
}

impl Occurrences {
    pub fn update<'a>(
        &mut self,
        selection: Option<Selection>,
        language: Language,
        page: impl Fn(usize) -> Option<&'a Text>,
    ) -> bool {
        let selection = selection.filter(|s| !s.empty() && s.whole.is_none());
        if self.selection == selection && self.language == language {
            return false;
        }
        self.selection = selection;
        self.language = language;
        self.query.clear();
        if let Some(s) = selection
            && let Some(text) = s.small_text(&page, &mut [0; SMALL_TEXT_LIMIT])
        {
            self.query = fold(language, text).into_owned();
            let ends = [(s.anchor_page, s.anchor), (s.head_page, s.head)];
            self.whole = !ends.into_iter().any(|(n, (row, column))| {
                page(n).is_some_and(|t| s.cuts_word(language, t, row, column))
            });
        }
        true
    }

    pub fn ranges<'a>(
        &self,
        t: &'a Text,
        side: usize,
        n: usize,
        page: impl Fn(usize) -> Option<&'a Text>,
        output: &mut Vec<Range<usize>>,
    ) {
        output.clear();
        if self.query.is_empty() {
            return;
        }
        let lines = &t.lines[side];
        let raw = &lines[n].raw;
        // A multiline match need only look one selection length to either
        // side, which includes the character next to it. Empty endings also
        // join segments of very long source lines.
        let mut around = String::new();
        let (text, offset) = if self.query.contains('\n')
            || (!t.positions[side].is_empty()
                && (n == 0 || lines[n].ending.is_empty() || lines[n - 1].ending.is_empty()))
        {
            let previous = t
                .page
                .checked_sub(1)
                .and_then(&page)
                .map_or(&[][..], |p| &p.lines[side]);
            let next = page(t.page + 1).map_or(&[][..], |p| &p.lines[side]);
            let mut preceding = previous.iter().chain(&lines[..n]);
            let mut before = 0;
            let mut count = 0;
            while before < self.query.len()
                && let Some(line) = preceding.next_back()
            {
                before += line.raw.len() + line.ending.len();
                count += 1;
            }
            for line in previous
                .iter()
                .chain(lines)
                .chain(next)
                .skip(previous.len() + n - count)
            {
                around.push_str(&line.raw);
                around.push_str(line.ending);
                if around.len() >= before + raw.len() + self.query.len() {
                    break;
                }
            }
            (around.as_str(), before)
        } else {
            (raw.as_str(), 0)
        };
        let (mut prev, mut column) = (0, 0);
        for (at, hit) in fold(self.language, text).match_indices(&self.query) {
            let left = at.saturating_sub(offset);
            let right = (at + hit.len()).saturating_sub(offset).min(raw.len());
            let cut = |at| self.whole && within_word(self.language, text, at);
            if left >= right || cut(at) || cut(at + hit.len()) {
                continue;
            }
            let start = column + columns(&raw[prev..left]);
            column = start + columns(&raw[left..right]);
            prev = right;
            if let Some(last) = output.last_mut()
                && last.end == start
            {
                last.end = column;
            } else {
                output.push(start..column);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_lines_shift_across_a_deletion() {
        let mut t = Text::new("a\nold\n  b\n", "a\n  b\n", "rs");
        let s = Selection {
            anchor: (0, 0),
            head: (2, 3),
            ..Default::default()
        };
        assert!(s.editable_range(&t, true).is_none());
        t.editable = true;
        assert!(s.editable_range(&t, false).is_none());
        assert_eq!(s.editable_range(&t, true), Some(0..5));
    }

    #[test]
    fn backwards_drag_skips_alignment_gaps_and_preserves_tabs() {
        let t = Text::new("one\n\tβeta\nend", "one\n\tβeta\nadded\nend", "rs");
        let s = Selection {
            pane: Some(0),
            anchor: (3, 2),
            head: (0, 1),
            ..Default::default()
        };
        assert_eq!(s.text(&t), "ne\n\tβeta\nen");
        let mut s = Selection::start(0, None, (1, 5));
        s.word(Language::PLAIN, "\tβeta");
        assert_eq!(s.text(&t), "βeta");
        assert_eq!(s.range(&t, 1, 1), Some(4..8));
        let mut matches = Occurrences::default();
        matches.update(Some(s), Language::PLAIN, |_| Some(&t));
        let mut spans = vec![];
        matches.ranges(&t, 0, 1, |_| None, &mut spans);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], 4..8);
        let t = Text::new("Total = TOTAL", "Total = TOTAL", "rs");
        for (language, count) in [(Language::RPG, 2), (Language::PLAIN, 1)] {
            let mut s = Selection::start(0, None, (0, 1));
            s.word(language, "Total = TOTAL");
            matches.update(Some(s), language, |_| Some(&t));
            matches.ranges(&t, 0, 0, |_| None, &mut spans);
            assert_eq!(spans.len(), count, "{language:?}");
        }
    }

    #[test]
    fn a_whole_word_is_not_found_inside_others() {
        let line = "id: void $id (id) idea";
        let t = Text::new(line, line, "ts");
        let mut spans = vec![];
        for (selected, found) in [
            (0..2, vec![0..2, 10..12, 14..16]),
            (6..8, vec![0..2, 6..8, 10..12, 14..16, 18..20]),
        ] {
            let mut s = Selection::start(0, None, (0, selected.start));
            s.head.1 = selected.end;
            let mut matches = Occurrences::default();
            matches.update(Some(s), Language::detect("a.ts", ""), |_| Some(&t));
            matches.ranges(&t, 1, 0, |_| None, &mut spans);
            assert_eq!(spans, found);
        }
    }
}

#[test]
fn keyboard_skips_split_gaps_and_keeps_visual_column() {
    let t = Text::new("one\n\tβeta\nend", "one\n\tβeta\nadded\nend", "rs");
    let mut s = Selection::caret(0, Some(0), (1, 0));
    let mut col = None;
    let flow = crate::wrap::Flow::default();
    s.move_key(&t, Key::ArrowRight, Modifiers::NONE, (10, &flow), &mut col);
    assert_eq!(s.head, (1, 4));
    s.move_key(&t, Key::ArrowRight, Modifiers::SHIFT, (10, &flow), &mut col);
    assert_eq!(s.text(&t), "β");
    s.move_key(&t, Key::ArrowDown, Modifiers::NONE, (10, &flow), &mut col);
    assert_eq!(s.head, (3, 3));
    s.move_key(&t, Key::ArrowUp, Modifiers::NONE, (10, &flow), &mut col);
    assert_eq!(s.head, (1, 5));
}
