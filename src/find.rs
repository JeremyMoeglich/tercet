use crate::icons::Icon;
use crate::{
    document::{Row, Text},
    icons::Icons,
    jobs::Jobs,
    selection::{Selection, byte_at, columns},
    theme::{DIM, MINUS, label},
};
use eframe::egui::*;
use regex::RegexBuilder;
use std::{collections::BTreeMap, ops::Range, sync::Arc};

#[derive(Default, Clone)]
pub struct Pattern {
    pub query: String,
    case: bool,
    word: bool,
    regex: bool,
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

struct LineHits {
    row: usize,
    side: Option<usize>,
    first: usize,
    segment: Option<Box<Segment>>,
}
pub struct Matches {
    expression: regex::Regex,
    lines: Vec<LineHits>,
    count: usize,
    index: Arc<Index>,
    page: usize,
}
impl Pattern {
    pub fn scan(
        &self,
        t: &Text,
        split: bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Matches, String> {
        let pattern = if self.regex {
            self.query.clone()
        } else {
            regex::escape(&self.query)
        };
        let pattern = if self.word {
            format!(r"\b(?:{pattern})\b")
        } else {
            pattern
        };
        let expression = RegexBuilder::new(&pattern)
            .case_insensitive(!self.case)
            .build()
            .map_err(|e| e.to_string())?;
        let mut index = Index::default();
        let mut lines = vec![];
        let mut total = 0;
        if self.index.is_none()
            && let Some(book) = &t.book
        {
            let mut page = 0;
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
            expression,
            lines,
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
            // With ignored whitespace a context row can have different raw
            // text in its two panes. Unified always shows the target.
            let separate = r.changed
                || (split
                    && t.comparison == crate::document::Comparison::IgnoreSpace
                    && r.a
                        .zip(r.b)
                        .is_some_and(|(a, b)| t.lines[0][a].raw != t.lines[1][b].raw));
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
        let next = self
            .lines
            .partition_point(|h| (h.row, h.side.unwrap_or(side)) < (row, side));
        let Some(hit) = self.lines.get(next) else {
            return self
                .index
                .starts
                .get(self.page + 1)
                .copied()
                .filter(|&n| n < self.count)
                .unwrap_or(0);
        };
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
                self.expression
                    .find_iter(raw)
                    .take_while(|r| before(r.start(), r.end()))
                    .count()
            };
        }
        if i < self.count { i } else { 0 }
    }

    fn active(&self, index: usize) -> Option<&LineHits> {
        let n = self.lines.partition_point(|l| l.first <= index);
        self.lines.get(n.checked_sub(1)?)
    }
    fn on_line(&self, row: usize, side: usize) -> Option<&LineHits> {
        let n = self.lines.partition_point(|l| l.row < row);
        self.lines[n..]
            .iter()
            .take_while(|l| l.row == row)
            .find(|l| l.side.is_none_or(|s| s == side))
    }
}

#[derive(Default)]
pub struct Find {
    pattern: Pattern,
    pub open: bool,
    focus: bool,
    dirty: bool,
    pending: bool,
    error: Option<String>,
    results: Option<Matches>,
    current: usize,
    pub reveal: bool,
    refreshing: bool,
    requested: Option<usize>,
    origin: Option<Selection>,
}
impl Find {
    pub fn show(&mut self, seed: Option<String>, origin: Option<Selection>) {
        if self.open && origin.is_none() {
            self.focus = true;
            return;
        }
        if let Some(seed) = seed {
            self.pattern.query = seed;
            self.pattern.regex = false;
        }
        self.open = true;
        self.focus = true;
        self.invalidate();
        self.origin = origin;
    }
    pub fn close(&mut self) {
        self.open = false;
        self.invalidate();
    }
    pub fn hide(&mut self) {
        self.open = false;
        self.reveal = false;
    }
    pub fn has_matches(&self) -> bool {
        self.results.as_ref().is_some_and(|m| m.count > 0)
    }
    pub fn step(&mut self, back: bool) {
        let Some(m) = self.results.as_ref() else {
            if !self.open {
                self.show(None, None);
            }
            return;
        };
        self.open = true;
        self.origin = None;
        if m.count > 0 {
            self.current = if back {
                (self.current + m.count - 1) % m.count
            } else {
                (self.current + 1) % m.count
            };
            self.reveal = true;
        }
    }
    pub fn invalidate(&mut self) {
        self.origin = None;
        self.reset_query();
    }
    fn reset_query(&mut self) {
        self.refreshing = false;
        self.pattern.index = None;
        self.requested = None;
        self.dirty = true;
        self.results = None;
        self.error = None;
        self.reveal = false;
    }
    pub fn refresh(&mut self) {
        self.invalidate();
        self.refreshing = true;
    }
    pub fn turn_page(&mut self, page: usize) {
        self.origin = None;
        if let Some(matches) = self.results.take() {
            if matches.page_for(self.current) == page {
                self.requested = Some(self.current);
            }
            self.pattern.index = Some(matches.index);
            self.dirty = true;
        } else {
            self.invalidate();
        }
    }
    pub fn destination(&self) -> Option<usize> {
        let m = self.results.as_ref()?;
        let page = m.page_for(self.current);
        (self.reveal && m.page != page).then_some(page)
    }
    pub fn receive(&mut self, result: Result<Matches, String>, t: &Text, rows: &[Row], top: usize) {
        if self.dirty || !self.open {
            return;
        }
        self.pending = false;
        match result {
            Ok(m) => {
                self.reveal = !self.refreshing
                    && m.count != 0
                    && (self.pattern.index.is_none() || self.requested.is_some());
                self.refreshing = false;
                self.current = self
                    .requested
                    .take()
                    .unwrap_or_else(|| m.first_from(t, rows, self.origin, top));
                self.results = Some(m);
            }
            Err(e) => self.error = Some(e),
        }
    }
    pub fn active(&self, t: &Text, rows: &[Row]) -> Option<(usize, usize, usize)> {
        let m = self.results.as_ref()?;
        if m.page != t.page || m.page_for(self.current) != t.page {
            return None;
        }
        let hit = m.active(self.current)?;
        let row = rows[hit.row];
        let side = hit.side.unwrap_or(row.side());
        let raw = &t.lines[side][row.line(side)?].raw;
        let i = self.current - hit.first;
        let pos = if let Some(part) = &hit.segment {
            part.hits.get(i)?.start as usize
        } else {
            m.expression.find_iter(raw).nth(i)?.start()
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
        let raw = &t.lines[side][n].raw;
        let matched = if t.page == m.page {
            let Some(line) = m.on_line(row, side) else {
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
            for (i, hit) in m.expression.find_iter(raw).enumerate() {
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
    pub fn bar(&mut self, ui: &mut Ui, icons: &Icons, jobs: &mut Jobs, t: &Arc<Text>, split: bool) {
        ui.horizontal(|ui| {
            ui.add_space(10.);
            ui.spacing_mut().item_spacing.x = 3.;
            let width = (ui.available_width() - 329.).clamp(60., 360.);
            let enter = ui.input(|i| {
                i.events.iter().find_map(|e| match e {
                    Event::Key {
                        key: Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some(modifiers.shift),
                    _ => None,
                })
            });
            let edit = TextEdit::singleline(&mut self.pattern.query)
                .desired_width(width)
                .hint_text("Find in file")
                .return_key(None)
                .margin(Margin::symmetric(8, 5));
            let res = crate::theme::search_field(ui, edit, std::mem::take(&mut self.focus));
            let mut changed = res.changed();
            for (flag, icon, title) in [
                (&mut self.pattern.case, Icon::CaseSensitive, "Match case"),
                (&mut self.pattern.word, Icon::WholeWord, "Match whole words"),
                (&mut self.pattern.regex, Icon::Regex, "Regular expression"),
            ] {
                if icons
                    .button(ui, icon, "", *flag)
                    .on_hover_text(title)
                    .clicked()
                {
                    *flag = !*flag;
                    changed = true;
                    res.request_focus();
                }
            }
            if changed {
                self.reset_query();
            }
            if self.dirty {
                self.pending = !self.pattern.query.is_empty();
                jobs.find(t.clone(), split, self.pattern.clone());
                self.dirty = false;
            }
            let count = self.results.as_ref().map_or(0, |m| m.count);
            let status = if self.error.is_some() {
                "Search failed".to_owned()
            } else if self.pending {
                "Searching…".to_owned()
            } else if count > 0 {
                format!("{} of {count}", self.current + 1)
            } else if self.pattern.query.is_empty() {
                String::new()
            } else {
                "No results".to_owned()
            };
            let info = ui.add_sized(
                [100., 27.],
                Label::new(label(
                    status,
                    if self.error.is_some() { MINUS } else { DIM },
                ))
                .truncate(),
            );
            if let Some(error) = &self.error {
                info.on_hover_text(error);
            }
            let enter = enter.filter(|_| res.has_focus());
            let prev = icons
                .button(ui, Icon::ArrowUp, "", false)
                .on_hover_text("Previous match   Shift+Enter or Shift+F3")
                .clicked();
            let next = icons
                .button(ui, Icon::ArrowDown, "", false)
                .on_hover_text("Next match   Enter or F3")
                .clicked();
            if enter.is_some() || prev || next {
                self.step(prev || enter == Some(true));
                res.request_focus();
                ui.ctx().request_repaint();
            }
            if icons
                .button(ui, Icon::X, "", false)
                .on_hover_text("Close   Esc")
                .clicked()
            {
                jobs.cancel_find();
                self.hide();
            }
        });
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
    assert_eq!(
        m.on_line(0, 0).map(|l| l.first),
        m.on_line(0, 1).map(|l| l.first)
    );
    assert_eq!(m.on_line(1, 0).map(|l| l.first), Some(2));
    assert_eq!(m.on_line(1, 1).map(|l| l.first), Some(3));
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
    f.step(false);
    assert_eq!(f.active(&t, &t.split), Some((1, 0, 0)));
    p.word = true;
    let words = Text::new("", "cat. cat5 5cat _cat catç Cat", "txt");
    assert_eq!(p.scan(&words, false, || false).unwrap().count, 2);
    p.case = true;
    assert_eq!(p.scan(&t, false, || false).unwrap().count, 2);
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
    let src = Source::open(dir.path(), None, "input")?;
    let book = Book::new(
        [None, Some(src)],
        Mode::Current,
        Default::default(),
        false,
        0,
        Default::default(),
    )?;
    let first = book.page(0, || false)?;
    let mut pattern = Pattern {
        query: "abc".into(),
        ..Default::default()
    };
    let hits = pattern.scan(&first, false, || false).unwrap();
    assert_eq!(hits.count, 3);
    assert_eq!(hits.page_for(1), 0);
    assert_eq!(hits.page_for(2), 2);
    pattern.index = Some(hits.index);
    let last = book.page(2, || false)?;
    let next = pattern.scan(&last, false, || false).unwrap();
    assert_eq!(next.on_line(1, 1).map(|l| l.first), Some(2));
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
        assert_eq!(find.reveal, reveal);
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
    assert_eq!(hits.lines[0].side, Some(0));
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
        [None, Some(Source::open(tmp.path(), None, "input")?)],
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
    find.step(false);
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
