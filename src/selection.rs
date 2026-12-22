use crate::document::{Row, Text};
use eframe::egui::{Id, Key, Modifiers, Pos2, Ui};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

// Columns use the galley's character indices, including four spaces per tab.
// Keep the original text for the clipboard and for language server positions.
pub fn columns(s: &str) -> usize {
    s.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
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

fn identifier(g: &str) -> bool {
    g.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'))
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
        if identifier(g) == back {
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
    pub fn press(&mut self, ui: &Ui, id: Id, position: Pos2) {
        let now = ui.input(|s| s.time);
        let count = if let Some((prev, at, time, count)) = self.last
            && id == prev
            && count < 3
            && ui.ctx().options(|o| {
                now - time < o.input_options.max_double_click_delay
                    && at.distance(position) < o.input_options.max_click_dist
            }) {
            count + 1
        } else {
            1
        };
        self.last = Some((id, position, now, count));
        self.unit = None;
    }

    pub fn drag(&mut self, sel: &mut Selection, raw: &str, glyph: usize) {
        let Some((_, _, _, count @ (2 | 3))) = self.last else {
            return;
        };
        let mut unit = Selection::caret(sel.head_page, sel.pane, (sel.head.0, glyph));
        if count == 2 {
            unit.word(raw);
        } else {
            unit.anchor.1 = 0;
            unit.head.1 = usize::MAX;
        }
        let start = *self.unit.get_or_insert(unit);
        if (unit.head_page, unit.anchor) < (start.head_page, start.anchor) {
            sel.anchor = start.head;
            sel.head = unit.anchor;
        } else {
            sel.anchor = start.anchor;
            sel.head = unit.head;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor_page: usize,
    pub head_page: usize,
    pub whole: Option<usize>,
    // Unified view follows the displayed rows. Split view stays in one pane.
    pub pane: Option<usize>,
    pub anchor: Point,
    pub head: Point,
    pub dragging: bool,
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
            whole: None,
            head: point,
            anchor: point,
            dragging: false,
        }
    }

    pub fn move_key(
        &mut self,
        t: &Text,
        rows: &[Row],
        key: Key,
        mods: Modifiers,
        (height, flow): (usize, &crate::wrap::Flow),
        preferred: &mut Option<usize>,
    ) -> Option<PageMove> {
        self.whole = None;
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
        let vertical = matches!(
            key,
            Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
        );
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
                next.1 = if back {
                    0
                } else {
                    columns(line(next.0).unwrap_or_default())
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
                let start = flow.piece(row, side, part, raw.len()).start;
                let goal = *preferred.get_or_insert(col - start);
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
                let target = (piece.start + goal).min(piece.end - 1);
                next.1 = columns(&raw[..byte_at(raw, target)]);
            }
            _ => {}
        }
        self.head = next;
        if !mods.shift {
            self.anchor = next;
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
            dragging: true,
            ..Self::caret(page, pane, point)
        }
    }
    pub fn empty(&self) -> bool {
        self.whole.is_none() && self.anchor_page == self.head_page && self.anchor == self.head
    }
    pub fn single_line(&self) -> bool {
        self.whole.is_none()
            && self.head_page == self.anchor_page
            && self.head.0 == self.anchor.0
            && self.head != self.anchor
    }
    pub fn enter(
        &mut self,
        t: &Text,
        rows: &[Row],
        flow: &crate::wrap::Flow,
        movement: PageMove,
    ) -> Option<PageMove> {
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
        let target = piece.start.saturating_add(column).min(piece.end - 1);
        self.head_page = t.page;
        self.head = (i, columns(&raw[..byte_at(raw, target)]));
        self.whole = None;
        if !extend {
            self.anchor = self.head;
            self.anchor_page = t.page;
        }
        if extra == 0 {
            return None;
        }
        self.move_key(
            t,
            rows,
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
    pub fn source_lines(
        self,
        t: &Text,
        rows: &[Row],
        side: usize,
        row: usize,
    ) -> Option<(usize, usize)> {
        if let Some(all) = self.whole {
            let last = t.lines[side].len().checked_sub(1)?;
            return (side == all && t.book.is_none()).then(|| (0, t.number(side, last)));
        }
        if self.pane.is_some_and(|p| p != side)
            || self.head_page != t.page
            || self.anchor_page != t.page
        {
            return None;
        }
        let ((lo, _), (hi, col)) = (self.anchor.min(self.head), self.anchor.max(self.head));
        let hi = hi.saturating_sub(usize::from(col == 0 && hi > lo));
        if !(lo..=hi).contains(&row) {
            return None;
        }
        let selected = rows.get(lo..=hi)?;
        let number = |r: &Row| r.line(side).map(|n| t.number(side, n));
        if self.pane.is_none() && selected.iter().any(|r| number(r).is_none()) {
            return None;
        }
        Some((
            selected.iter().find_map(number)?,
            selected.iter().rev().find_map(number)?,
        ))
    }

    pub fn editable_range(self, t: &Text, rows: &[Row]) -> Option<Range<usize>> {
        let line_start = |n| {
            t.lines[1][..n]
                .iter()
                .map(|l| l.raw.len() + l.ending.len())
                .sum::<usize>()
        };
        if let Some(side) = self.whole {
            return (side == 1).then(|| 0..line_start(t.lines[1].len()));
        }
        let (a, b) = (self.anchor.min(self.head), self.anchor.max(self.head));
        if self.pane == Some(0)
            || (self.pane.is_none() && rows.get(a.0..=b.0)?.iter().any(|r| r.b.is_none()))
        {
            return None;
        }
        let byte = |(row, col): (usize, usize)| {
            let n = rows.get(row)?.b?;
            Some(line_start(n) + byte_at(&t.lines[1][n].raw, col))
        };
        Some(byte(a)?..byte(b)?)
    }

    pub fn word(&mut self, raw: &str) {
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
            for part in raw[..a].graphemes(true).rev().take_while(|s| identifier(s)) {
                a -= part.len();
            }
            for part in raw[b..].graphemes(true).take_while(|s| identifier(s)) {
                b += part.len();
            }
        }
        self.anchor.1 = columns(&raw[..a]);
        self.head.1 = columns(&raw[..b]);
    }
    pub fn range(&self, page: usize, row: usize, side: usize) -> Option<Range<usize>> {
        if let Some(which) = self.whole {
            return (which == side).then_some(0..usize::MAX);
        }
        let a = (self.anchor_page, self.anchor);
        let b = (self.head_page, self.head);
        let ((ap, (ar, ac)), (bp, (br, bc))) = (a.min(b), a.max(b));
        if self.pane.is_some_and(|s| s != side)
            || (page, row) < (ap, ar)
            || (page, row) > (bp, br)
            || a == b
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
    pub fn write_page(
        &self,
        t: &Text,
        rows: &[Row],
        out: &mut impl std::io::Write,
    ) -> std::io::Result<()> {
        if let Some(side) = self.whole {
            for l in &t.lines[side] {
                out.write_all(l.raw.as_bytes())?;
                out.write_all(l.ending.as_bytes())?;
            }
            return Ok(());
        }
        let a = (self.anchor_page, self.anchor.0);
        let b = (self.head_page, self.head.0);
        let (first, last) = (a.min(b), a.max(b));
        let from = if first.0 == t.page { first.1 } else { 0 };
        let end = if last.0 == t.page {
            last.1 + 1
        } else {
            rows.len()
        };
        for (i, row) in rows.iter().enumerate().take(end).skip(from) {
            let side = self.pane.unwrap_or(row.side());
            let Some(n) = row.line(side) else {
                continue;
            };
            let Some(range) = self.range(t.page, i, side) else {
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
        page: impl Fn(usize) -> Option<(&'a Text, &'a [Row])>,
        buf: &'b mut [u8],
    ) -> Option<&'b str> {
        let mut out = &mut *buf;
        for p in self.anchor_page.min(self.head_page)..=self.anchor_page.max(self.head_page) {
            let (text, rows) = page(p)?;
            if self.whole.is_some() && text.book.is_some() {
                return None;
            }
            self.write_page(text, rows, &mut out).ok()?;
        }
        let left = out.len();
        std::str::from_utf8(&buf[..buf.len() - left]).ok()
    }

    pub fn text(&self, t: &Text, rows: &[Row]) -> String {
        let mut buf = vec![];
        self.write_page(t, rows, &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }
}

pub const SMALL_TEXT_LIMIT: usize = 16 * 1024;

// Keep only the selected literal when scrolling its page out of memory.
// Copy and Select all remain independent of this bounded, visual aid.
#[derive(Default)]
pub struct Occurrences {
    selection: Option<Selection>,
    query: String,
}

impl Occurrences {
    pub fn update<'a>(
        &mut self,
        selection: Option<Selection>,
        page: impl Fn(usize) -> Option<(&'a Text, &'a [Row])>,
    ) -> bool {
        let selection = selection.filter(|s| !s.empty() && s.whole.is_none());
        if self.selection == selection {
            return false;
        }
        self.selection = selection;
        self.query.clear();
        if let Some(s) = selection
            && let Some(text) = s.small_text(page, &mut [0; SMALL_TEXT_LIMIT])
        {
            self.query.push_str(text);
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
        // side. Empty endings also join segments of very long source lines.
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
            while before < self.query.len() - 1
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
                if around.len() >= before + raw.len() + self.query.len() - 1 {
                    break;
                }
            }
            (around.as_str(), before)
        } else {
            (raw.as_str(), 0)
        };
        let (mut prev, mut column) = (0, 0);
        for (at, hit) in text.match_indices(&self.query) {
            let left = at.saturating_sub(offset);
            let right = (at + hit.len()).saturating_sub(offset).min(raw.len());
            if left >= right {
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
    fn backwards_drag_skips_alignment_gaps_and_preserves_tabs() {
        let t = Text::new("one\n\tβeta\nend", "one\n\tβeta\nadded\nend", "rs");
        let s = Selection {
            pane: Some(0),
            anchor: (3, 2),
            head: (0, 1),
            ..Default::default()
        };
        assert_eq!(s.text(&t, &t.split), "ne\n\tβeta\nen");
        let mut s = Selection::start(0, None, (1, 5));
        s.word("\tβeta");
        assert_eq!(s.text(&t, &t.unified), "βeta");
        assert_eq!(s.range(0, 1, 1), Some(4..8));
        let mut matches = Occurrences::default();
        matches.update(Some(s), |_| Some((&t, &t.unified)));
        let mut spans = vec![];
        matches.ranges(&t, 0, 1, |_| None, &mut spans);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], 4..8);
    }
}

#[test]
fn keyboard_skips_split_gaps_and_keeps_visual_column() {
    let t = Text::new("one\n\tβeta\nend", "one\n\tβeta\nadded\nend", "rs");
    let mut s = Selection::caret(0, Some(0), (1, 0));
    let mut col = None;
    let flow = crate::wrap::Flow::default();
    s.move_key(
        &t,
        &t.split,
        Key::ArrowRight,
        Modifiers::NONE,
        (10, &flow),
        &mut col,
    );
    assert_eq!(s.head, (1, 4));
    s.move_key(
        &t,
        &t.split,
        Key::ArrowRight,
        Modifiers::SHIFT,
        (10, &flow),
        &mut col,
    );
    assert_eq!(s.text(&t, &t.split), "β");
    s.move_key(
        &t,
        &t.split,
        Key::ArrowDown,
        Modifiers::NONE,
        (10, &flow),
        &mut col,
    );
    assert_eq!(s.head, (3, 3));
    s.move_key(
        &t,
        &t.split,
        Key::ArrowUp,
        Modifiers::NONE,
        (10, &flow),
        &mut col,
    );
    assert_eq!(s.head, (1, 5));
}
