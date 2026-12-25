//! Follow the text being read across live reloads. A display row is not a
//! file coordinate: the same lines occupy different rows in split and
//! unified diffs, and wrapping can change their distances on screen.
use crate::{
    document::{Jump, Line, Mode, Row, Text},
    selection::{Selection, SelectionKind, columns},
    view::View,
};
use anyhow::Result;
use imara_diff::Hunk;
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

#[derive(Clone)]
pub struct Reading {
    pub(crate) text: Arc<Text>,
    pub(crate) point: crate::wrap::Anchor,
    line: usize,
}

pub struct Remap {
    original: Reading,
    edits: [Vec<Hunk>; 2],
    moved: Option<(usize, Hunk)>,
}

// Navigation can outlive the displayed file. Keep a check on the few
// lines around an editable caret, never the text or the document itself.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Caret {
    #[default]
    None,
    ReadOnly,
    Range {
        extent: isize,
        content: u64,
        search: bool,
    },
    Edit(u64),
}

impl View {
    pub fn visible_caret(&self, t: &Text) -> Caret {
        self.selection
            .filter(|s| {
                s.kind != SelectionKind::Dragging
                    && s.whole.is_none()
                    && s.head_page == self.reading_page
                    && s.head == (self.reading.row, self.reading.column)
            })
            .map_or(Caret::None, |s| Self::caret(t, s))
    }

    fn caret(t: &Text, s: Selection) -> Caret {
        let mut hash = DefaultHasher::new();
        if s.single_line() && s.head_page == t.page {
            s.text(t).hash(&mut hash);
            return Caret::Range {
                extent: s.anchor.1 as isize - s.head.1 as isize,
                content: hash.finish(),
                search: s.kind == SelectionKind::Search,
            };
        }
        let point = Selection::caret(s.head_page, s.pane, s.head);
        if s.kind == SelectionKind::Active
            && let Some(lines) = point.edit_target(t)
        {
            for line in lines {
                line.hash(&mut hash);
            }
            Caret::Edit(hash.finish())
        } else {
            Caret::ReadOnly
        }
    }

    pub fn check_caret(&mut self, t: &Text, expected: Caret) {
        // Reading positions can follow the text into an editable file
        // without granting permission to type there.
        if expected == Caret::ReadOnly {
            self.release_cursor();
        } else {
            // A restored range is for reading and copying. Returning to
            // an identifier shouldn't let a stray key replace it.
            if let Caret::Range { extent, search, .. } = expected
                && let Some(s) = &mut self.selection
            {
                s.anchor.1 = s.head.1.saturating_add_signed(extent);
                s.kind = if search {
                    SelectionKind::Search
                } else {
                    SelectionKind::Reading
                };
            }
            self.selection = self.selection.filter(|s| Self::caret(t, *s) == expected);
        }
    }

    pub fn capture_reading(&self, text: &Arc<Text>) -> Option<Reading> {
        let text = self
            .paging
            .neighbors
            .iter()
            .flatten()
            .find(|t| t.page == self.reading_page)
            .unwrap_or(text);
        let row = *self.rows(text).get(self.reading.row)?;
        let side = self.reading.side;
        Some(Reading {
            text: text.clone(),
            point: self.reading,
            line: row.line(side)?,
        })
    }

    pub fn reading_position(&self, t: &Arc<Text>) -> Option<(usize, usize, usize)> {
        Some(self.capture_reading(t)?.position())
    }

    pub fn comparison_jump(&self, text: &Arc<Text>) -> Option<Jump> {
        if text.book.is_some()
            || !text.file_info.source_lines()
            || self.options.format == crate::format::Format::JsonFormatted
        {
            return None;
        }
        let reading = self.capture_reading(text)?;
        let (side, line, column) = reading.position();
        Some(Jump::Related {
            side,
            line,
            column,
            context: reading.context()?,
        })
    }

    // Keep the visible caret, or the center of the viewport when reading.
    // The paired rows map lines across insertions in the other revision.
    pub fn version_jump(&self, text: &Arc<Text>, mode: Mode) -> Option<Jump> {
        let Reading { text, point, line } = self.capture_reading(text)?;
        let side = match mode {
            Mode::Previous => 0,
            Mode::Current => 1,
            Mode::Compare => point.side,
        };
        let (line, column) = if side != point.side
            && let Some(i) = text
                .split
                .iter()
                .position(|r| r.line(point.side) == Some(line))
        {
            // A removal has no exact counterpart. Use the first surviving
            // line after it, or the end of the other side at EOF.
            let paired = |r: &Row| r.line(side);
            let n = text.split[i..]
                .iter()
                .find_map(paired)
                .or_else(|| text.split[..i].iter().rev().find_map(paired))?;
            text.source_position(side, n, point.column)
        } else {
            text.source_position(point.side, line, point.column)
        };
        Some(Jump::Restore {
            context: None,
            side,
            line,
            column,
            caret: if side == point.side {
                self.visible_caret(&text)
            } else {
                Caret::None
            },
        })
    }

    // Keep source lines rather than layout rows. Folds, Split and wrap
    // can all change while the reader is still on the same update.
    pub fn track_updates(&mut self, after: &Text, map: &Remap) {
        let old = &map.original.text;
        if old.version.is_some() && after.version != old.version {
            self.mark_updates(&old.lines[1], &after.lines[1], &map.edits[1]);
        }
    }

    // A retry can see a write before the watcher. Track those lines
    // without building and laying out a second comparison. Returns what the
    // write changed and how many lines there are now.
    pub fn track_concurrent(&mut self, before: &Text, fresh: &str) -> (Vec<Hunk>, usize) {
        let old = &before.lines[1];
        let mut disk = Text::default();
        crate::document::set_lines(&mut disk.lines[1], fresh);
        disk.allow_input(Mode::Current); // include the same final insertion row
        let lines = &disk.lines[1];
        let edits = edits(old, lines);
        self.mark_updates(old, lines, &edits);
        self.follow_folds(&edits, lines.len());
        (edits, lines.len())
    }

    fn mark_updates(&mut self, old: &[Line], after: &[Line], edits: &[Hunk]) {
        let Some(last) = after.len().checked_sub(1) else {
            self.updates.clear();
            return;
        };
        if !self.updates.is_empty() {
            self.updates = self
                .updates
                .iter()
                .filter_map(|(&n, &col)| Remap::mapped(edits, n, last + 1).map(|(i, _)| (i, col)))
                .collect();
        }
        let mut mark = |source: Option<usize>, at: usize| {
            let column = source.map_or(0, |i| {
                let b = &after[at].raw;
                let prefix = old[i]
                    .raw
                    .bytes()
                    .zip(b.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                columns(&b[..b.floor_char_boundary(prefix)])
            });
            self.updates.insert(at.min(last), column);
        };
        if edits.is_empty() {
            // Position tracking ignores indentation and line endings.
            if let Some(i) = old
                .iter()
                .zip(after)
                .position(|(a, b)| a.raw != b.raw || a.ending != b.ending)
            {
                mark(Some(i), i);
            }
        } else {
            for edit in edits {
                let both = !edit.before.is_empty() && !edit.after.is_empty();
                mark(
                    both.then_some(edit.before.start as usize),
                    edit.after.start as usize,
                );
            }
        }
    }

    fn follow_folds(&mut self, edits: &[Hunk], len: usize) {
        self.layouts
            .follow(|line| Some(Remap::mapped(edits, line, len)?.0));
    }

    pub fn track(&mut self, after: &Text, map: &Remap) {
        let before = &map.original.text;
        let old = self.rows(before);
        let new = self.rows(after);
        let locate = |row: usize, side: usize, column: usize| {
            let from = old.get(row)?.line(side)?;
            let (to, deleted) = map.line(side, from, after.lines[side].len())?;
            let row = new.iter().position(|&r| r.line(side) == Some(to))?;
            let a = &before.lines[side][from].raw;
            let b = &after.lines[side][to].raw;
            Some((
                row,
                if deleted {
                    0
                } else {
                    remap_column(a, b, column)
                },
                deleted,
            ))
        };
        // Honor scrolling during the load while we're still on the same page.
        let mut point = if self.reading_page == before.page {
            self.reading
        } else {
            map.original.point
        };
        if let Some((row, col, deleted)) = locate(point.row, point.side, point.column) {
            let last = [point.row + 1, row + 1] == [old.len(), new.len()];
            // Where the added lines start.
            let above = old[..point.row]
                .iter()
                .rposition(|r| r.line(point.side).is_some());
            let added = match above {
                Some(above) => locate(above, point.side, 0)
                    .filter(|&(_, _, deleted)| !deleted)
                    .map(|(above, ..)| above + 1),
                None => Some(0),
            };
            let caret = self.focus == Some(point.row);
            point.row = row;
            point.column = col;
            self.anchor = point;
            self.offset = None;
            // Lines added at the end leave what was there in place. A caret
            // stays behind them, and they scroll once the window is full.
            if last
                && before.page == after.page
                && let Some(added) = added.filter(|&added| added < row)
            {
                self.anchor.row = added;
                if caret {
                    self.anchor.reach(row);
                }
            } else if deleted {
                // The end of the file can now be further up.
                self.anchor.restore();
            }
        } else {
            self.anchor.row = self.anchor.row.min(new.len().saturating_sub(1));
            self.anchor.restore();
        }
        self.follow_folds(&map.edits[1], after.lines[1].len());
        let selection = self.selection.and_then(|mut s| {
            if s.head_page != before.page || s.anchor_page != before.page {
                // Select All refers to the source, independent of the page.
                s.whole?;
                s.anchor = (self.anchor.row, 0);
                s.head = s.anchor;
                s.anchor_page = after.page;
                s.head_page = after.page;
                return Some(s);
            }
            let endpoint = |(row, col)| {
                let r: &Row = old.get(row)?;
                let (row, col, deleted) = locate(row, s.pane.unwrap_or(r.side()), col)?;
                (!deleted || (s.empty() && !after.editable) || s.whole.is_some())
                    .then_some((row, col))
            };
            let (head, anchor) = (endpoint(s.head)?, endpoint(s.anchor)?);
            if head != anchor && head.cmp(&anchor) != s.head.cmp(&s.anchor) {
                return None;
            }
            s.head = head;
            s.anchor = anchor;
            s.head_page = after.page;
            s.anchor_page = after.page;
            if s.fragments != [None; 2] {
                s.include_segments(after);
            }
            Some(s)
        });
        let selection = selection.and_then(|mut s| {
            let same = s.edit_target(after).is_none_or(|target| {
                self.selection
                    .and_then(|old| old.edit_target(before))
                    .is_some_and(|original| original.eq(target))
            });
            if !same {
                // A caret keeps its place, for Enter to go on typing there.
                if !s.empty() {
                    return None;
                }
                s.kind = SelectionKind::Reading;
            }
            Some(s)
        });
        self.focus = self.focus.and_then(|row| {
            if self.selection.is_some_and(|s| s.head_page != before.page) {
                return None;
            }
            if let (Some(a), Some(b)) = (self.selection, selection)
                && a.head.0 == row
            {
                return Some(b.head.0);
            }
            let side = old.get(row)?.side();
            locate(row, side, 0).map(|p| p.0)
        });
        self.selection = selection;
        self.occurrences = Default::default();
        self.preferred_column = None;
    }
}

// Keep a caret in an unchanged prefix or suffix attached to the same text.
// Editor columns count expanded tabs and Unicode characters, not bytes.
fn remap_column(a: &str, b: &str, col: usize) -> usize {
    if col == usize::MAX || a == b {
        return col;
    }
    let width = |c: char| if c == '\t' { 4 } else { 1 };
    let prefix = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| width(c))
        .sum::<usize>();
    if col < prefix || (col == prefix && b.starts_with(a)) {
        return col;
    }
    let suffix = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| width(c))
        .sum::<usize>();
    let end = columns(a).saturating_sub(col);
    if end <= suffix {
        columns(b).saturating_sub(end)
    } else {
        col.min(columns(b))
    }
}

pub(crate) fn edits(a: &[Line], b: &[Line]) -> Vec<Hunk> {
    let [a, b] = [a, b].map(|lines| lines.iter().map(|l| l.raw.trim()).collect::<Vec<_>>());
    crate::diff::changes(&a, &b)
}

impl Remap {
    fn between(original: &Reading, new: &Text) -> Self {
        let edits = std::array::from_fn(|side| edits(&original.text.lines[side], &new.lines[side]));
        Self {
            original: original.clone(),
            edits,
            moved: None,
        }
    }

    /// Where a line of the newer version is now, unless it was deleted.
    pub fn newer(&self, line: usize, after: &Text) -> Option<usize> {
        let (to, deleted) = self.line(1, line, after.lines[1].len())?;
        (!deleted).then_some(to)
    }

    pub fn keep_colors(&self, new: &Text) {
        new.keep_colors(&self.original.text, &self.edits);
    }

    // Return the destination and whether the line was deleted outright.
    fn line(&self, side: usize, line: usize, len: usize) -> Option<(usize, bool)> {
        if let Some((s, block)) = &self.moved
            && side == *s
            && block.before.contains(&(line as u32))
        {
            return Some((
                block.after.start as usize + (line - block.before.start as usize),
                false,
            ));
        }
        Self::mapped(&self.edits[side], line, len)
    }

    pub fn mapped(edits: &[Hunk], line: usize, len: usize) -> Option<(usize, bool)> {
        let last = len.checked_sub(1)?;
        let i = edits.partition_point(|h| h.before.start as usize <= line);
        let Some(h) = edits[..i].last() else {
            return Some((line.min(last), false));
        };
        let replaced = line < h.before.end as usize;
        let to = if replaced {
            // Within a replacement follow the corresponding line, or the
            // next surviving line when this whole range was removed.
            h.after.start as usize
                + (line - h.before.start as usize).min(h.after.len().saturating_sub(1))
        } else {
            h.after.end as usize + (line - h.before.end as usize)
        };
        Some((to.min(last), replaced && h.after.is_empty()))
    }
}

// Back can outlive the source text. Fingerprint just enough of a call
// site to distinguish the same statement in neighboring functions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LineContext {
    window: [u64; 5],
    indent: usize,
}

impl LineContext {
    fn fingerprint(l: Option<&Line>) -> u64 {
        let Some(l) = l else { return 0 };
        let mut h = DefaultHasher::new();
        l.raw.trim().hash(&mut h);
        h.finish()
    }

    fn indent(raw: &str) -> usize {
        raw[..raw.len() - raw.trim_start().len()]
            .encode_utf16()
            .count()
    }

    fn window(lines: &[Line], n: usize) -> [u64; 5] {
        std::array::from_fn(|i| Self::fingerprint(lines.get((n + i).wrapping_sub(2))))
    }

    fn locate(&self, t: &Text, side: usize, line: usize, column: usize) -> Option<usize> {
        let lines = &t.lines[side];
        let index = if t.book.is_some() {
            t.positions[side]
                .partition_point(|&p| p <= (line, column))
                .saturating_sub(1)
        } else {
            line
        };
        if index < lines.len() && Self::window(lines, index) == self.window {
            return Some(index);
        }
        // Only accept a unique best match. The call itself can change
        // (e.g. a new argument) between two surviving neighbors.
        let mut best = 0;
        let mut found = None;
        let mut window = Self::window(lines, 0);
        for i in 0..lines.len() {
            let same = |j: usize| window[j] != 0 && window[j] == self.window[j];
            if same(2) || same(1) && same(3) {
                let score = (0..5).filter(|&j| same(j)).count();
                if score > best {
                    best = score;
                    found = Some(i);
                } else if score == best {
                    found = None;
                }
            }
            window.rotate_left(1);
            window[4] = Self::fingerprint(lines.get(i + 3));
        }
        found
    }

    fn follow(
        &self,
        text: &mut Arc<Text>,
        side: usize,
        line: usize,
        column: usize,
        cancel: impl Fn() -> bool,
    ) -> Option<usize> {
        if let Some(i) = self.locate(text, side, line, column) {
            return Some(i);
        }
        // A small insertion can carry the call across a page boundary.
        let book = text.book.as_ref()?;
        for page in [text.page.checked_sub(1), Some(text.page + 1)]
            .into_iter()
            .flatten()
        {
            if let Ok(other) = book.page(page, &cancel)
                && let Some(i) = self.locate(&other, side, line, column)
            {
                *text = Arc::new(other);
                return Some(i);
            }
        }
        None
    }
}

impl Jump {
    pub fn follow(&mut self, t: &mut Arc<Text>, cancel: impl Fn() -> bool) {
        if let Self::Related {
            side,
            line,
            column,
            context,
        } = *self
        {
            *self = Self::Start;
            if t.book.is_some() {
                return;
            }
            let diff = t.unified.iter().any(|r| r.changed);
            for side in [side, 1 - side] {
                if let Some(i) = context.locate(t, side, line, column)
                    && (!diff
                        || t.unified
                            .iter()
                            .any(|r| r.changed && r.line(side) == Some(i)))
                {
                    *self = Self::Line {
                        side,
                        line: i,
                        column,
                    };
                    return;
                }
            }
            return;
        }
        let Self::Restore {
            side,
            line,
            column,
            caret,
            context: Some(near),
        } = self
        else {
            return;
        };
        let Some(i) = near.follow(t, *side, *line, *column, cancel) else {
            *caret = Caret::ReadOnly;
            return;
        };
        let target = t.number(*side, i);
        let indent = LineContext::indent(&t.lines[*side][i].raw);
        if (target != *line || indent != near.indent) && matches!(caret, Caret::Edit(_)) {
            *caret = Caret::ReadOnly;
        }
        *line = target;
        if *column >= near.indent {
            *column = *column - near.indent + indent;
        }
    }
}

impl Reading {
    pub fn position(&self) -> (usize, usize, usize) {
        let (line, column) =
            self.text
                .source_position(self.point.side, self.line, self.point.column);
        (self.point.side, line, column)
    }

    pub fn context(&self) -> Option<LineContext> {
        let lines = &self.text.lines[self.point.side];
        (!self.text.is_hex()).then(|| LineContext {
            window: LineContext::window(lines, self.line),
            indent: LineContext::indent(&lines[self.line].raw),
        })
    }

    // A diff is order-preserving, so a moved function can look like a
    // deletion. Only override it for a distinct match, using nearby lines
    // to tell repeated statements and closing braces apart.
    fn matching_block(&self, b: &[Line]) -> Option<Hunk> {
        let a = &self.text.lines[self.point.side];
        let at = self.line;
        let needle = a[at].raw.trim();
        let same = |x: &Line, y: &Line| x.raw.trim() == y.raw.trim();
        let mut best = 0;
        let mut found = None;
        for (i, line) in b.iter().enumerate() {
            if line.raw.trim() != needle {
                continue;
            }
            let score = (-4isize..=4)
                .filter(|&delta| {
                    let (Some(x), Some(y)) = (
                        at.checked_add_signed(delta).and_then(|n| a.get(n)),
                        i.checked_add_signed(delta).and_then(|n| b.get(n)),
                    ) else {
                        return false;
                    };
                    x.raw.trim().len() >= 3 && same(x, y)
                })
                .count();
            if score > best {
                best = score;
                found = Some(i);
            } else if score == best {
                found = None;
            }
        }
        let i = found?;
        if best == 1
            && (needle.len() < 3 || a.iter().filter(|l| l.raw.trim() == needle).nth(1).is_some())
        {
            return None;
        }
        let left = a[..at]
            .iter()
            .rev()
            .zip(b[..i].iter().rev())
            .take_while(|(x, y)| same(x, y))
            .count();
        let right = a[at..]
            .iter()
            .zip(&b[i..])
            .take_while(|(x, y)| same(x, y))
            .count();
        Some(Hunk {
            before: (at - left) as u32..(at + right) as u32,
            after: (i - left) as u32..(i + right) as u32,
        })
    }

    // A snapshot can have insertions, deletions and moves relative to
    // disk. For paged files only trust a match in the destination page.
    pub fn on_disk(&self, disk: &Text) -> Option<(usize, usize)> {
        let a = &self.text.lines[self.point.side];
        let b = &disk.lines[1];
        let old = &a[self.line].raw;
        let mapped = if disk.book.is_none() && self.text.book.is_none() {
            Remap::mapped(&edits(a, b), self.line, b.len()).map(|(line, _)| line)
        } else {
            None
        };
        let row = mapped
            .filter(|&n| b[n].raw.trim() == old.trim())
            .or_else(|| {
                let block = self.matching_block(b)?;
                Some(block.after.start as usize + self.line - block.before.start as usize)
            })
            .or(mapped)?;
        let col = remap_column(old, &b[row].raw, self.point.column);
        Some(disk.source_position(1, row, col))
    }

    // The caret is after everything in the file. A small file you can type
    // into has an empty line there. Its last line of text is like any other.
    fn at_end(&self) -> bool {
        let Self { text, point, line } = self;
        let lines = &text.lines[point.side];
        let raw = &lines[*line].raw;
        line + 1 == lines.len()
            && point.column >= columns(raw)
            && (!text.editable || raw.is_empty())
            && text
                .book
                .as_ref()
                .is_none_or(|b| b.at_end(point.side, text.page))
    }

    // All file reads and alignment work stay on the cancellable loader.
    pub fn reload(
        &self,
        first: &Arc<Text>,
        cancel: impl Fn() -> bool,
    ) -> Result<(Arc<Text>, Remap)> {
        let mut text = first.clone();
        if self.at_end() {
            // Follow a log as it grows.
            if let Some(book) = &first.book {
                text = Arc::new(book.page(usize::MAX, &cancel)?);
            }
            let mut map = Remap::between(self, &text);
            if let Some(last) = text.lines[self.point.side].len().checked_sub(1) {
                let row = |n| n as u32..n as u32 + 1;
                let (before, after) = (row(self.line), row(last));
                map.moved = Some((self.point.side, Hunk { before, after }));
            }
            return Ok((text, map));
        }
        if let Some(book) = &first.book {
            let page = if book.hex {
                self.text.page.min(book.count()?.0.saturating_sub(1))
            } else {
                book.page_for(
                    self.point.side,
                    self.text.position(self.point.side, self.line),
                    &cancel,
                )?
            };
            if page != first.page {
                text = Arc::new(book.page(page, &cancel)?);
            }
        }
        let mut map = Remap::between(self, &text);
        let side = self.point.side;
        let lines = &text.lines[side];
        if map.edits[side].is_empty()
            || text.is_hex()
            || map
                .line(side, self.line, lines.len())
                .is_some_and(|(n, deleted)| {
                    !deleted && lines[n].raw.trim() == self.text.lines[side][self.line].raw.trim()
                })
        {
            return Ok((text, map));
        }
        let mut block = self.matching_block(lines);
        if block.is_none()
            && let Some(book) = &text.book
        {
            // A small insertion can move the anchor across a page seam. If
            // indexing has finished, also try the distance from EOF for a
            // large insertion or deletion above the viewport.
            let (count, done) = book.count()?;
            let from_end = self
                .text
                .book
                .as_ref()
                .and_then(|b| b.count().ok())
                .filter(|&(_, old_done)| old_done && done)
                .and_then(|(old, _)| count.checked_sub(old.saturating_sub(self.text.page)))
                .filter(|&p| p.abs_diff(text.page) > 1);
            let page = text.page;
            for candidate in [page.checked_sub(1), Some(page + 1), from_end]
                .into_iter()
                .flatten()
            {
                if candidate == page || (done && candidate >= count) || cancel() {
                    continue;
                }
                let Ok(other) = book.page(candidate, &cancel) else {
                    continue;
                };
                if let Some(matched) = self.matching_block(&other.lines[side]) {
                    block = Some(matched);
                    map = Remap::between(self, &other);
                    text = Arc::new(other);
                    break;
                }
            }
        }
        map.moved = block.map(|h| (self.point.side, h));
        Ok((text, map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pages::{Book, ROWS, Source},
        selection::Selection,
        view::HEIGHT,
        wrap::Flow,
    };
    use eframe::egui::vec2;

    fn current(data: &str) -> Arc<Text> {
        Arc::new(Text::single(data, "txt", 1))
    }

    fn reload(view: &mut View, old: &Arc<Text>, new: &Arc<Text>) -> Arc<Text> {
        let reading = view.capture_reading(old).unwrap();
        let (after, map) = reading.reload(new, || false).unwrap();
        view.track(&after, &map);
        after
    }

    #[test]
    fn history_follows_the_call_even_if_another_one_still_has_the_old_argument() {
        let old = current("first\nfn net() {\n    rate(1)\n}\nlast\n");
        let mut v = View::default();
        v.reading.row = 2;
        v.reading.side = 1;
        let mut jump = Jump::Restore {
            side: 1,
            line: 2,
            column: 5,
            caret: Caret::Edit(0),
            context: v.capture_reading(&old).unwrap().context(),
        };
        let mut new =
            current("intro\nfirst\nfn net() {\n\trate(2)\n}\nlast\nfn tax() {\n    rate(1)\n}");
        jump.follow(&mut new, || false);
        assert!(matches!(
            jump,
            Jump::Restore {
                line: 3,
                column: 2,
                caret: Caret::ReadOnly,
                ..
            }
        ));
    }

    #[test]
    fn repeated_line_stays_at_the_same_pixel_without_a_visible_caret() {
        let old = current("first\ncall()\nsecond\ncall()\nthird\ncall()\nend");
        let new = current("new\ncall()\nfirst\ncall()\nsecond\ncall()\nthird\ncall()\nchanged");
        let mut view = View::default();
        let flow = Flow::default();
        let scroll = vec2(12., HEIGHT + 0.5);
        assert!(flow.caret_anchor(scroll, 4. * HEIGHT, 0, 1, 0).is_none());
        view.reading = flow.center_anchor(scroll, 4. * HEIGHT, &old.unified);
        assert_eq!(view.reading.row, 3);
        reload(&mut view, &old, &new);
        assert_eq!(flow.resolve(view.anchor), scroll + vec2(0., 2. * HEIGHT));
        view.reading = view.anchor;
        reload(&mut view, &new, &old);
        assert_eq!(flow.resolve(view.anchor), scroll);
    }

    #[test]
    fn selected_word_follows_wrapped_line_after_edits_above_and_before_it() {
        let old = current("one\nshort\nhello 東京 word\nend");
        let new = current("one\nthis now takes many lines\nextra\n\thello 東京 word\nend");
        let before = Flow::new(&old, [8, 0]);
        let after = Flow::new(&new, [8, 0]);
        let mut view = View::default();
        let mut s = Selection::caret(0, None, (2, 9));
        s.head.1 = 13;
        view.selection = Some(s);
        view.focus = Some(2);
        let y = before.visual(2, 1, 13) as f32 * HEIGHT;
        view.reading = before
            .caret_anchor(vec2(0., y - 25.), 150., 2, 1, 13)
            .unwrap();
        reload(&mut view, &old, &new);
        let s = view.selection.unwrap();
        assert_eq!(s.text(&new), "word");
        assert_eq!(s.head, (3, 17));
        assert_eq!(view.focus, Some(3));
        assert_eq!(
            after.visual(3, 1, 17) as f32 * HEIGHT - after.resolve(view.anchor).y,
            25.
        );
    }

    #[test]
    fn follows_a_moved_function_and_drops_a_deleted_selection() {
        let rest = "other\none\ntwo\nthree\nfour\nfive\nsix\nseven\n";
        let func = "fn active() {\n    run();\n}\n";
        let old = current(&format!("{func}{rest}"));
        let moved = current(&format!("{rest}{func}"));
        let mut view = View::default();
        let mut s = Selection::caret(0, None, (1, 4));
        s.head.1 = 7;
        view.selection = Some(s);
        view.reading = Flow::default()
            .caret_anchor(vec2(0., 0.), 100., 1, 1, 7)
            .unwrap();
        reload(&mut view, &old, &moved);
        assert_eq!(view.anchor.row, 9);
        assert_eq!(view.selection.unwrap().text(&moved), "run");
        view.reading = view.anchor;
        reload(&mut view, &moved, &current(rest));
        assert_eq!(view.anchor.row, 7);
        assert!(view.selection.is_none());
    }

    #[test]
    fn refresh_never_arms_new_text_for_replacement() {
        let writable = |data: &str| {
            let mut t = Text::single(data, "txt", 1);
            t.allow_input(Mode::Current);
            Arc::new(t)
        };
        let old = writable("start\nword\nend");
        let new = writable("start\nother\nend");
        let caret = Selection::caret(0, None, (1, 1));
        let mut view = View {
            selection: Some(caret),
            ..Default::default()
        };
        view.reading = crate::wrap::Anchor::near(1, 0.);
        view.reading.column = 1;
        view.reading.side = 1;
        let saved = view.version_jump(&old, Mode::Current).unwrap();
        view.land(&old, saved, None);
        assert!(view.selection.is_some());
        view.land(&new, saved, None);
        assert!(view.selection.is_none());

        for selection in [
            caret,
            Selection {
                anchor: (0, 1),
                head: (2, 1),
                ..caret
            },
            Selection {
                whole: Some(1),
                ..caret
            },
        ] {
            let mut view = View {
                selection: Some(selection),
                ..Default::default()
            };
            view.reading.side = 1;
            reload(&mut view, &old, &new);
            // Only a bare caret keeps its place, and typing there has to be
            // asked for.
            let place = Selection::reading(0, None, (1, 1));
            assert_eq!(view.selection, selection.empty().then_some(place));
        }
    }

    #[test]
    fn a_caret_keeps_its_column_when_lines_next_to_it_change() {
        let writable = |data: &str| {
            let mut t = Text::single(data, "txt", 1);
            t.allow_input(Mode::Current);
            Arc::new(t)
        };
        let mut view = View {
            selection: Some(Selection::caret(0, None, (1, 2))),
            focus: Some(1),
            ..Default::default()
        };
        view.reading = Flow::default().pin(vec2(0., 0.), 1, 1, 2);
        let mut old = writable("one\nabhello\nthree\n");
        for (new, row, column) in [
            ("one\nnew\nabhello\nthree\n", 2, 2),
            ("one\nnew\nabhello\n3\n", 2, 2),
            ("\tabhello\n3\n", 0, 6),
        ] {
            old = reload(&mut view, &old, &writable(new));
            view.reading = view.anchor;
            let place = Selection::reading(0, None, (row, column));
            assert_eq!(view.selection, Some(place));
            assert_eq!(view.focus, Some(row));
        }
    }

    #[test]
    fn extra_diff_rows_are_accounted_for_in_both_layouts_and_panes() {
        let base = "start\nold\ncontext\nremoved\nend";
        let old = Arc::new(Text::new(base, "start\nold\ncontext\nadded\nend", "txt"));
        let new = Arc::new(Text::new(
            base,
            "start\nnew\nextra\ncontext\nadded\nend",
            "txt",
        ));
        for split in [false, true] {
            for side in [0, 1] {
                let mut view = View {
                    mode: Mode::Compare,
                    split,
                    ..Default::default()
                };
                let rows = view.rows(&old);
                let row = rows.iter().position(|&r| r.line(side) == Some(3)).unwrap();
                view.reading = Flow::default()
                    .caret_anchor(vec2(0., HEIGHT), 160., row, side, 2)
                    .unwrap();
                view.selection = Some(Selection::caret(0, split.then_some(side), (row, 2)));
                reload(&mut view, &old, &new);
                let expected = row + if split { 1 } else { 2 };
                assert_eq!(view.anchor.row, expected);
                assert_eq!(view.selection.unwrap().head, (expected, 2));
                assert_eq!(view.rows(&new)[expected].line(side), Some(3 + side));
            }
        }
    }

    #[test]
    fn a_caret_at_the_end_stays_there_and_text_only_scrolls_in_a_full_window() {
        let writable = |lines: usize| {
            let data: String = (0..lines).map(|i| format!("{i}\n")).collect();
            let mut t = Text::single(&data, "txt", 1);
            t.allow_input(Mode::Current);
            Arc::new(t)
        };
        let flow = Flow::default();
        let height = 10. * HEIGHT;
        for (caret, scroll) in [(true, 11.), (false, 0.)] {
            let mut view = View {
                focus: caret.then_some(3),
                ..Default::default()
            };
            let mut old = writable(3);
            let mut top = 0.;
            for (lines, expected) in [(6, 0.), (0, 0.), (5, 0.), (20, scroll)] {
                view.reading = flow.pin(vec2(0., top), old.unified.len() - 1, 1, 0);
                old = reload(&mut view, &old, &writable(lines));
                // The window can't scroll above the text.
                top = flow.position(view.anchor, &(0..0), top, height).y.max(0.);
                assert_eq!(top, expected * HEIGHT);
                assert_eq!(view.focus, caret.then_some(lines));
            }
        }
    }

    #[test]
    fn the_end_of_a_large_log_is_followed_to_its_next_page() -> Result<()> {
        let page = |lines: usize| -> Result<_> {
            let data: String = (0..lines).map(|i| format!("line {i}\n")).collect();
            let book = Book::new(
                [None, Some(Source::bytes(data.into_bytes()))],
                Mode::Current,
                Default::default(),
                false,
                0,
                "txt".into(),
            )?;
            Ok(Arc::new(book.page(0, || false)?))
        };
        let old = page(ROWS)?;
        let mut view = View {
            selection: Some(Selection::caret(0, None, (ROWS - 1, 9))),
            ..Default::default()
        };
        let row = ROWS - 1;
        view.reading = Flow::default().pin(vec2(0., row as f32 * HEIGHT), row, 1, 9);
        let after = reload(&mut view, &old, &page(ROWS + 5)?);
        assert_eq!((after.page, view.anchor.row), (1, 4));
        assert_eq!(view.selection.unwrap().head, (4, 9));
        // Back in the text it stays with its line.
        view.reading = Flow::default().pin(vec2(0., 0.), 3, 1, 0);
        view.reading_page = 1;
        reload(&mut view, &after, &page(ROWS + 9)?);
        assert_eq!(view.anchor.row, 3);
        Ok(())
    }

    #[test]
    fn anchor_crosses_a_large_file_page_seam_in_both_directions() -> Result<()> {
        let page = |data: &str| -> Result<_> {
            let source = Source::bytes(data.as_bytes().to_vec());
            let book = Book::new(
                [None, Some(source)],
                Mode::Current,
                Default::default(),
                false,
                0,
                "txt".into(),
            )?;
            Ok(Arc::new(book.page(0, || false)?))
        };
        let data = (0..ROWS * 3)
            .map(|i| format!("line {i}\n"))
            .collect::<String>();
        let old = page(&data)?;
        let new = page(&("inserted\n".repeat(50) + &data))?;
        let mut view = View::default();
        let row = ROWS - 10;
        let scroll = vec2(0., (row - 4) as f32 * HEIGHT);
        view.reading = Flow::default().center_anchor(scroll, HEIGHT * 8., &old.unified);
        view.selection = Some(Selection::caret(0, None, (row, 3)));
        let after = reload(&mut view, &old, &new);
        assert_eq!((after.page, view.anchor.row), (1, 40));
        assert_eq!(after.lines[1][40].raw, old.lines[1][row].raw);
        assert_eq!(view.selection.unwrap().head_page, 1);
        view.reading = view.anchor;
        view.reading_page = after.page;
        // Scroll up just enough that the selected line is on a visible neighbor.
        view.paging.neighbors[1] = Some(after);
        let restored = reload(&mut view, &new, &old);
        assert_eq!((restored.page, view.anchor.row), (0, row));
        assert_eq!(Flow::default().resolve(view.anchor), scroll);
        Ok(())
    }
}
