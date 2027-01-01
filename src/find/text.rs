//! Find in text and in a hex view. The matches of the whole file are counted
//! once, and those of the page on screen are listed.
use super::{Cursor, Find, Found, Pattern, hex, scan};
use crate::{
    document::{Row, Text},
    icons::Icons,
    pages::{Book, HEX_BYTES},
    selection::{byte_at, columns},
    work::Work,
};
use anyhow::{Error, Result, ensure};
use eframe::egui::{Context, Ui};
use regex::Regex;
use std::{collections::BTreeMap, ops::Range, sync::Arc};

/// How many matches come before each page. There can be too many to list.
#[derive(Default)]
pub(super) struct Index {
    pub starts: Vec<usize>,
    // Only physical lines split between blocks need additional state.
    pub continued: BTreeMap<usize, [Resume; 2]>,
}

impl Index {
    pub fn count(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    pub fn page_for(&self, n: usize) -> usize {
        self.starts
            .partition_point(|&start| start <= n)
            .saturating_sub(1)
    }
}

#[derive(Default, Copy, Clone)]
pub(super) struct Resume {
    previous: Option<char>,
    pub skip: usize,
    id: usize,
}

// Most lines store just the first result number. For long source lines
// search once on the worker, then clip hits to their 4 KiB display rows.
#[derive(Default)]
struct Segment {
    leading: u16,
    id: usize,
    hits: Vec<Range<u16>>,
}

fn segments(
    t: &Text,
    side: usize,
    expression: &Regex,
    resume: &mut Resume,
    cancel: &impl Fn() -> bool,
) -> Result<BTreeMap<usize, Segment>> {
    let mut parts = BTreeMap::new();
    let positions = &t.positions[side];
    if positions.is_empty() {
        return Ok(parts);
    }
    let lines = &t.lines[side];
    let mut end_row = 0;
    for group in positions.chunk_by(|a, b| a.0 == b.0) {
        let start = end_row;
        end_row += group.len();
        let rows = &lines[start..end_row];
        let tail = if end_row == lines.len() && lines[end_row - 1].ending.is_empty() {
            t.book.as_ref().unwrap().line_tail(side, t.page, cancel)?
        } else {
            String::new()
        };
        if rows.len() == 1 && tail.is_empty() && resume.previous.is_none() {
            continue;
        }
        let mut text = String::new();
        // Keep one preceding character for anchors and word boundaries.
        text.extend(resume.previous.take());
        let mut offset = text.len();
        let mut at = offset + resume.skip;
        let mut until = at;
        for l in rows {
            text.push_str(&l.raw);
        }
        let end = text.len();
        if !tail.is_empty() {
            resume.previous = text.chars().next_back();
        }
        text.push_str(&tail);
        ensure!(text.is_char_boundary(at), "File changed during search");
        let mut next = expression.find_at(&text, at);
        let mut previous_end = (resume.skip != 0).then_some(at);
        for (i, line) in rows.iter().enumerate() {
            let limit = offset + line.raw.len();
            let mut segment = Segment {
                leading: until.min(limit).saturating_sub(offset) as u16,
                ..Default::default()
            };
            // An empty match on a boundary belongs to the following row,
            // except at the actual end of a physical line.
            while let Some(hit) = next
                && (hit.start() < limit || hit.start() == limit && limit == text.len())
            {
                if segment.hits.len().is_multiple_of(1024) {
                    ensure!(!cancel(), "Cancelled");
                }
                let empty = hit.is_empty();
                if !empty || previous_end != Some(hit.end()) {
                    segment.hits.push(
                        (hit.start() - offset) as u16..(hit.end().min(limit) - offset) as u16,
                    );
                }
                until = hit.end();
                previous_end = Some(until);
                at = until;
                if empty {
                    let Some(c) = text[at..].chars().next() else {
                        break;
                    };
                    at += c.len_utf8();
                }
                next = expression.find_at(&text, at);
            }
            parts.insert(start + i, segment);
            offset = limit;
        }
        resume.skip = until.saturating_sub(end);
    }
    Ok(parts)
}

// With ignored whitespace a context row can have different raw text in its two
// panes. Unified always shows the target.
fn apart(t: &Text, split: bool, row: &Row) -> bool {
    row.changed
        || split
            && t.comparison == crate::document::Comparison::IgnoreSpace
            && (row.a.zip(row.b)).is_some_and(|(a, b)| t.lines[0][a].raw != t.lines[1][b].raw)
}

// The lines of the older version that count next to the newer ones.
fn older(t: &Text, split: bool) -> Vec<usize> {
    let rows = rows(t, split).iter().filter(|row| apart(t, split, row));
    rows.filter_map(|row| row.a).collect()
}

pub(super) struct LineHits {
    row: usize,
    side: Option<usize>,
    first: usize,
    segment: Option<Box<Segment>>,
}
// The matches on the page on screen.
pub(super) enum Shown {
    Lines(Regex, Vec<LineHits>),
    Bytes(hex::Hits),
}

pub(super) struct Matches {
    pub shown: Shown,
    pub index: Arc<Index>,
    pub page: usize,
}

/// Lists the matches on a page row by row.
#[derive(Default)]
struct Walk {
    row: usize,
    /// How many matches there are up to here, with those of earlier pages.
    count: usize,
    lines: Vec<LineHits>,
    segments: [BTreeMap<usize, Segment>; 2],
    resume: [Resume; 2],
}

impl Walk {
    fn new(
        expression: &Regex,
        t: &Text,
        count: usize,
        mut resume: [Resume; 2],
        cancel: &impl Fn() -> bool,
    ) -> Result<Self> {
        let [old, new] = &mut resume;
        Ok(Self {
            count,
            segments: [
                segments(t, 0, expression, old, cancel)?,
                segments(t, 1, expression, new, cancel)?,
            ],
            resume,
            ..Self::default()
        })
    }

    /// Whether it got to the end. If not, it can go on from there.
    fn run(
        &mut self,
        expression: &Regex,
        t: &Text,
        split: bool,
        pause: impl Fn(usize, &Row) -> bool,
    ) -> bool {
        while let Some(r) = rows(t, split).get(self.row) {
            if pause(self.row, r) {
                return false;
            }
            let separate = apart(t, split, r);
            for (side, n) in [r.a, r.b].into_iter().enumerate() {
                let Some(n) = n else { continue };
                if side == 0 && !separate && r.b.is_some() {
                    continue;
                }
                let first = self.count;
                let mut segment = self.segments[side].remove(&n);
                if let Some(part) = &mut segment {
                    part.id = self.resume[side].id;
                    self.count += part.hits.len();
                } else {
                    self.count += expression.find_iter(&t.lines[side][n].raw).count();
                }
                if self.count > first {
                    self.resume[side].id = self.count - 1;
                    if !separate {
                        self.resume[0].id = self.count - 1;
                    }
                }
                if self.count > first || segment.as_ref().is_some_and(|s| s.leading > 0) {
                    self.lines.push(LineHits {
                        row: self.row,
                        side: separate.then_some(side),
                        first,
                        segment: segment.map(Box::new),
                    });
                }
            }
            self.row += 1;
        }
        true
    }
}

fn rows(t: &Text, split: bool) -> &[Row] {
    if split { &t.split } else { &t.unified }
}

fn count(
    pattern: &Pattern,
    expression: &Regex,
    book: &Arc<Book>,
    split: bool,
    cancel: &(impl Fn() -> bool + Sync),
) -> Result<Index> {
    // A plain literal cannot cross a line ending. Regex anchors and
    // empty matches must see each line alone.
    let count = |data: &str| {
        let count = |s: &str| expression.find_iter(s).count();
        if pattern.regex || pattern.query.contains(['\r', '\n']) {
            data.lines().map(count).sum()
        } else {
            count(data)
        }
    };
    let mut index = Index::default();
    let mut total = 0;
    let mut learned = 0;
    let mut buf = Default::default();
    let mut resume = [Resume::default(); 2];
    for page in 0.. {
        ensure!(!cancel(), "Cancelled");
        if book.available_page(page, cancel)? < page {
            break;
        }
        index.starts.push(total);
        if resume.iter().any(|r| r.previous.is_some()) {
            index.continued.insert(page, resume);
        } else {
            let mut found = book.tally(page, split, &mut buf, count)?;
            if found.is_none() && page >= learned {
                learned = book.count()?.0.min(page + 8);
                book.learn(page..learned, split, |t| older(t, split), cancel);
                found = book.tally(page, split, &mut buf, count)?;
            }
            if let Some(found) = found {
                total += found;
                continue;
            }
        }
        let text = book.page(page, cancel)?;
        let mut walk = Walk::new(expression, &text, total, resume, cancel)?;
        walk.run(expression, &text, split, |_, _| cancel());
        (total, resume) = (walk.count, walk.resume);
    }
    index.starts.push(total);
    Ok(index)
}

impl Matches {
    /// `index` is what an earlier search found out about the other pages.
    pub fn list(
        pattern: &Pattern,
        t: &Text,
        book: &Arc<Book>,
        split: bool,
        index: Option<Arc<Index>>,
        cancel: &(impl Fn() -> bool + Sync),
    ) -> Result<Self> {
        if book.hex {
            return hex::scan(pattern, t, book, split, index, cancel);
        }
        let expression = pattern.compile().map_err(Error::msg)?;
        let index = match index {
            Some(index) => index,
            None => Arc::new(count(pattern, &expression, book, split, cancel)?),
        };
        let first = index.starts.get(t.page).copied().unwrap_or(0);
        let resume = index.continued.get(&t.page).copied().unwrap_or_default();
        let mut walk = Walk::new(&expression, t, first, resume, cancel)?;
        walk.run(&expression, t, split, |_, _| cancel());
        Ok(Self {
            shown: Shown::Lines(expression, walk.lines),
            index,
            page: t.page,
        })
    }

    fn first_from(&self, t: &Text, rows: &[Row], from: Place) -> usize {
        let here = match &self.shown {
            Shown::Lines(expression, lines) => first_in_lines(t, rows, expression, lines, from),
            Shown::Bytes(hits) => hits.first_from(t, rows, (from.row, from.column)),
        };
        here.or_else(|| self.index.starts.get(self.page + 1).copied())
            .filter(|&n| n < self.index.count())
            .unwrap_or(0)
    }

    // The row, side and column of a match on this page.
    fn place(&self, t: &Text, rows: &[Row], n: usize) -> Option<(usize, usize, usize)> {
        if t.page != self.page || self.index.page_for(n) != self.page {
            return None;
        }
        let (expression, hit) = match &self.shown {
            Shown::Lines(expression, lines) => (expression, active_line(lines, n)?),
            Shown::Bytes(hits) => return hits.active(n),
        };
        let row = rows.get(hit.row)?;
        let side = hit.side.unwrap_or(row.side());
        let raw = &t.lines[side][row.line(side)?].raw;
        let i = n - hit.first;
        let pos = if let Some(part) = &hit.segment {
            part.hits.get(i)?.start as usize
        } else {
            expression.find_iter(raw).nth(i)?.start()
        };
        Some((hit.row, side, columns(&raw[..pos])))
    }
}

type Listed = Found<Option<Matches>>;

impl Listed {
    fn new(matches: Matches, t: &Text, split: bool, from: Place) -> Self {
        let rows = rows(t, split);
        let first = matches.first_from(t, rows, from);
        let place = matches.place(t, rows, first);
        // A byte is shown twice, as digits and as a character.
        let row = (t.page * HEX_BYTES) as u64;
        let byte = |column| crate::pages::byte_at(row, column);
        let same = |a, b| a == b || t.is_hex() && byte(a) == byte(b);
        Self {
            first,
            ahead: !place
                .is_some_and(|(row, _, column)| row == from.row && same(column, from.column)),
            hits: Some(matches),
            ..Default::default()
        }
    }
}

fn start(
    ctx: &Context,
    pattern: &Pattern,
    t: Arc<Text>,
    split: bool,
    index: Option<Arc<Index>>,
    from: Place,
) -> Work<Listed> {
    if t.book.is_some() {
        let pattern = pattern.clone();
        return Work::thread(ctx, move |cancel| {
            let found = search(&pattern, &t, split, index, from, &cancel);
            found.unwrap_or_else(|e| Found {
                error: Some(format!("{e:#}")),
                ..Default::default()
            })
        });
    }
    let mut walk = Walk::default();
    scan::<Option<Matches>>(ctx, pattern, move |found, expression, slice| {
        let long = |row: &Row| {
            let mut lines = (0..2).filter_map(|side| Some(&t.lines[side][row.line(side)?]));
            lines.any(|line| line.raw.len() > 4096)
        };
        let done = walk.run(expression, &t, split, |i, row| {
            slice.checkpoint(i, || long(row))
        });
        if done {
            let lines = std::mem::take(&mut walk.lines);
            let matches = Matches {
                shown: Shown::Lines(expression.clone(), lines),
                index: Arc::new(Index {
                    starts: vec![0, walk.count],
                    ..Default::default()
                }),
                page: 0,
            };
            *found = Listed::new(matches, &t, split, from);
        }
        done
    })
}

fn search(
    pattern: &Pattern,
    t: &Text,
    split: bool,
    index: Option<Arc<Index>>,
    from: Place,
    cancel: &(impl Fn() -> bool + Sync),
) -> Result<Listed> {
    let book = t.book.as_ref().unwrap();
    let list = |t: &Text, index| Matches::list(pattern, t, book, split, index, cancel);
    let known = index.is_some();
    let matches = list(t, index)?;
    if known || from.page == t.page {
        return Ok(Listed::new(matches, t, split, from));
    }
    // The matches so far have led to another page than the one where the
    // reader began to type.
    let t = book.page(from.page, cancel)?;
    let there = list(&t, Some(matches.index.clone()))?;
    Ok(Found {
        hits: Some(matches),
        ..Listed::new(there, &t, split, from)
    })
}

/// A character in the text.
#[derive(Clone, Copy)]
pub struct Place {
    pub page: usize,
    pub row: usize,
    pub side: usize,
    pub column: usize,
}

#[derive(Default)]
pub(super) struct Finder {
    /// Where the reader opened Find. Typing starts from here every time,
    /// until a step leads on.
    pub from: Option<Place>,
    /// Outlives the matches when a page is turned.
    index: Option<Arc<Index>>,
    found: Work<Listed>,
    cursor: Cursor,
    /// The match that the reader leaves, until the next one comes into view.
    leaving: Option<usize>,
}

impl Finder {
    fn matches(&self) -> Option<&Matches> {
        self.found.get()?.hits.as_ref()
    }

    fn position(&self) -> Option<(usize, usize)> {
        Some((self.cursor.index?, self.index.as_ref()?.count()))
    }

    // The page to turn to.
    fn destination(&self) -> Option<usize> {
        self.leaving?;
        let m = self.matches()?;
        let page = m.index.page_for(self.cursor.index?);
        (m.page != page).then_some(page)
    }

    // The match that is marked as the current one.
    fn current(&self) -> Option<usize> {
        let current = match self.destination() {
            Some(_) => self.leaving,
            None => self.cursor.index,
        };
        current.filter(|_| !self.cursor.ahead)
    }

    /// Don't go to the match on another page after all.
    pub fn stay(&mut self) {
        if let Some(n) = self.leaving.take() {
            self.cursor.index = Some(n);
        }
    }
}

impl Find {
    pub fn bar(&mut self, ui: &mut Ui, icons: &Icons, t: &Arc<Text>, split: bool, here: Place) {
        let hint = if t.is_hex() {
            "Find text or hex bytes"
        } else {
            "Find in file"
        };
        let Some(input) = self.field(ui, icons, hint, self.text.position()) else {
            if self.text.cursor.index.is_none() {
                self.text = Default::default();
            }
            return;
        };
        if let Some(back) = input.step {
            self.step(back);
        }
        self.update(ui.ctx(), t, split, here);
        if self.has_query() {
            let found = self.text.found.get();
            let error = found.and_then(|f| f.error.as_deref());
            let error = error.or(self.text.found.error());
            input.status(ui, self.text.position(), None, None, error);
        }
    }

    fn update(&mut self, ctx: &Context, t: &Arc<Text>, split: bool, here: Place) {
        if !self.has_query() {
            return;
        }
        let text = &mut self.text;
        if matches!(text.found, Work::Empty) {
            let from = text.from.unwrap_or(here);
            if text.index.is_none() {
                text.from = Some(from);
            }
            let index = text.index.clone();
            text.found = start(ctx, &self.pattern, t.clone(), split, index, from);
        }
        let Some(found) = text.found.get() else {
            return;
        };
        let Some(matches) = &found.hits else { return };
        let index = text.index.get_or_insert_with(|| matches.index.clone());
        let before = text.cursor.index;
        let asked = std::mem::take(&mut self.asked);
        if let Some(n) = text.cursor.go(asked, found, index.count()) {
            text.leaving.get_or_insert(before.unwrap_or(n));
            self.moved = asked.steps != 0 || found.ahead;
            if asked.steps != 0 {
                text.from = None;
            }
        }
    }

    pub fn has_matches(&self) -> bool {
        self.text.position().is_some_and(|(_, count)| count > 0)
    }

    /// The page to turn to for a match.
    pub fn destination(&self) -> Option<usize> {
        self.text.destination()
    }

    /// The match to bring into view, once it is on this page.
    pub fn reveal(&mut self, t: &Text, rows: &[Row]) -> Option<(usize, usize, usize)> {
        if self.destination().is_some() || self.text.matches()?.page != t.page {
            return None;
        }
        self.text.leaving.take()?;
        self.active(t, rows)
    }

    pub fn turn_page(&mut self, page: usize) {
        let text = &mut self.text;
        text.found = Work::Empty;
        if let Some((n, _)) = text.position() {
            let index = text.index.as_ref().unwrap();
            if index.page_for(n) != page {
                text.stay();
                self.moved = false;
            }
        } else {
            // The reader moved on before the search was done.
            text.from = None;
            self.asked = Default::default();
        }
    }

    pub fn following_result(&self, focus: Option<usize>) -> bool {
        let row = |m: &Matches| {
            let n = self.text.current()?;
            match &m.shown {
                Shown::Lines(_, lines) => active_line(lines, n).map(|l| l.row),
                Shown::Bytes(hits) => hits.active(n).map(|h| h.0),
            }
        };
        self.history == super::History::FromResults
            && self
                .text
                .matches()
                .and_then(row)
                .is_some_and(|row| Some(row) == focus)
    }

    /// The row, side and column of the current match.
    pub fn active(&self, t: &Text, rows: &[Row]) -> Option<(usize, usize, usize)> {
        self.text.matches()?.place(t, rows, self.text.current()?)
    }

    pub fn ranges(
        &self,
        t: &Text,
        row: usize,
        side: usize,
        n: usize,
        visible: Range<usize>,
        spans: &mut Vec<(usize, usize, bool)>,
    ) {
        spans.clear();
        if !self.open {
            return;
        }
        let Some(m) = self.text.matches() else {
            return;
        };
        let current = self.text.current();
        let (expression, lines) = match &m.shown {
            Shown::Lines(expression, lines) => (expression, lines),
            Shown::Bytes(hits) => return hits.ranges(t, row, side, n, current, spans),
        };
        let raw = &t.lines[side][n].raw;
        let matched = if t.page == m.page {
            let Some(line) = on_line(lines, row, side) else {
                return;
            };
            Some(line)
        } else {
            // Adjacent rows can be visible across a block boundary.
            None
        };
        let (mut last, mut col) = (0, 0);
        let mut paint = |a, b, active: bool| {
            if b < visible.start {
                return;
            }
            let start = col + columns(&raw[last..a]);
            col = start + columns(&raw[a..b]);
            last = b;
            if !active
                && let Some((_, end, false)) = spans.last_mut()
                && *end == start
            {
                *end = col;
            } else {
                spans.push((start, col, active));
            }
        };
        if let Some(line) = matched
            && let Some(segment) = &line.segment
        {
            if segment.leading > 0 {
                paint(0, segment.leading as usize, Some(segment.id) == current);
            }
            for (i, h) in segment.hits.iter().enumerate() {
                if h.start as usize > visible.end {
                    break;
                }
                paint(
                    h.start as usize,
                    h.end as usize,
                    Some(line.first + i) == current,
                );
            }
        } else {
            let mut skip = 0;
            if matched.is_none()
                && let Some(sides) = m.index.continued.get(&t.page)
                && sides[side].skip != 0
                && t.positions[side]
                    .first()
                    .is_some_and(|p| p.0 == t.positions[side][n].0)
            {
                let before: usize = t.lines[side][..n].iter().map(|l| l.raw.len()).sum();
                skip =
                    raw.floor_char_boundary(sides[side].skip.saturating_sub(before).min(raw.len()));
                if skip != 0 {
                    paint(0, skip, Some(sides[side].id) == current);
                }
            }
            // Keep the full haystack for anchors, boundaries and matches
            // that cross the viewport. Only produce visible highlights.
            for (i, hit) in expression.find_iter(raw).enumerate() {
                if hit.start() > visible.end {
                    break;
                }
                if hit.start() < skip {
                    continue;
                }
                paint(
                    hit.start(),
                    hit.end(),
                    matched.is_some_and(|l| Some(l.first + i) == current),
                );
            }
        }
    }
}

fn first_in_lines(
    t: &Text,
    rows: &[Row],
    expression: &Regex,
    lines: &[LineHits],
    from: Place,
) -> Option<usize> {
    let Place {
        row, side, column, ..
    } = from;
    let next = lines.partition_point(|h| (h.row, h.side.unwrap_or(side)) < (row, side));
    let hit = lines.get(next)?;
    let mut i = hit.first;
    if column > 0
        && hit.row == row
        && hit.side.is_none_or(|s| s == side)
        && let Some(n) = rows[row].line(side)
    {
        let raw = &t.lines[side][n].raw;
        let at = byte_at(raw, column);
        let before = |start, end| start < at && end <= at;
        i += if let Some(part) = &hit.segment {
            part.hits
                .partition_point(|r| before(r.start as usize, r.end as usize))
        } else {
            expression
                .find_iter(raw)
                .take_while(|r| before(r.start(), r.end()))
                .count()
        };
    }
    Some(i)
}

fn active_line(lines: &[LineHits], index: usize) -> Option<&LineHits> {
    let n = lines.partition_point(|l| l.first <= index);
    lines.get(n.checked_sub(1)?)
}

fn on_line(lines: &[LineHits], row: usize, side: usize) -> Option<&LineHits> {
    let n = lines.partition_point(|l| l.row < row);
    lines[n..]
        .iter()
        .take_while(|l| l.row == row)
        .find(|l| l.side.is_none_or(|s| s == side))
}

#[cfg(test)]
const TOP: Place = Place {
    page: 0,
    row: 0,
    side: 0,
    column: 0,
};

#[cfg(test)]
fn found(pattern: &Pattern, t: &Arc<Text>, split: bool) -> Listed {
    let ctx = Context::default();
    let mut work = start(&ctx, pattern, t.clone(), split, None, TOP);
    loop {
        match work.take() {
            Some(found) => return found,
            None => std::thread::yield_now(),
        }
    }
}

#[cfg(test)]
fn list(pattern: &Pattern, t: &Arc<Text>, split: bool) -> Matches {
    found(pattern, t, split).hits.unwrap()
}

#[cfg(test)]
fn settle(find: &mut Find, t: &Arc<Text>, split: bool, here: Place) {
    let ctx = Context::default();
    find.update(&ctx, t, split, here);
    while find.text.found.pending() {
        std::thread::yield_now();
    }
    find.update(&ctx, t, split, here);
}

#[test]
fn occurrences_context_and_unicode_columns() {
    let t = Arc::new(Text::new("\tβ cat Cat\nCAT", "\tβ cat Cat\ncat", "txt"));
    let mut p = Pattern {
        query: "cat".into(),
        ..Default::default()
    };
    let m = list(&p, &t, true);
    assert_eq!(m.index.count(), 4);
    let Shown::Lines(_, lines) = &m.shown else {
        unreachable!()
    };
    let first = |row, side| on_line(lines, row, side).map(|l| l.first);
    assert_eq!(first(0, 0), first(0, 1));
    assert_eq!(first(1, 0), Some(2));
    assert_eq!(first(1, 1), Some(3));
    let place = |row, side, column| Place {
        row,
        side,
        column,
        ..TOP
    };
    let at = |from| m.first_from(&t, &t.split, from);
    assert_eq!(at(place(0, 0, 10)), 1);
    assert_eq!(at(place(1, 1, 0)), 3);

    let mut f = Find::default();
    f.show(Some("cat".into()), Some(place(0, 1, 10)));
    settle(&mut f, &t, true, TOP);
    // The selection found itself.
    assert!(!f.first_move(true));
    let mut spans = vec![];
    f.ranges(&t, 0, 1, 0, 0..usize::MAX, &mut spans);
    assert_eq!(spans, [(6, 9, false), (10, 13, true)]);
    assert_eq!(f.active(&t, &t.split), Some((0, 1, 10)));
    f.hide();
    f.ranges(&t, 0, 1, 0, 0..usize::MAX, &mut spans);
    assert!(spans.is_empty());
    f.step(false);
    settle(&mut f, &t, true, TOP);
    assert_eq!(f.active(&t, &t.split), Some((1, 0, 0)));
    assert!(f.first_move(true));

    let count = |p: &Pattern, t: Text| list(p, &Arc::new(t), false).index.count();
    p.word = true;
    let words = Text::new("", "cat. cat5 5cat _cat catç Cat", "txt");
    assert_eq!(count(&p, words), 2);
    p.case = true;
    assert_eq!(list(&p, &t, false).index.count(), 2);
    p.query = "cat()".into();
    let calls = Text::new("", "cat() xcat() cat()x .cat();", "txt");
    assert_eq!(count(&p, calls), 2);
    p.regex = true;
    p.query = "[cC]at".into();
    assert_eq!(list(&p, &t, false).index.count(), 3);
    p.query = "[".into();
    assert!(found(&p, &t, false).error.is_some());
}

#[test]
fn matches_across_blocks_keep_global_indices() -> Result<()> {
    use crate::{
        document::Mode,
        pages::{ROWS, Source},
    };
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("input"),
        format!("abc abc\n{}abc123\n", "other\n".repeat(ROWS * 2)),
    )?;
    let src = Source::disk(dir.path(), "input")?;
    let book = Book::new(
        [None, Some(src)],
        Mode::Current,
        Default::default(),
        false,
        0,
        Default::default(),
    )?;
    let first = Arc::new(book.page(0, || false)?);
    let last = Arc::new(book.page(2, || false)?);
    let mut find = Find::default();
    find.show(Some("abc".into()), None);
    let see = |find: &mut Find, t: &Arc<Text>| {
        settle(
            find,
            t,
            false,
            Place {
                page: t.page,
                ..TOP
            },
        );
        find.reveal(t, &t.unified)
    };
    // Enter can be pressed before there are results.
    find.step(false);
    assert_eq!(see(&mut find, &first), Some((0, 1, 4)));
    find.step(false);
    assert_eq!(see(&mut find, &first), None);
    assert_eq!(find.destination(), Some(2));
    // Until then the last match stays, and Esc forgets about the next.
    assert_eq!(find.active(&first, &first.unified), Some((0, 1, 4)));
    find.hide();
    assert_eq!(find.destination(), None);
    find.step(false);
    see(&mut find, &first);
    assert_eq!(find.destination(), Some(2));
    find.turn_page(2);
    assert_eq!(find.text.position(), Some((2, 3)));
    assert_eq!(see(&mut find, &last), Some((1, 1, 0)));
    // Turning pages by hand changes nothing about the next match.
    find.turn_page(0);
    assert_eq!(see(&mut find, &first), None);
    find.step(false);
    assert_eq!(see(&mut find, &first), Some((0, 1, 0)));

    // Typing starts from where Find opened, on whichever page that was.
    let mut find = Find::default();
    find.show(Some("abc1".into()), None);
    see(&mut find, &first);
    find.turn_page(2);
    assert_eq!(see(&mut find, &last), Some((1, 1, 0)));
    find.pattern.query = "abc".into();
    find.search(find.text.from);
    see(&mut find, &last);
    assert_eq!(find.destination(), Some(0));
    Ok(())
}

#[test]
fn a_refresh_leaves_the_reader_where_they_are() {
    let t = Arc::new(Text::single("match\nsecond\nthird", "txt", 1));
    let mut find = Find::default();
    find.show(Some("match".into()), None);
    let see = |find: &mut Find, row| {
        settle(find, &t, false, Place { row, ..TOP });
        (find.reveal(&t, &t.unified), find.active(&t, &t.unified))
    };
    let at = Some((0, 1, 0));
    assert_eq!(see(&mut find, 2), (at, at));
    find.refresh();
    assert_eq!(see(&mut find, 0), (None, at));
    // The reader is elsewhere, so the only match is also the next one.
    find.refresh();
    assert_eq!(see(&mut find, 2), (None, None));
    find.step(false);
    assert_eq!(see(&mut find, 2), (at, at));
}

#[test]
fn ignored_spaces_keep_side_specific_search_and_original_lines() {
    use crate::document::{Comparison, Mode};
    let sides = ["a  b\r\nold\n   ".to_owned(), "ab\nnew\n\t".to_owned()];
    let t = Arc::new(Text::from_sides(
        &sides,
        Mode::Compare,
        Comparison::IgnoreSpace,
        Default::default(),
    ));
    assert_eq!(
        t.split.iter().map(|r| r.changed).collect::<Vec<_>>(),
        [false, true, false]
    );
    assert_eq!(t.lines[0][0].ending, "\r\n");
    assert_eq!(t.lines[1][2].raw, "\t");
    let pattern = Pattern {
        query: "a  b".into(),
        ..Pattern::default()
    };
    let hits = list(&pattern, &t, true);
    assert_eq!(hits.index.count(), 1);
    assert!(matches!(&hits.shown, Shown::Lines(_, lines) if lines[0].side == Some(0)));
    assert_eq!(list(&pattern, &t, false).index.count(), 0);
}

#[test]
fn find_uses_source_boundaries_across_rows_and_blocks() -> anyhow::Result<()> {
    use crate::{
        document::Mode,
        pages::{Book, Source},
    };
    let mut line = format!(
        "{}marker {}",
        "α".repeat(2047),
        "a".repeat(512 * 1024 - 4106)
    );
    line.push_str(" marker 🚀other");
    let tmp = tempfile::tempdir()?;
    std::fs::write(tmp.path().join("input"), &line)?;
    let book = Book::new(
        [None, Some(Source::disk(tmp.path(), "input")?)],
        Mode::Current,
        crate::document::Comparison::Same,
        false,
        0,
        Default::default(),
    )?;
    let t = Arc::new(book.page(0, || false)?);
    let next = book.page(1, || false)?;
    let mut find = Find::default();
    find.show(Some("marker".into()), Some(TOP));
    settle(&mut find, &t, false, TOP);
    assert_eq!(find.text.position(), Some((0, 2)));
    let hits = find.text.matches().unwrap();
    assert_eq!(hits.index.page_for(1), 0);
    assert_eq!(find.active(&t, &t.unified), Some((0, 1, 2047)));
    let mut spans = vec![];
    find.ranges(&t, 1, 1, 1, 0..usize::MAX, &mut spans);
    assert_eq!(spans, [(0, 4, true)]);
    find.step(false);
    settle(&mut find, &t, false, TOP);
    find.ranges(&next, 0, 1, 0, 0..usize::MAX, &mut spans);
    assert_eq!(spans, [(0, 2, true)]);
    let mut pattern = find.pattern.clone();
    pattern.word = true;
    assert_eq!(list(&pattern, &t, false).index.count(), 1);
    pattern.regex = true;
    pattern.word = false;
    for re in ["^|$", r"\b", "marker.*?other", "aaa", "other$", "^er"] {
        pattern.query = re.to_owned();
        let count = regex::Regex::new(re)?.find_iter(&line).count();
        let m = list(&pattern, &t, false);
        assert_eq!(m.index.count(), count, "{re}");
    }
    Ok(())
}

#[test]
fn a_page_out_of_view_counts_like_the_one_on_screen() -> anyhow::Result<()> {
    use crate::{
        document::{Comparison, Mode},
        pages::{Book, ROWS, Source},
    };
    // A line that moves inside a rewrite can end up in one row or in two.
    let page = |n: usize, old: bool| -> String {
        let name = if old { "before" } else { "after" };
        let mut lines: Vec<_> = (0..ROWS)
            .map(|i| match i % 97 {
                5 => format!("    let {name}_{n} = shared_call({i});"),
                40 if old => format!("shared {i}\tshared"),
                40 => format!("shared {i}  shared"),
                60..68 => format!("    {name}({}) shared", i * (n + 1)),
                _ => format!("same {n} {i}"),
            })
            .collect();
        if !old {
            lines[62..70].rotate_left(3);
        }
        lines.join("\n") + "\n"
    };
    let source = |old| {
        (0..4)
            .map(|n| page(n, old))
            .collect::<String>()
            .into_bytes()
    };
    for comparison in [Comparison::Exact, Comparison::IgnoreSpace] {
        let sides = [true, false].map(|old| Some(Source::bytes(source(old))));
        let info = Default::default();
        let book = Book::new(sides, Mode::Compare, comparison, false, 0, info)?;
        let last = Arc::new(book.page(usize::MAX, || false)?);
        for query in ["zzz", "after", "shared", "same", "^ ", "\\(1\\d*\\)|;$"] {
            for split in [false, true] {
                let pattern = Pattern {
                    query: query.into(),
                    regex: true,
                    ..Default::default()
                };
                let expression = pattern.compile().unwrap();
                let mut shown = 0;
                for i in 0..=last.page {
                    let text = book.page(i, || false)?;
                    let resume = Default::default();
                    let mut page = Walk::new(&expression, &text, 0, resume, &|| false)?;
                    page.run(&expression, &text, split, |_, _| false);
                    shown += page.count;
                }
                // The first scan has to find out what the second knows.
                for _ in 0..2 {
                    let found = list(&pattern, &last, split);
                    assert_eq!(found.index.count(), shown, "{query} {split}");
                }
            }
        }
    }
    Ok(())
}
