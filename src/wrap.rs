// The document, selection and find index always use logical rows and expanded
// character columns. Only the viewport needs to know where a line folds.
use crate::{
    document::{Row, Text},
    view::HEIGHT,
};
use eframe::egui::{Vec2, vec2};
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Weak},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    #[default]
    Scroll,
    Restore,
    Jump,
    Step,
    // Down to this row.
    Through(usize),
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub row: usize,
    placement: Placement,
    pub side: usize,
    pub column: usize,
    offset: Vec2,
}

impl Anchor {
    pub fn jumping(self) -> bool {
        self.placement != Placement::Scroll
    }

    pub fn visible(mut self, height: f32) -> Self {
        self.offset.y = self.offset.y.max(HEIGHT - height);
        self
    }

    pub fn restore(&mut self) {
        self.placement = Placement::Restore;
    }

    pub fn step(&mut self) {
        self.placement = Placement::Step;
    }

    // Stay here unless this later row would be below the window.
    pub fn reach(&mut self, row: usize) {
        self.placement = Placement::Through(row);
    }

    pub fn near(row: usize, x: f32) -> Self {
        Self {
            row,
            placement: Placement::Jump,
            offset: vec2(x, 0.),
            ..Self::default()
        }
    }
}

#[derive(Default, Clone, Copy, Debug)]
struct Cut {
    byte: usize,
    column: usize,
}

struct Breaks {
    cuts: Vec<Cut>,
    indent: usize,
}

#[derive(Default)]
pub struct Flow {
    // One sentinel beyond the final row. An empty table is the identity.
    starts: Vec<usize>,
    lines: [HashMap<usize, Breaks>; 2],
    hidden: Vec<Range<usize>>,
}

#[derive(Default)]
struct Entry {
    text: Weak<Text>,
    widths: [usize; 2],
    collapsed: bool,
    flow: Arc<Flow>,
}

// Keep only the active page and its neighbors. A resize that doesn't change
// the number of columns doesn't invalidate the break points.
#[derive(Default)]
pub struct Cache([Entry; 3]);
impl Cache {
    pub fn get(&mut self, text: &Arc<Text>, widths: [usize; 2], collapsed: bool) -> Arc<Flow> {
        let slot = &mut self.0[text.page % 3];
        let key = Arc::downgrade(text);
        let split = widths[1] != 0;
        let reset = !key.ptr_eq(&slot.text)
            || slot.collapsed != collapsed
            || (slot.widths[1] != 0) != split;
        if reset || slot.widths != widths {
            let hidden = if !collapsed {
                vec![]
            } else if reset {
                gaps(if split { &text.split } else { &text.unified })
            } else {
                slot.flow.hidden.clone()
            };
            *slot = Entry {
                text: key,
                widths,
                collapsed,
                flow: Arc::new(Flow::layout(text, widths, hidden)),
            };
        }
        slot.flow.clone()
    }

    // The layout this text was last drawn with.
    pub fn shown(&self, text: &Arc<Text>) -> Option<&Flow> {
        let slot = &self.0[text.page % 3];
        Arc::downgrade(text)
            .ptr_eq(&slot.text)
            .then_some(&*slot.flow)
    }

    pub fn reveal(&mut self, text: &Text, row: usize) -> Arc<Flow> {
        let slot = &mut self.0[text.page % 3];
        if slot.flow.hidden(row).is_some() {
            let mut hidden = slot.flow.hidden.clone();
            hidden.retain(|r| !r.contains(&row));
            slot.flow = Arc::new(Flow::layout(text, slot.widths, hidden));
        }
        slot.flow.clone()
    }
}

// Keep three lines on each side of an edit. A file with no text edits
// (e.g. a chmod or a pure rename) stays entirely readable.
fn gaps(rows: &[Row]) -> Vec<Range<usize>> {
    let mut hidden = vec![];
    let mut at = 0;
    for run in rows.chunk_by(|a, b| a.changed == b.changed) {
        let start = at;
        at += run.len();
        if run[0].changed || run.len() == rows.len() {
            continue;
        }
        let first = if start == 0 { 0 } else { start + 3 };
        let end = if at == rows.len() {
            at
        } else {
            at.saturating_sub(3)
        };
        if end >= first + 6 {
            hidden.push(first..end);
        }
    }
    hidden
}

// Prefer whitespace and closing delimiters in the latter half of a row.
// Otherwise fill the row, keeping graphemes together.
// The common ASCII path needs no allocation or shaping of off-screen text.
fn breaks(mut raw: &str, mut width: usize) -> Breaks {
    let boundary = |b: u8| b.is_ascii_whitespace() || matches!(b, b',' | b';' | b')' | b'}' | b']');
    let mut indent = 0;
    let mut cuts = Vec::new();
    let mut start = Cut::default();
    while raw.len().saturating_mul(4) > width {
        let mut end = Cut::default();
        let mut split = None;
        let mut cells = 0;
        let prefix = &raw.as_bytes()[..raw.len().min(width + 1)];
        if prefix.is_ascii() && !prefix.contains(&b'\t') {
            if raw.len() <= width {
                break;
            }
            let n = prefix[..width]
                .iter()
                .rposition(|&b| boundary(b))
                .filter(|&i| {
                    i >= width / 2 && prefix[..=i].iter().any(|b| !b.is_ascii_whitespace())
                })
                .map_or(width, |i| i + 1);
            end = Cut { byte: n, column: n };
        } else {
            for g in raw.graphemes(true) {
                let (w, columns) = if g == "\t" {
                    (4, 4)
                } else {
                    (g.width(), g.chars().count())
                };
                if cells + w > width && end.byte > 0 {
                    break;
                }
                cells += w;
                end.byte += g.len();
                end.column += columns;
                if cells > width / 2
                    && (g.trim().is_empty() || (g.len() == 1 && boundary(g.as_bytes()[0])))
                {
                    split = Some(end);
                }
            }
            if end.byte == raw.len() {
                break;
            }
            if let Some(boundary) = split
                && !raw[..boundary.byte].trim().is_empty()
            {
                end = boundary;
            }
        }
        // The continuation margin is never part of the selected text.
        if cuts.is_empty() {
            let cap = width / 4;
            indent = raw
                .bytes()
                .take(cap)
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .map(|b| if b == b'\t' { 4 } else { 1 })
                .sum::<usize>()
                .min(cap);
            width -= indent;
        }
        start.byte += end.byte;
        start.column += end.column;
        cuts.push(start);
        raw = &raw[end.byte..];
    }
    Breaks { cuts, indent }
}

pub struct Piece {
    pub indent: usize,
    pub bytes: Range<usize>,
    pub start: usize,
    pub end: usize,
}
impl Piece {
    pub fn target(&self, x: usize) -> usize {
        self.start
            .saturating_add(x.saturating_sub(self.indent))
            .min(self.end - 1)
    }

    pub fn local(&self, range: Range<usize>) -> Option<Range<usize>> {
        if range.start >= self.end
            || range.end < self.start
            || (range.end == self.start && range.start < range.end)
        {
            return None;
        }
        let end = if range.end > self.end || range.end == usize::MAX {
            usize::MAX
        } else {
            range.end - self.start
        };
        Some(range.start.saturating_sub(self.start)..end)
    }
}
impl Flow {
    #[cfg(test)]
    pub fn new(t: &Text, widths: [usize; 2]) -> Self {
        Self::layout(t, widths, vec![])
    }

    // A zero first width disables wrapping. A nonzero second width
    // selects the split rows even when wrapping is off.
    fn layout(t: &Text, widths: [usize; 2], hidden: Vec<Range<usize>>) -> Self {
        let mut flow = Self {
            hidden,
            ..Self::default()
        };
        let split = widths[1] != 0;
        let wrap = widths[0] != 0 && widths.iter().any(|&w| w != 0 && w < t.max_width);
        if !wrap && flow.hidden.is_empty() {
            return flow;
        }
        let rows = if split { &t.split } else { &t.unified };
        flow.starts.reserve(rows.len() + 1);
        flow.starts.push(0);
        let mut total = 0;
        let mut gaps = flow.hidden.iter().peekable();
        for (i, row) in rows.iter().enumerate() {
            // Identical starts map a hidden interval to one visual row.
            if let Some(gap) = gaps.peek()
                && gap.contains(&i)
            {
                if i + 1 == gap.end {
                    total += 1;
                    gaps.next();
                }
                flow.starts.push(total);
                continue;
            }
            if !wrap {
                total += 1;
                flow.starts.push(total);
                continue;
            }
            let mut height = 1;
            for (s, n) in [row.a, row.b].into_iter().enumerate() {
                let Some(n) = n else { continue };
                if !split && s == 0 && row.b.is_some() {
                    continue;
                }
                let line = breaks(
                    &t.lines[s][n].raw,
                    if split { widths[s] } else { widths[0] },
                );
                if !line.cuts.is_empty() {
                    height = height.max(line.cuts.len() + 1);
                    flow.lines[s].insert(i, line);
                }
            }
            total += height;
            flow.starts.push(total);
        }
        flow
    }
    pub fn hidden(&self, row: usize) -> Option<&Range<usize>> {
        let n = self.hidden.partition_point(|r| r.end <= row);
        self.hidden.get(n).filter(|r| r.contains(&row))
    }
    pub fn start(&self, row: usize) -> usize {
        self.starts.get(row).copied().unwrap_or(row)
    }
    pub fn row(&self, visual: usize) -> usize {
        if self.starts.is_empty() {
            return visual;
        }
        self.starts
            .partition_point(|&s| s <= visual)
            .saturating_sub(1)
    }
    fn line(&self, row: usize, side: usize) -> &Breaks {
        static PLAIN: Breaks = Breaks {
            cuts: Vec::new(),
            indent: 0,
        };
        self.lines[side].get(&row).unwrap_or(&PLAIN)
    }
    pub fn visual(&self, row: usize, side: usize, column: usize) -> usize {
        self.start(row)
            + self
                .line(row, side)
                .cuts
                .partition_point(|c| c.column <= column)
    }
    pub fn pieces(&self, row: usize, side: usize) -> usize {
        self.line(row, side).cuts.len() + 1
    }
    pub fn piece(&self, row: usize, side: usize, part: usize, len: usize) -> Piece {
        let line = self.line(row, side);
        let cuts = &line.cuts;
        let first = if part == 0 {
            Cut::default()
        } else {
            cuts[part - 1]
        };
        let last = cuts.get(part).copied().unwrap_or(Cut {
            byte: len,
            column: usize::MAX,
        });
        Piece {
            indent: if part == 0 { 0 } else { line.indent },
            bytes: first.byte..last.byte,
            start: first.column,
            end: last.column,
        }
    }
    pub fn anchor(&self, scroll: Vec2) -> Anchor {
        let visual = (scroll.y / HEIGHT) as usize;
        let row = self.row(visual);
        let part = visual - self.start(row);
        let side = usize::from(self.pieces(row, 1) > part);
        let column = if part == 0 {
            0
        } else {
            self.line(row, side).cuts[part - 1].column
        };
        Anchor {
            row,
            placement: Placement::Scroll,
            column,
            side,
            offset: scroll - vec2(0., visual as f32 * HEIGHT),
        }
    }
    pub fn resolve(&self, anchor: Anchor) -> Vec2 {
        let mut point = anchor.offset;
        point.y += self.visual(anchor.row, anchor.side, anchor.column) as f32 * HEIGHT;
        point
    }

    // A step within this file can leave the viewport exactly where it
    // is. Otherwise show context above the target, making room for the
    // whole change when it fits. Measure wrapped and folded rows here.
    pub fn position(
        &self,
        anchor: Anchor,
        change: &Range<usize>,
        previous: f32,
        height: f32,
    ) -> Vec2 {
        let mut target = self.resolve(anchor);
        if let Placement::Through(row) = anchor.placement {
            let end = self.start(row + 1) as f32 * HEIGHT;
            target.y = target.y.max(end - height);
            return target;
        }
        // Preserve the call site's screen position unless a resize
        // would put it below the new viewport.
        if anchor.placement == Placement::Scroll
            || anchor.placement == Placement::Restore && HEIGHT - anchor.offset.y <= height
        {
            return target;
        }
        if anchor.placement == Placement::Restore {
            target.y -= anchor.offset.y;
        }
        let end = if change.contains(&anchor.row) {
            self.start(change.end) as f32 * HEIGHT
        } else {
            target.y + HEIGHT
        };
        if anchor.placement == Placement::Step && target.y >= previous && end <= previous + height {
            target.y = previous;
        } else {
            let room = height - (end - target.y);
            let above = (height / 3.).min(if room < 0. { 2. * HEIGHT } else { room });
            target.y = (target.y - (above / HEIGHT).floor() * HEIGHT).max(0.);
        }
        target
    }

    // Keep a point inside the viewport at the same screen coordinate, even
    // when the rows above it wrap differently in the next revision.
    pub fn caret_anchor(
        &self,
        scroll: Vec2,
        height: f32,
        row: usize,
        side: usize,
        column: usize,
    ) -> Option<Anchor> {
        let anchor = self.pin(scroll, row, side, column);
        (anchor.offset.y <= 0. && HEIGHT - anchor.offset.y <= height).then_some(anchor)
    }

    // The same without requiring the point to be visible.
    pub fn pin(&self, scroll: Vec2, row: usize, side: usize, column: usize) -> Anchor {
        let y = self.visual(row, side, column) as f32 * HEIGHT;
        Anchor {
            row,
            side,
            column,
            offset: scroll - vec2(0., y),
            placement: Placement::Scroll,
        }
    }

    pub fn center_anchor(
        &self,
        scroll: Vec2,
        height: f32,
        rows: &[crate::document::Row],
    ) -> Anchor {
        let last = (self.start(rows.len()) - 1) as f32 * HEIGHT;
        let y = (scroll.y + height * 0.5).clamp(0., last);
        let mut point = self.anchor(vec2(scroll.x, y));
        point.offset.y += scroll.y - y;
        let row = rows[point.row];
        if row.line(point.side).is_none() {
            point.side = 1 - point.side;
        }
        point
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::Selection;
    use eframe::egui::{Key, Modifiers};

    #[test]
    fn folding_keeps_logical_rows_and_reveals_individual_gaps() {
        let source: String = (0..60).map(|i| format!("long content {i:02}\n")).collect();
        let other = source
            .replace("content 10", "edit 10")
            .replace("content 40", "edit 40");
        let text = Arc::new(Text::new(&source, &other, "txt"));
        let mut cache = Cache::default();
        for widths in [[0, 0], [0, 1], [6, 0], [5, 6]] {
            let flow = cache.get(&text, widths, true);
            let rows = if widths[1] == 0 {
                &text.unified
            } else {
                &text.split
            };
            assert_eq!(flow.hidden.len(), 3);
            for (i, row) in rows.iter().enumerate() {
                let j = flow.row(flow.start(i));
                if let Some(gap) = flow.hidden(i) {
                    assert!(!row.changed);
                    assert_eq!(j, gap.end - 1);
                } else {
                    assert_eq!(j, i);
                }
            }
            let shown = cache.reveal(&text, 22);
            assert!(shown.hidden(22).is_none());
            assert!(shown.hidden(0).is_some());
            assert!(shown.hidden(rows.len() - 1).is_some());
            assert!(shown.start(rows.len()) > flow.start(rows.len()));
        }
        let same = Text::new(&source, &source, "txt");
        assert!(gaps(&same.split).is_empty());
    }

    #[test]
    fn whitespace_tabs_and_graphemes_round_trip() {
        for (raw, width, expected) in [
            ("    abcdefghij", 8, vec!["    abcd", "efghij"]),
            ("hello there", 7, vec!["hello ", "there"]),
            ("x verylong", 7, vec!["x veryl", "ong"]),
            ("[1234,5678]", 8, vec!["[1234,", "5678]"]),
            ("\t東京a", 6, vec!["\t東", "京a"]),
            ("abce\u{301}👩‍💻ab", 4, vec!["abce\u{301}", "👩‍💻ab"]),
            ("", 5, vec![""]),
        ] {
            let cuts = breaks(raw, width).cuts;
            let mut rest = raw;
            let mut out = vec![];
            for cut in cuts {
                assert_eq!(crate::selection::columns(&raw[..cut.byte]), cut.column);
                out.push(&raw[raw.len() - rest.len()..cut.byte]);
                rest = &raw[cut.byte..];
            }
            out.push(rest);
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn continuation_indent_moves_the_caret_without_adding_spaces() {
        let t = Text::single("    abcdefghijkl\nother", "txt", 1);
        let flow = Flow::new(&t, [8, 0]);
        let mut sel = Selection::caret(0, None, (0, 5));
        let mut goal = None;
        sel.move_key(&t, Key::ArrowDown, Modifiers::SHIFT, (5, &flow), &mut goal);
        assert_eq!(sel.head, (0, 11));
        assert_eq!(sel.text(&t), "bcdefg");
        sel.move_key(&t, Key::ArrowUp, Modifiers::SHIFT, (5, &flow), &mut goal);
        assert_eq!(sel.head, (0, 5));
    }

    #[test]
    fn split_uses_taller_side_and_keeps_source_selection() {
        let t = Text::new("abcdefghijklm\nend", "123456789\nend", "txt");
        let flow = Flow::new(&t, [5, 8]);
        assert_eq!((flow.pieces(0, 0), flow.pieces(0, 1)), (3, 2));
        assert_eq!((flow.start(1), flow.start(2)), (3, 4));
        let mut caret = Selection::caret(0, Some(1), (0, 0));
        let mut goal = None;
        for pos in [(0, 8), (1, 0)] {
            caret.move_key(&t, Key::ArrowDown, Modifiers::SHIFT, (5, &flow), &mut goal);
            assert_eq!(caret.head, pos);
        }
        assert_eq!(caret.text(&t), "123456789\n");
        let mut left = Selection::caret(0, Some(0), (0, 2));
        left.move_key(&t, Key::PageDown, Modifiers::SHIFT, (2, &flow), &mut None);
        assert_eq!(left.text(&t), "cdefghijkl");
    }

    #[test]
    fn page_up_carries_unused_visual_rows_and_keeps_the_anchor() {
        let previous = Text::single("zero\nabcdefghijk", "txt", 1);
        let flow = Flow::new(&previous, [4, 0]);
        let next = Text::single("one\ntwo", "txt", 1);
        let next_flow = Flow::new(&next, [4, 0]);
        for (height, col, expected) in [(2, 9, "jk"), (3, 5, "fghijk")] {
            let mut cursor = Selection::caret(1, None, (1, 1));
            let movement = cursor
                .move_key(
                    &next,
                    Key::PageUp,
                    Modifiers::SHIFT,
                    (height, &next_flow),
                    &mut None,
                )
                .unwrap();
            assert!(cursor.enter(&previous, &flow, movement).is_none());
            assert_eq!((cursor.head_page, cursor.head), (0, (1, col)));
            assert_eq!((cursor.anchor_page, cursor.anchor), (1, (1, 1)));
            assert_eq!(cursor.text(&previous), expected);
        }
    }

    #[test]
    fn scroll_restores_source_position_after_reflow() {
        let t = Text::single("zero\n0123456789abcdef\nlast", "txt", 1);
        let a = Flow::new(&t, [4, 0]);
        let b = Flow::new(&t, [8, 0]);
        let anchor = a.anchor(vec2(0., 3. * HEIGHT + 0.25));
        assert_eq!(anchor.row, 1);
        assert_eq!(a.resolve(anchor).y, 3. * HEIGHT + 0.25);
        assert_eq!(b.resolve(anchor).y, 2. * HEIGHT + 0.25);
        assert_eq!(Flow::default().resolve(anchor).y, HEIGHT + 0.25);
        let mid = a.piece(1, 1, 1, 16);
        assert_eq!(mid.local(0..4), None);
        assert_eq!(mid.local(4..4), Some(0..0));
        assert_eq!(mid.local(6..10), Some(2..usize::MAX));
        assert_eq!(mid.local(8..9), None);
    }
}
