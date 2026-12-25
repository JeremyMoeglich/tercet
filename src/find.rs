mod finder;
mod hex;
pub use finder::{Finder, Found, scan};
pub use hex::seed;

use crate::{
    document::{Row, Text},
    icons::{Icon, Icons},
    jobs::Jobs,
    keys,
    selection::{Selection, byte_at, columns},
    theme::{DIM, MINUS, PANEL, label, measure},
};
use eframe::egui::*;
use regex::RegexBuilder;
use std::{collections::BTreeMap, ops::Range, sync::Arc};

#[derive(Default, Clone)]
pub struct Pattern {
    pub query: String,
    pub case: bool,
    pub word: bool,
    pub regex: bool,
    index: Option<Arc<Index>>,
}

#[derive(Default)]
struct Index {
    starts: Vec<usize>,
    // Only physical lines split between blocks need additional state.
    continued: BTreeMap<usize, [Resume; 2]>,
}

#[derive(Default, Copy, Clone)]
struct Resume {
    previous: Option<char>,
    skip: usize,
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
    expression: &regex::Regex,
    resume: &mut Resume,
    cancel: &impl Fn() -> bool,
) -> Result<BTreeMap<usize, Segment>, String> {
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
            t.book
                .as_ref()
                .unwrap()
                .line_tail(side, t.page, cancel)
                .map_err(|e| e.to_string())?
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
        if !text.is_char_boundary(at) {
            return Err("File changed during search".into());
        }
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
                if segment.hits.len().is_multiple_of(1024) && cancel() {
                    return Err("Cancelled".into());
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
    let rows = if split { &t.split } else { &t.unified };
    let rows = rows.iter().filter(|row| apart(t, split, row));
    rows.filter_map(|row| row.a).collect()
}

struct LineHits {
    row: usize,
    side: Option<usize>,
    first: usize,
    segment: Option<Box<Segment>>,
}
// The matches on the page on screen.
enum Shown {
    Lines(regex::Regex, Vec<LineHits>),
    Bytes(hex::Hits),
}
pub struct Matches {
    shown: Shown,
    count: usize,
    index: Arc<Index>,
    page: usize,
}
impl Pattern {
    fn expression(&self) -> String {
        let pattern = if self.regex {
            self.query.clone()
        } else {
            regex::escape(&self.query)
        };
        if self.word {
            crate::search::whole_word(&pattern)
        } else {
            pattern
        }
    }

    pub fn compile(&self) -> Result<regex::Regex, String> {
        RegexBuilder::new(&self.expression())
            .case_insensitive(!self.case)
            .build()
            .map_err(|e| e.to_string())
    }

    pub fn scan(
        &self,
        t: &Text,
        split: bool,
        cancel: impl Fn() -> bool + Sync,
    ) -> Result<Matches, String> {
        if let Some(book) = t.book.as_ref().filter(|b| b.hex) {
            return hex::scan(self, t, book, split, cancel).map_err(|e| e.to_string());
        }
        let expression = self.compile()?;
        let mut index = Index::default();
        let mut lines = vec![];
        let mut total = 0;
        if self.index.is_none()
            && let Some(book) = &t.book
        {
            // A plain literal cannot cross a line ending. Regex anchors and
            // empty matches must see each line alone.
            let count = |data: &str| {
                let count = |s: &str| expression.find_iter(s).count();
                if self.regex || self.query.contains(['\r', '\n']) {
                    data.lines().map(count).sum()
                } else {
                    count(data)
                }
            };
            let mut page = 0;
            let mut learned = 0;
            let mut buf = Default::default();
            let mut resume = [Resume::default(); 2];
            loop {
                if cancel() {
                    return Err("Cancelled".into());
                }
                let (n, done) = book.count().map_err(|e| e.to_string())?;
                if page >= n {
                    if done {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                index.starts.push(total);
                if resume.iter().any(|r| r.previous.is_some()) {
                    index.continued.insert(page, resume);
                } else if page != t.page {
                    let mut tally = || {
                        let found = book.tally(page, split, &mut buf, count);
                        found.map_err(|e| e.to_string())
                    };
                    let mut found = tally()?;
                    if found.is_none() && page >= learned {
                        learned = n.min(page + 8);
                        book.learn(page..learned, split, |t| older(t, split), &cancel);
                        found = tally()?;
                    }
                    if let Some(found) = found {
                        total += found;
                        page += 1;
                        continue;
                    }
                }
                let other;
                let text = if page == t.page {
                    t
                } else {
                    other = book.page(page, &cancel).map_err(|e| e.to_string())?;
                    &other
                };
                let (local, count) =
                    Self::local(&expression, text, split, total, &mut resume, &cancel)?;
                total = count;
                if page == t.page {
                    lines = local;
                }
                page += 1;
            }
            index.starts.push(total);
        } else {
            let cached = self.index.as_deref().unwrap_or(&index);
            let mut resume = cached.continued.get(&t.page).copied().unwrap_or_default();
            let first = cached.starts.get(t.page).copied().unwrap_or(0);
            (lines, total) = Self::local(&expression, t, split, first, &mut resume, &cancel)?;
        }
        let index = self.index.clone().unwrap_or_else(|| Arc::new(index));
        Ok(Matches {
            shown: Shown::Lines(expression, lines),
            count: index.starts.last().copied().unwrap_or(total),
            index,
            page: t.page,
        })
    }
    fn local(
        expression: &regex::Regex,
        t: &Text,
        split: bool,
        start: usize,
        resume: &mut [Resume; 2],
        cancel: &impl Fn() -> bool,
    ) -> Result<(Vec<LineHits>, usize), String> {
        let mut pieces = [
            segments(t, 0, expression, &mut resume[0], cancel)?,
            segments(t, 1, expression, &mut resume[1], cancel)?,
        ];
        let rows = if split { &t.split } else { &t.unified };
        let mut lines = vec![];
        let mut count = start;
        for (row, r) in rows.iter().enumerate() {
            if cancel() {
                break;
            }
            let separate = apart(t, split, r);
            for (side, n) in [r.a, r.b].into_iter().enumerate() {
                let Some(n) = n else { continue };
                if side == 0 && !separate && r.b.is_some() {
                    continue;
                }
                let first = count;
                let mut segment = pieces[side].remove(&n);
                if let Some(part) = &mut segment {
                    part.id = resume[side].id;
                    count += part.hits.len();
                } else {
                    for _ in expression.find_iter(&t.lines[side][n].raw) {
                        count += 1;
                        if count.is_multiple_of(1024) && cancel() {
                            return Err("Cancelled".into());
                        }
                    }
                }
                if count > first {
                    resume[side].id = count - 1;
                    if !separate {
                        resume[0].id = count - 1;
                    }
                }
                if count > first || segment.as_ref().is_some_and(|s| s.leading > 0) {
                    lines.push(LineHits {
                        row,
                        side: separate.then_some(side),
                        first,
                        segment: segment.map(Box::new),
                    });
                }
            }
        }
        Ok((lines, count))
    }
}

impl Matches {
    fn page_for(&self, index: usize) -> usize {
        self.index
            .starts
            .partition_point(|&start| start <= index)
            .saturating_sub(1)
    }
    // Start with the occurrence at the selection, including a later one
    // on the same line. Without a caret, use the top of the viewport.
    fn first_from(&self, t: &Text, rows: &[Row], origin: Option<Selection>, top: usize) -> usize {
        let ((row, col), side) = origin
            .filter(|s| s.head_page == self.page && s.anchor_page == self.page)
            .and_then(|s| {
                let p = s.anchor.min(s.head);
                Some((p, s.pane.unwrap_or(rows.get(p.0)?.side())))
            })
            .unwrap_or(((top, 0), 0));
        let here = match &self.shown {
            Shown::Lines(expression, lines) => {
                first_in_lines(t, rows, expression, lines, (row, side, col))
            }
            Shown::Bytes(hits) => hits.first_from(t, rows, (row, col)),
        };
        here.or_else(|| self.index.starts.get(self.page + 1).copied())
            .filter(|&n| n < self.count)
            .unwrap_or(0)
    }

    fn active_row(&self, index: usize) -> Option<usize> {
        match &self.shown {
            Shown::Lines(_, lines) => active_line(lines, index).map(|l| l.row),
            Shown::Bytes(hits) => hits.active(index).map(|h| h.0),
        }
    }
}

fn first_in_lines(
    t: &Text,
    rows: &[Row],
    expression: &regex::Regex,
    lines: &[LineHits],
    (row, side, col): (usize, usize, usize),
) -> Option<usize> {
    let next = lines.partition_point(|h| (h.row, h.side.unwrap_or(side)) < (row, side));
    let hit = lines.get(next)?;
    let mut i = hit.first;
    if col > 0
        && hit.row == row
        && hit.side.is_none_or(|s| s == side)
        && let Some(n) = rows[row].line(side)
    {
        let raw = &t.lines[side][n].raw;
        let at = byte_at(raw, col);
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

#[derive(Default, Clone, Copy)]
enum Start {
    #[default]
    Top,
    At(Selection),
    Match(usize),
    KeepScroll,
}

#[derive(Default, PartialEq)]
enum History {
    #[default]
    Initial,
    InFile,
    FromResults,
}

#[derive(Default)]
pub struct Find {
    history: History,
    pattern: Pattern,
    pub open: bool,
    focus: bool,
    dirty: bool,
    // Net next/previous steps while this query is running.
    pending: Option<isize>,
    error: Option<String>,
    results: Option<Matches>,
    // Keep the displayed match until a jump to another block arrives.
    // Escape can discard the target without skipping a result on the next F3.
    current: usize,
    target: Option<usize>,
    start: Start,
}
impl Find {
    pub fn show(&mut self, seed: Option<String>, origin: Option<Selection>) {
        if self.open && seed.is_none() && origin.is_none() {
            self.focus = true;
            return;
        }
        if let Some(seed) = seed {
            self.pattern.query = seed;
            self.pattern.regex = false;
        }
        self.open = true;
        self.focus = true;
        self.history = History::Initial;
        self.reset(origin.map_or(Start::Top, Start::At));
    }
    pub fn follow_result(
        &mut self,
        query: &str,
        options: &crate::search::Options,
        origin: Option<Selection>,
    ) {
        self.show(Some(query.to_owned()), origin);
        self.history = History::FromResults;
        self.pattern.case = options.case;
        self.pattern.word = options.word;
        self.pattern.regex = options.kind == crate::search::Kind::Regex;
    }
    // Only the first jump away earns a Back entry. A failed search,
    // a selection finding itself, or a refresh hasn't moved the reader.
    pub fn first_jump(&mut self, t: &Text, rows: &[Row], focus: Option<usize>) -> bool {
        if self.history != History::Initial || self.target.is_none() {
            return false;
        }
        if self.destination().is_none()
            && let Some((row, _, column)) = self.active(t, rows)
            && Some(row) == focus
            && match self.start {
                Start::At(s) => {
                    let (at, start) = s.anchor.min(s.head);
                    // A byte is shown twice, as digits and as a character.
                    at == row
                        && (start == column
                            || t.is_hex() && hex::byte_at(0, start) == hex::byte_at(0, column))
                }
                _ => column == 0,
            }
        {
            return false;
        }
        self.history = History::InFile;
        true
    }

    /// Like `first_jump`, once a viewer has gone to the match.
    pub fn first_move(&mut self, moved: bool) -> bool {
        let first = self.target.take().is_some() && moved && self.history == History::Initial;
        if first {
            self.history = History::InFile;
        }
        first
    }

    pub fn following_result(&self, focus: Option<usize>) -> bool {
        self.history == History::FromResults
            && self
                .results
                .as_ref()
                .and_then(|m| m.active_row(self.current))
                .is_some_and(|row| Some(row) == focus)
    }

    pub fn close(&mut self) {
        self.history = History::Initial;
        self.open = false;
        self.invalidate();
    }
    pub fn hide(&mut self) {
        self.open = false;
        self.pending = None;
        self.target = None;
    }
    pub fn open_pattern(&self) -> Option<&Pattern> {
        (self.open && !self.pattern.query.is_empty()).then_some(&self.pattern)
    }
    pub fn has_matches(&self) -> bool {
        self.results.as_ref().is_some_and(|m| m.count > 0)
    }
    /// A viewer `found` matches of its own.
    pub fn step(&mut self, back: bool, found: bool) {
        let known = self.results.is_some() || found && !self.dirty;
        if !self.open && !known {
            self.show(None, None);
            return;
        }
        self.open = true;
        let delta = if back { -1 } else { 1 };
        if self.results.is_some() {
            self.advance(delta);
        } else if !self.pattern.query.is_empty() {
            *self.pending.get_or_insert(0) += delta;
        }
    }

    fn advance(&mut self, steps: isize) {
        if let Some(m) = &self.results
            && m.count > 0
        {
            let from = self.target.unwrap_or(self.current);
            let next = (from as isize + steps).rem_euclid(m.count as isize) as usize;
            self.target = Some(next);
            if m.page_for(next) == m.page {
                self.current = next;
            }
            self.start = Start::Top;
        }
    }

    pub fn invalidate(&mut self) {
        self.reset(Start::Top);
    }
    fn reset(&mut self, start: Start) {
        self.start = start;
        self.pattern.index = None;
        self.dirty = true;
        self.pending = (self.open && !self.pattern.query.is_empty()).then_some(0);
        self.results = None;
        self.error = None;
        self.target = None;
    }
    pub fn refresh(&mut self) {
        self.reset(Start::KeepScroll);
    }
    pub fn turn_page(&mut self, page: usize) {
        let start = if let Some(target) = self.target
            && self.destination() == Some(page)
        {
            Start::Match(target)
        } else {
            Start::KeepScroll
        };
        let index = self.results.take().map(|matches| matches.index);
        self.reset(start);
        self.pattern.index = index;
    }
    pub fn destination(&self) -> Option<usize> {
        let m = self.results.as_ref()?;
        let page = m.page_for(self.target?);
        (m.page != page).then_some(page)
    }
    pub fn reveal(&mut self) -> bool {
        self.destination().is_none() && self.target.take().is_some()
    }
    pub fn receive(&mut self, result: Result<Matches, String>, t: &Text, rows: &[Row], top: usize) {
        if self.dirty || !self.open {
            return;
        }
        let steps = self.pending.take().unwrap_or_default();
        match result {
            Ok(m) => {
                self.current = match self.start {
                    Start::Match(index) => index,
                    Start::At(s) => m.first_from(t, rows, Some(s), top),
                    _ => m.first_from(t, rows, None, top),
                };
                self.target = (m.count > 0 && !matches!(self.start, Start::KeepScroll))
                    .then_some(self.current);
                self.results = Some(m);
                if steps != 0 {
                    self.advance(steps);
                }
            }
            Err(e) => self.error = Some(e),
        }
    }
    pub fn active(&self, t: &Text, rows: &[Row]) -> Option<(usize, usize, usize)> {
        let m = self.results.as_ref()?;
        if m.page != t.page || m.page_for(self.current) != t.page {
            return None;
        }
        let (expression, hit) = match &m.shown {
            Shown::Lines(expression, lines) => (expression, active_line(lines, self.current)?),
            Shown::Bytes(hits) => return hits.active(self.current),
        };
        let row = rows[hit.row];
        let side = hit.side.unwrap_or(row.side());
        let raw = &t.lines[side][row.line(side)?].raw;
        let i = self.current - hit.first;
        let pos = if let Some(part) = &hit.segment {
            part.hits.get(i)?.start as usize
        } else {
            expression.find_iter(raw).nth(i)?.start()
        };
        Some((hit.row, side, columns(&raw[..pos])))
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
        let Some(m) = &self.results else { return };
        let (expression, lines) = match &m.shown {
            Shown::Lines(expression, lines) => (expression, lines),
            Shown::Bytes(hits) => return hits.ranges(t, row, side, n, self.current, spans),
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
                paint(0, segment.leading as usize, segment.id == self.current);
            }
            for (i, h) in segment.hits.iter().enumerate() {
                if h.start as usize > visible.end {
                    break;
                }
                paint(
                    h.start as usize,
                    h.end as usize,
                    line.first + i == self.current,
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
                    paint(0, skip, sides[side].id == self.current);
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
                    matched.is_some_and(|l| l.first + i == self.current),
                );
            }
        }
    }
    fn position(&self) -> Option<(usize, usize)> {
        self.results
            .as_ref()
            .map(|m| (self.target.unwrap_or(self.current), m.count))
    }

    /// Where the query is on screen.
    pub fn field_rect(&self, ctx: &Context) -> Option<Rect> {
        let field = self.open.then(|| ctx.read_response(field()))?;
        field.map(|field| field.rect)
    }

    /// The options apply to every viewer, and so does the query.
    fn field(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        hint: &'static str,
        position: Option<(usize, usize)>,
    ) -> Option<Input> {
        if !self.open {
            return None;
        }
        let mut close = false;
        // Below the text, which then stays where it is.
        let bar = Panel::bottom("find")
            .exact_size(37.)
            .frame(Frame::new().fill(PANEL));
        let input = bar.show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(10.);
                // Reserve enough room for both numbers even when stepping backwards.
                let count = position.map_or(0, |(_, count)| count);
                let counter = measure(ui, &format!("{count} of {count}")) + 4.;
                // Without room for the switches, only those that are on show.
                // Their keys always work.
                let roomy = ui.available_width() > 380.;
                let button = if ui.available_width() < 660. {
                    ui.spacing_mut().button_padding.x = 5.;
                    28.
                } else {
                    34.
                };
                ui.spacing_mut().item_spacing.x = 3.;
                let p = &self.pattern;
                let shown = [p.case, p.word, p.regex].map(|on| on || roomy);
                let buttons = 3 + shown.iter().filter(|shown| **shown).count();
                let controls = buttons as f32 * (button + ui.spacing().item_spacing.x)
                    + 2. * ui.spacing().item_spacing.x;
                let room = ui.available_width() - controls;
                let counter = if room < counter + 60. {
                    0.
                } else {
                    counter.max((room - 60.).min(100.))
                };
                let width = (room - counter).min(360.);
                let edit = TextEdit::singleline(&mut self.pattern.query)
                    .id(field())
                    .desired_width(width)
                    .hint_text(hint)
                    .return_key(None)
                    .margin(Margin::symmetric(8, 5));
                let focus = std::mem::take(&mut self.focus);
                let res = crate::theme::search_field(ui, edit, focus);
                let mut changed = res.changed();
                let toggles = [
                    (&mut self.pattern.case, Toggle::CASE),
                    (&mut self.pattern.word, Toggle::WORD),
                    (&mut self.pattern.regex, Toggle::REGEX),
                ];
                for ((on, toggle), shown) in toggles.into_iter().zip(shown) {
                    let mut switched = res.has_focus() && toggle.typed(ui, on);
                    switched |= shown && toggle.show(ui, icons, on);
                    if switched {
                        changed = true;
                        res.request_focus();
                    }
                }
                let (_, counter) = ui.allocate_space(vec2(counter, 27.));
                let mut step = ui.input(keys::find_step).filter(|_| res.has_focus());
                for (icon, back, tip) in [
                    (
                        Icon::ChevronUp,
                        true,
                        "Previous match   Shift+Enter or Shift+F3",
                    ),
                    (Icon::ChevronDown, false, "Next match   Enter or F3"),
                ] {
                    if icons
                        .button(ui, icon, "", false)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        step = Some(back);
                    }
                }
                if step.is_some() {
                    res.request_focus();
                    ui.ctx().request_repaint();
                }
                close = icons
                    .button(ui, Icon::X, "", false)
                    .on_hover_text("Close   Esc")
                    .clicked();
                Input {
                    counter,
                    changed,
                    step,
                }
            })
        });
        let input = input.inner.inner;
        if close {
            self.hide();
            return None;
        }
        if input.changed {
            if self.history == History::FromResults {
                self.history = History::Initial;
            }
            self.reset(match self.start {
                Start::At(s) => Start::At(s),
                _ => Start::Top,
            });
        }
        Some(input)
    }

    pub fn bar(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        jobs: &Jobs,
        t: &Arc<Text>,
        split: bool,
        top: usize,
    ) {
        let hint = if t.is_hex() {
            "Find text or hex bytes"
        } else {
            "Find in file"
        };
        let Some(input) = self.field(ui, icons, hint, self.position()) else {
            jobs.cancel_find();
            return;
        };
        if self.dirty {
            self.dirty = false;
            let rows = if split { &t.split } else { &t.unified };
            // Only a short literal over bounded, resident text is safe
            // here. Paging, regex compilation and larger scans stay off the UI.
            if !self.pattern.query.is_empty()
                && self.pattern.query.len() <= 16
                && !self.pattern.regex
                && !self.pattern.word
                && t.book.is_none()
                && rows.len() <= 256
                && t.lines.iter().flatten().map(|l| l.raw.len()).sum::<usize>() <= 8192
            {
                jobs.cancel_find();
                self.receive(self.pattern.scan(t, split, || false), t, rows, top);
            } else {
                jobs.find(t.clone(), split, self.pattern.clone());
            }
        }
        if let Some(back) = input.step {
            self.step(back, false);
        }
        if !self.pattern.query.is_empty() {
            input.status(ui, self.position(), false, self.error.as_deref());
        }
    }
}

/// A switch beside what to find, with a key that works while typing.
pub struct Toggle {
    icon: Icon,
    name: &'static str,
    key: KeyboardShortcut,
}

impl Toggle {
    pub const CASE: Self = Self::new(Icon::CaseSensitive, "Match case", keys::MATCH_CASE);
    pub const WORD: Self = Self::new(Icon::WholeWord, "Match whole words", keys::WHOLE_WORD);
    pub const REGEX: Self = Self::new(Icon::Regex, "Regular expression", keys::REGEX);

    const fn new(icon: Icon, name: &'static str, key: KeyboardShortcut) -> Self {
        Self { icon, name, key }
    }

    /// Returns whether it was switched.
    pub fn show(&self, ui: &mut Ui, icons: &Icons, on: &mut bool) -> bool {
        let key = ui.ctx().format_shortcut(&self.key);
        let clicked = icons
            .button(ui, self.icon, "", *on)
            .on_hover_text(format!("{}   {key}", self.name))
            .clicked();
        *on ^= clicked;
        clicked
    }

    /// The same with its key.
    pub fn typed(&self, ui: &Ui, on: &mut bool) -> bool {
        let typed = ui.input_mut(|i| keys::consume(i, self.key));
        *on ^= typed;
        typed
    }
}

fn field() -> Id {
    Id::unique("find")
}

pub fn typing(ctx: &Context) -> bool {
    ctx.memory(|m| m.has_focus(field()))
}

struct Input {
    changed: bool,
    step: Option<bool>,
    counter: Rect,
}

impl Input {
    // The match under the cursor and the count must refer to the same keystroke.
    fn status(
        &self,
        ui: &mut Ui,
        position: Option<(usize, usize)>,
        more: bool,
        error: Option<&str>,
    ) {
        if self.counter.width() == 0. {
            return;
        }
        let status = match position {
            _ if error.is_some() => "Search failed".into(),
            None => "Searching…".into(),
            Some((_, 0)) => "No results".into(),
            Some((i, count)) => format!("{} of {count}{}", i + 1, if more { "+" } else { "" }),
        };
        let info = ui.place(
            self.counter,
            Label::new(label(status, if error.is_some() { MINUS } else { DIM })).truncate(),
        );
        if let Some(error) = error {
            info.on_hover_text(error);
        }
    }
}

#[test]
fn occurrences_context_and_unicode_columns() {
    let t = Text::new("\tβ cat Cat\nCAT", "\tβ cat Cat\ncat", "txt");
    let mut p = Pattern {
        query: "cat".into(),
        ..Default::default()
    };
    let m = p.scan(&t, true, || false).unwrap();
    assert_eq!(m.count, 4);
    let Shown::Lines(_, lines) = &m.shown else {
        unreachable!()
    };
    let first = |row, side| on_line(lines, row, side).map(|l| l.first);
    assert_eq!(first(0, 0), first(0, 1));
    assert_eq!(first(1, 0), Some(2));
    assert_eq!(first(1, 1), Some(3));
    let at = |row, side, col| {
        let origin = Selection::caret(0, Some(side), (row, col));
        m.first_from(&t, &t.split, Some(origin), 0)
    };
    assert_eq!(at(0, 0, 10), 1);
    assert_eq!(at(1, 1, 0), 3);
    let mut f = Find {
        open: true,
        results: Some(m),
        current: 1,
        ..Default::default()
    };
    let mut spans = vec![];
    f.ranges(&t, 0, 1, 0, 0..usize::MAX, &mut spans);
    assert_eq!(spans, [(6, 9, false), (10, 13, true)]);
    assert_eq!(f.active(&t, &t.split), Some((0, 1, 10)));
    f.hide();
    f.ranges(&t, 0, 1, 0, 0..usize::MAX, &mut spans);
    assert!(spans.is_empty());
    f.step(false, false);
    assert_eq!(f.active(&t, &t.split), Some((1, 0, 0)));
    p.word = true;
    let words = Text::new("", "cat. cat5 5cat _cat catç Cat", "txt");
    assert_eq!(p.scan(&words, false, || false).unwrap().count, 2);
    p.case = true;
    assert_eq!(p.scan(&t, false, || false).unwrap().count, 2);
    p.query = "cat()".into();
    let calls = Text::new("", "cat() xcat() cat()x .cat();", "txt");
    assert_eq!(p.scan(&calls, false, || false).unwrap().count, 2);
    p.regex = true;
    p.query = "[cC]at".into();
    assert_eq!(p.scan(&t, false, || false).unwrap().count, 3);
    p.query = "[".into();
    assert!(p.scan(&t, false, || false).is_err());
}

#[test]
fn matches_across_blocks_keep_global_indices() -> anyhow::Result<()> {
    use crate::{
        document::Mode,
        pages::{Book, ROWS, Source},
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
    let first = book.page(0, || false)?;
    let mut find = Find::default();
    find.show(Some("abc".into()), None);
    let resolve = |find: &mut Find, t: &Text| {
        find.dirty = false;
        find.receive(find.pattern.scan(t, false, || false), t, &t.unified, 0);
    };
    find.step(false, false);
    resolve(&mut find, &first);
    assert_eq!(find.active(&first, &first.unified), Some((0, 1, 4)));
    find.step(false, false);
    assert_eq!(find.destination(), Some(2));
    find.hide();
    assert_eq!(find.destination(), None);
    find.step(false, false);
    assert_eq!(find.destination(), Some(2));
    let last = book.page(2, || false)?;
    find.turn_page(2);
    resolve(&mut find, &last);
    assert_eq!(find.active(&last, &last.unified), Some((1, 1, 0)));
    find.step(false, false);
    assert_eq!(find.destination(), Some(0));
    Ok(())
}

#[test]
fn refreshing_matches_does_not_scroll_to_a_distant_result() {
    let t = Text::single("match\nsecond\nthird", "txt", 1);
    let mut find = Find::default();
    find.show(Some("match".into()), None);
    for reveal in [true, false, true] {
        if reveal {
            find.invalidate();
        } else {
            find.refresh();
        }
        find.dirty = false;
        find.receive(find.pattern.scan(&t, false, || false), &t, &t.unified, 2);
        assert_eq!(find.reveal(), reveal);
        assert_eq!(find.active(&t, &t.unified), Some((0, 1, 0)));
    }
}

#[test]
fn ignored_spaces_keep_side_specific_search_and_original_lines() {
    use crate::document::{Comparison, Mode};
    let sides = ["a  b\r\nold\n   ".to_owned(), "ab\nnew\n\t".to_owned()];
    let t = Text::from_sides(
        &sides,
        Mode::Compare,
        Comparison::IgnoreSpace,
        Default::default(),
    );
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
    let hits = pattern.scan(&t, true, || false).unwrap();
    assert_eq!(hits.count, 1);
    assert!(matches!(&hits.shown, Shown::Lines(_, lines) if lines[0].side == Some(0)));
    assert_eq!(pattern.scan(&t, false, || false).unwrap().count, 0);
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
    let t = book.page(0, || false)?;
    let next = book.page(1, || false)?;
    let mut pattern = Pattern {
        query: "marker".into(),
        ..Default::default()
    };
    let hits = pattern.scan(&t, false, || false).unwrap();
    assert_eq!(hits.count, 2);
    assert_eq!(hits.page_for(1), 0);
    let mut find = Find {
        open: true,
        results: Some(hits),
        ..Default::default()
    };
    assert_eq!(find.active(&t, &t.unified), Some((0, 1, 2047)));
    let mut spans = vec![];
    find.ranges(&t, 1, 1, 1, 0..usize::MAX, &mut spans);
    assert_eq!(spans, [(0, 4, true)]);
    find.step(false, false);
    find.ranges(&next, 0, 1, 0, 0..usize::MAX, &mut spans);
    assert_eq!(spans, [(0, 2, true)]);
    pattern.word = true;
    assert_eq!(pattern.scan(&t, false, || false).unwrap().count, 1);
    pattern.regex = true;
    pattern.word = false;
    for re in ["^|$", r"\b", "marker.*?other", "aaa", "other$", "^er"] {
        pattern.query = re.to_owned();
        let count = regex::Regex::new(re)?.find_iter(&line).count();
        let m = pattern.scan(&t, false, || false).unwrap();
        assert_eq!(m.count, count, "{re}");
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
        let last = book.page(usize::MAX, || false)?;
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
                    let mut resume = Default::default();
                    let page = Pattern::local(&expression, &text, split, 0, &mut resume, &|| false);
                    shown += page.unwrap().1;
                }
                // The first scan has to find out what the second knows.
                for _ in 0..2 {
                    let found = pattern.scan(&last, split, || false).unwrap();
                    assert_eq!(found.count, shown, "{query} {split}");
                }
            }
        }
    }
    Ok(())
}
