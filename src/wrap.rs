// The document, selection and find index always use logical rows and expanded
// character columns. Only the viewport needs to know where a line folds.
use crate::{
    document::{Row, Text},
    selection::{columns, indentation},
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
    // The row ends a change that is reached from below.
    pub above: bool,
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
        self.above = false;
    }

    pub fn step(&mut self) {
        self.placement = Placement::Step;
    }

    pub fn same_way(&mut self, other: Self) {
        self.placement = other.placement;
    }

    // Stay here unless this later row would be below the window.
    pub fn reach(&mut self, row: usize) {
        self.placement = Placement::Through(row);
        self.above = false;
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

pub struct Fold {
    pub rows: Range<usize>,
    // Rows above the end of the fold that the next change is nested in,
    // outermost first.
    pub around: Vec<usize>,
}

#[derive(Default)]
pub struct Flow {
    // One sentinel beyond the final row. An empty table is the identity.
    starts: Vec<usize>,
    lines: [HashMap<usize, Breaks>; 2],
    folds: Vec<Fold>,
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
pub struct Cache {
    pages: [Entry; 3],
    // Lines of the newer version whose folds stay open. They outlive a layout
    // and follow the text when it changes. Paged files have no folds.
    open: Vec<Range<usize>>,
}
impl Cache {
    pub fn get(&mut self, text: &Arc<Text>, widths: [usize; 2], collapsed: bool) -> Arc<Flow> {
        let slot = &mut self.pages[text.page % 3];
        let key = Arc::downgrade(text);
        if !key.ptr_eq(&slot.text) || slot.widths != widths || slot.collapsed != collapsed {
            let folds = if collapsed {
                folds(text, widths[1] != 0, &self.open)
            } else {
                vec![]
            };
            *slot = Entry {
                text: key,
                widths,
                collapsed,
                flow: Arc::new(Flow::layout(text, widths, folds)),
            };
        }
        slot.flow.clone()
    }

    // The layout this text was last drawn with.
    pub fn shown(&self, text: &Arc<Text>) -> Option<&Flow> {
        let slot = &self.pages[text.page % 3];
        Arc::downgrade(text)
            .ptr_eq(&slot.text)
            .then_some(&*slot.flow)
    }

    pub fn reveal(&mut self, text: &Arc<Text>, row: usize) -> Arc<Flow> {
        let slot = &mut self.pages[text.page % 3];
        let (widths, collapsed) = (slot.widths, slot.collapsed);
        if let Some(fold) = slot.flow.hidden(row) {
            let rows = rows(text, widths[1] != 0);
            self.open.extend(lines(&rows[fold.rows.clone()]));
            slot.text = Weak::new();
        }
        self.get(text, widths, collapsed)
    }

    // Keep the same passages open in a new version of the text.
    pub fn follow(&mut self, line: impl Fn(usize) -> Option<usize>) {
        self.open = std::mem::take(&mut self.open)
            .into_iter()
            .filter_map(|open| Some(line(open.start)?..line(open.end - 1)? + 1))
            .collect();
    }
}

pub fn rows(text: &Text, split: bool) -> &[Row] {
    if split { &text.split } else { &text.unified }
}

// The lines of the newer version in these rows.
fn lines(rows: &[Row]) -> Option<Range<usize>> {
    let first = rows.iter().find_map(|r| r.b)?;
    let last = rows.iter().rev().find_map(|r| r.b)?;
    Some(first..last + 1)
}

// Keep three lines on each side of an edit. A file with no text edits
// (e.g. a chmod or a pure rename) stays entirely readable.
fn folds(text: &Text, split: bool, open: &[Range<usize>]) -> Vec<Fold> {
    let rows = rows(text, split);
    let mut folds: Vec<Fold> = vec![];
    let mut nesting = Nesting::default();
    let mut start = 0;
    for run in rows.chunk_by(|a, b| a.changed == b.changed) {
        let end = start + run.len();
        if run[0].changed {
            if let Some(fold) = folds.last_mut().filter(|f| f.rows.end + 3 == start) {
                fold.around = run
                    .iter()
                    .filter_map(|r| Some(&text.lines[r.side()][r.line(r.side())?].raw))
                    .find(|raw| !raw.trim().is_empty())
                    .map(|raw| nesting.around(raw).collect())
                    .unwrap_or_default();
                fold.around.retain(|&row| row < fold.rows.end);
            }
        } else if run.len() < rows.len() {
            let first = if start == 0 { 0 } else { start + 3 };
            let last = if end == rows.len() {
                end
            } else {
                end.saturating_sub(3)
            };
            let opened = || {
                lines(&rows[first..last])
                    .is_some_and(|l| open.iter().any(|o| o.start < l.end && l.start < o.end))
            };
            if last >= first + 6 && !opened() {
                folds.push(Fold {
                    rows: first..last,
                    around: vec![],
                });
            }
        }
        for (i, row) in run.iter().enumerate() {
            if let Some(n) = row.b {
                nesting.pass(start + i, &text.lines[1][n].raw);
            }
        }
        start = end;
    }
    folds
}

// Which lines enclose the current one, judging by indentation alone. This
// needs no parser and works in every language that is laid out.
#[derive(Default)]
struct Nesting(Vec<(usize, usize)>);
impl Nesting {
    // How far a line is indented, and the indentation that the line around it
    // stays below. A closing bracket can end a line indented like itself.
    fn limit(raw: &str) -> (usize, usize) {
        let indent = indentation(raw);
        let closes = raw.trim_ascii_start().starts_with([')', ']', '}']);
        (indent, indent + usize::from(closes))
    }

    fn around(&self, raw: &str) -> impl Iterator<Item = usize> {
        let (_, limit) = Self::limit(raw);
        self.0
            .iter()
            .take_while(move |(indent, _)| *indent < limit)
            .map(|&(_, row)| row)
    }

    fn pass(&mut self, row: usize, raw: &str) {
        let text = raw.trim_ascii();
        // Comments and preprocessor lines often ignore the indentation. A
        // style sheet can open a block with an id.
        if text.is_empty()
            || text.starts_with("//")
            || text.starts_with('#') && !text.ends_with('{')
        {
            return;
        }
        let (indent, limit) = Self::limit(raw);
        // A bracket or the bounds of a Rust item belong to the line above.
        let names = limit == indent && text != "where" && text.bytes().any(word);
        let limit = if names { indent } else { indent + 1 };
        while self.0.last().is_some_and(|(i, _)| *i >= limit) {
            self.0.pop();
        }
        if names {
            self.0.push((indent, row));
        }
    }
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Seam {
    // Between words, or after a bracket or a comma.
    Gap,
    // Inside a chain of names or a path.
    Joint,
}

// Where a line may continue on the next row. A row never starts with
// punctuation that belongs to the end of the row above.
fn seam(line: &[u8], at: usize) -> Option<Seam> {
    let (before, after, next) = (line[at - 1], *line.get(at)?, line.get(at + 1));
    match (before, after) {
        (b' ' | b'\t', _) => Some(Seam::Gap),
        (b',' | b';', _) if !b",;)]}".contains(&after) => Some(Seam::Gap),
        (b')' | b']' | b'}', _) if word(after) => Some(Seam::Gap),
        (b'/', _) if word(after) => Some(Seam::Joint),
        (_, b'.') if before != b'.' && next.is_some_and(|&b| word(b) && !b.is_ascii_digit()) => {
            Some(Seam::Joint)
        }
        (_, b':') if before != b':' && next == Some(&b':') => Some(Seam::Joint),
        _ => None,
    }
}

// The bytes that fit on a row and in its first half, if the line needs more.
// The common ASCII path needs no shaping of off-screen text.
fn fit(raw: &str, width: usize) -> Option<(usize, usize)> {
    let prefix = &raw.as_bytes()[..raw.len().min(width + 1)];
    if prefix.is_ascii() && !prefix.contains(&b'\t') {
        return (raw.len() > width).then_some((width, width / 2));
    }
    let (mut cells, mut half) = (0, 0);
    for (at, g) in raw.grapheme_indices(true) {
        if cells <= width / 2 {
            half = at;
        }
        cells += if g == "\t" { 4 } else { g.width() };
        if cells > width && at > 0 {
            return Some((at, half));
        }
    }
    None
}

// Fill at least half a row, if a seam allows it. Otherwise end it early for
// a word that fits on the next row. Cut only a word that is longer. The last
// word ends at `last`, and only punctuation follows it. The space after a
// full row stays there.
fn cut(raw: &str, (full, half): (usize, usize), last: usize, next: usize) -> usize {
    let line = raw.as_bytes();
    let first = 1 + line[..full].iter().position(|&b| word(b)).unwrap_or(full);
    let end = last.min(full + 1 + usize::from(line[full] == b' '));
    let find = |kind| {
        (first.max(half)..end)
            .rev()
            .find(|&at| seam(line, at) == Some(kind))
    };
    find(Seam::Gap)
        .or_else(|| find(Seam::Joint))
        .or_else(|| {
            let at = (first..end).rev().find(|&at| seam(line, at).is_some())?;
            let end = (at + 1..=raw.len())
                .take(4 * next)
                .find(|&end| end == raw.len() || end < last && seam(line, end).is_some())?;
            fit(&raw[at..end], next).is_none().then_some(at)
        })
        .unwrap_or(full)
}

fn breaks(mut raw: &str, mut width: usize) -> Breaks {
    let mut indent = 0;
    let mut cuts = Vec::new();
    let mut start = Cut::default();
    let mut last = 0;
    while raw.len().saturating_mul(4) > width
        && let Some(room) = fit(raw, width)
    {
        // The continuation margin is never part of the selected text.
        if cuts.is_empty() {
            indent = indentation(raw).min(width / 4);
            width -= indent;
            last = raw
                .trim_end_matches(|c| " \t()[]{}<>=,;\"'`".contains(c))
                .len();
        }
        let end = cut(raw, room, last.saturating_sub(start.byte), width);
        start.byte += end;
        start.column += columns(&raw[..end]);
        cuts.push(start);
        raw = &raw[end..];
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
    fn layout(t: &Text, widths: [usize; 2], folds: Vec<Fold>) -> Self {
        let mut flow = Self {
            folds,
            ..Self::default()
        };
        let split = widths[1] != 0;
        let wrap = widths[0] != 0 && widths.iter().any(|&w| w != 0 && w < t.max_width);
        if !wrap && flow.folds.is_empty() {
            return flow;
        }
        let rows = rows(t, split);
        flow.starts.reserve(rows.len() + 1);
        flow.starts.push(0);
        let mut total = 0;
        let mut folds = flow.folds.iter().map(|f| &f.rows).peekable();
        for (i, row) in rows.iter().enumerate() {
            // Identical starts map a hidden interval to one visual row.
            if let Some(fold) = folds.peek()
                && fold.contains(&i)
            {
                if i + 1 == fold.end {
                    total += 1;
                    folds.next();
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
    pub fn hidden(&self, row: usize) -> Option<&Fold> {
        let n = self.folds.partition_point(|f| f.rows.end <= row);
        self.folds.get(n).filter(|f| f.rows.contains(&row))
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
            above: false,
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
            above: false,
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
        for widths in [[0, 0], [0, 1], [6, 0], [5, 6]] {
            let mut cache = Cache::default();
            let flow = cache.get(&text, widths, true);
            let rows = if widths[1] == 0 {
                &text.unified
            } else {
                &text.split
            };
            assert_eq!(flow.folds.len(), 3);
            for (i, row) in rows.iter().enumerate() {
                let j = flow.row(flow.start(i));
                if let Some(fold) = flow.hidden(i) {
                    assert!(!row.changed);
                    assert_eq!(j, fold.rows.end - 1);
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
        assert!(folds(&same, true, &[]).is_empty());
    }

    #[test]
    fn revealed_lines_stay_open_when_the_layout_or_the_text_changes() {
        let source: String = (0..60).map(|i| format!("line {i:02}\n")).collect();
        let other = source.replace("line 10", "edit").replace("line 40", "edit");
        let mut cache = Cache::default();
        let open = |cache: &mut Cache, text: &Arc<Text>, widths| {
            let flow = cache.get(text, widths, true);
            flow.folds.iter().map(|f| f.rows.start).collect::<Vec<_>>()
        };
        let text = Arc::new(Text::new(&source, &other, "txt"));
        assert_eq!(open(&mut cache, &text, [0, 1]), [0, 14, 44]);
        cache.reveal(&text, 20);
        assert_eq!(open(&mut cache, &text, [0, 1]), [0, 44]);
        assert_eq!(open(&mut cache, &text, [4, 4]), [0, 44]);
        assert_eq!(open(&mut cache, &text, [0, 0]), [0, 46]);
        // Two lines above it, and an edit that divides it.
        let longer = format!("new\nnew\n{}", other.replace("line 25", "edit"));
        let text = Arc::new(Text::new(&source, &longer, "txt"));
        cache.follow(|line| Some(line + 2));
        assert_eq!(open(&mut cache, &text, [0, 1]), [46]);
    }

    #[test]
    fn a_fold_names_the_blocks_around_the_next_change() {
        let filler = "        filler();\n".repeat(12);
        for (before, after, expected) in [
            (
                "impl A {\n    fn a(\n        x: X,\n    ) -> Y {\n",
                "",
                &["impl A {", "    fn a("][..],
            ),
            (
                "impl A {\n    fn a() {\n        b();\n    }\n    fn c() {\n",
                "",
                &["impl A {", "    fn c() {"],
            ),
            (
                "void a()\n{\n    if (b) {\n        c();\n    } else {\n",
                "",
                &["void a()", "    if (b) {"],
            ),
            (
                "fn a() {\n    if b {\n#ifdef C\n// note\n",
                "",
                &["fn a() {", "    if b {"],
            ),
            (
                "fn a<T>()\nwhere\n    T: B,\n{\n    if b {\n",
                "",
                &["fn a<T>()", "    if b {"],
            ),
            (".a {\n    b\n}\n#c {\n", "", &["#c {"]),
            // What the fold leaves in sight needs no name.
            (
                "impl A {\n    fn a() {\n",
                "    }\n    fn b() {\n",
                &["impl A {"],
            ),
        ] {
            let text = |edit| format!("{before}{filler}{after}{edit}");
            let text = Text::new(&text("        old();\n"), &text("        new();\n"), "rs");
            for split in [false, true] {
                let folds = folds(&text, split, &[]);
                let names = folds[0]
                    .around
                    .iter()
                    .map(|&row| text.lines[1][row].raw.as_str());
                assert_eq!(names.collect::<Vec<_>>(), expected);
            }
        }
    }

    #[test]
    fn whitespace_tabs_and_graphemes_round_trip() {
        for (raw, width, expected) in [
            ("    abcdefghij", 8, vec!["    abcd", "efghij"]),
            ("hello there", 7, vec!["hello ", "there"]),
            ("ab cd ef", 5, vec!["ab cd ", "ef"]),
            ("x verylong", 7, vec!["x veryl", "ong"]),
            ("[1234,5678]", 8, vec!["[1234,", "5678]"]),
            (
                "let a = FileTranslation;",
                20,
                vec!["let a = ", "FileTranslation;"],
            ),
            ("a.filter(candidate);", 19, vec!["a", ".filter(candidate);"]),
            (
                "let bytes = b.to_vec();",
                22,
                vec!["let bytes = ", "b.to_vec();"],
            ),
            ("one.two::three()", 12, vec!["one.two", "::three()"]),
            (
                "fn long(a: A, b: B) {",
                20,
                vec!["fn long(a: A, b: ", "B) {"],
            ),
            ("// aaaaaaaa", 7, vec!["// aaaa", "aaaa"]),
            ("\t東京a", 6, vec!["\t東", "京a"]),
            ("a.b東京東京", 7, vec!["a.b東京", "東京"]),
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
