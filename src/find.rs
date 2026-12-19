use crate::{
    document::Text,
    icons::Icons,
    jobs::Jobs,
    selection::columns,
    theme::{DIM, MINUS, label},
};
use eframe::egui::{self, *};
use lucide_static_svg::Icon;
use regex::RegexBuilder;
use std::sync::Arc;

#[derive(Default, Clone)]
pub struct Pattern {
    pub query: String,
    case: bool,
    word: bool,
    regex: bool,
    index: Option<Arc<Vec<usize>>>,
}

// Keep an index per matching line, even for patterns matching every character.
// The selected result can be located with a binary search on either axis.
struct LineHits {
    row: usize,
    side: Option<usize>,
    first: usize,
}
pub struct Matches {
    expression: regex::Regex,
    lines: Vec<LineHits>,
    count: usize,
    index: Arc<Vec<usize>>,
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
        let mut index = vec![];
        let mut total = 0;
        if self.index.is_none()
            && let Some(book) = &t.book
        {
            // Store only cumulative counts for off-screen blocks.
            let mut page = 0;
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
                index.push(total);
                let other;
                let text = if page == t.page {
                    t
                } else {
                    other = book.page(page, &cancel).map_err(|e| e.to_string())?;
                    &other
                };
                total = Self::local(&expression, text, split, total, &cancel).1;
                page += 1;
            }
            index.push(total);
        }
        let index = self.index.clone().unwrap_or_else(|| Arc::new(index));
        let (lines, count) = Self::local(
            &expression,
            t,
            split,
            index.get(t.page).copied().unwrap_or(0),
            cancel,
        );
        Ok(Matches {
            expression,
            lines,
            count: index.last().copied().unwrap_or(count),
            index,
            page: t.page,
        })
    }
    fn local(
        expression: &regex::Regex,
        t: &Text,
        split: bool,
        start: usize,
        cancel: impl Fn() -> bool,
    ) -> (Vec<LineHits>, usize) {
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
                let raw = &t.lines[side][n].raw;
                let first = count;
                for _ in expression.find_iter(raw) {
                    count += 1;
                    if count.is_multiple_of(1024) && cancel() {
                        break;
                    }
                }
                if count > first {
                    lines.push(LineHits {
                        row,
                        side: separate.then_some(side),
                        first,
                    });
                }
            }
        }
        (lines, count)
    }
}

impl Matches {
    fn page_for(&self, index: usize) -> usize {
        self.index
            .partition_point(|&start| start <= index)
            .saturating_sub(1)
    }
    fn active(&self, index: usize) -> Option<&LineHits> {
        let n = self.lines.partition_point(|l| l.first <= index);
        self.lines.get(n.checked_sub(1)?)
    }
    fn on_line(&self, row: usize, side: usize) -> Option<usize> {
        let n = self.lines.partition_point(|l| l.row < row);
        self.lines[n..]
            .iter()
            .take_while(|l| l.row == row)
            .find(|l| l.side.is_none_or(|s| s == side))
            .map(|l| l.first)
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
}
impl Find {
    pub fn show(&mut self, seed: Option<String>) {
        if let Some(seed) = seed {
            self.pattern.query = seed;
            self.pattern.regex = false;
        }
        self.open = true;
        self.focus = true;
        self.invalidate();
    }
    pub fn close(&mut self) {
        self.open = false;
        self.invalidate();
    }
    pub fn hide(&mut self) {
        self.open = false;
        self.reveal = false;
    }
    pub fn step(&mut self, back: bool) {
        let Some(m) = self.results.as_ref() else {
            if !self.open {
                self.show(None);
            }
            return;
        };
        self.open = true;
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
    pub fn receive(&mut self, result: Result<Matches, String>, top: usize) {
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
                self.current = self.requested.take().unwrap_or_else(|| {
                    m.lines.iter().find(|l| l.row >= top).map_or_else(
                        || {
                            m.index
                                .get(m.page + 1)
                                .copied()
                                .filter(|&n| n < m.count)
                                .unwrap_or(0)
                        },
                        |l| l.first,
                    )
                });
                self.results = Some(m);
            }
            Err(e) => self.error = Some(e),
        }
    }
    pub fn active(&self, t: &Text, rows: &[crate::document::Row]) -> Option<(usize, usize, usize)> {
        let m = self.results.as_ref()?;
        if m.page != t.page {
            return None;
        }
        let hit = m.active(self.current)?;
        let row = rows[hit.row];
        let side = hit.side.unwrap_or(usize::from(row.b.is_some()));
        let raw = &t.lines[side][[row.a, row.b][side]?].raw;
        let pos = m
            .expression
            .find_iter(raw)
            .nth(self.current - hit.first)?
            .start();
        Some((hit.row, side, columns(&raw[..pos])))
    }
    pub fn paint(
        &self,
        page: usize,
        row: usize,
        side: usize,
        raw: &str,
        mut mark: impl FnMut(usize, usize, bool),
    ) {
        if !self.open {
            return;
        }
        let Some(m) = &self.results else { return };
        let first = if page == m.page {
            let Some(first) = m.on_line(row, side) else {
                return;
            };
            Some(first)
        } else {
            // Adjacent rows can be visible across a block boundary.
            None
        };
        let (mut last, mut col) = (0, 0);
        for (i, hit) in m.expression.find_iter(raw).enumerate() {
            let start = col + columns(&raw[last..hit.start()]);
            col = start + columns(hit.as_str());
            last = hit.end();
            mark(
                start,
                col,
                first.is_some_and(|first| first + i == self.current),
            );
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
            let mut field = TextEdit::singleline(&mut self.pattern.query)
                .desired_width(width)
                .hint_text("Find in file")
                .margin(Margin::symmetric(8, 5))
                .show(ui);
            let res = &field.response;
            if self.focus {
                res.request_focus();
                field
                    .state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::select_all(&field.galley)));
                field.state.store(ui.ctx(), res.id);
                self.focus = false;
            }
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
                self.invalidate();
            }
            if self.dirty {
                self.pending = !self.pattern.query.is_empty();
                jobs.find(t.clone(), split, self.pattern.clone());
                self.dirty = false;
            }
            let count = self.results.as_ref().map_or(0, |m| m.count);
            let status = if self.error.is_some() {
                "Invalid regex".to_owned()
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
            let enter = enter.filter(|_| res.lost_focus());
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
    assert_eq!(m.on_line(0, 0), m.on_line(0, 1));
    assert_eq!(m.on_line(1, 0), Some(2));
    assert_eq!(m.on_line(1, 1), Some(3));
    let mut f = Find {
        open: true,
        results: Some(m),
        current: 1,
        ..Default::default()
    };
    let mut spans = vec![];
    f.paint(0, 0, 1, "\tβ cat Cat", |a, b, on| spans.push((a, b, on)));
    assert_eq!(spans, [(6, 9, false), (10, 13, true)]);
    assert_eq!(f.active(&t, &t.split), Some((0, 1, 10)));
    f.hide();
    f.paint(0, 0, 1, "cat", |_, _, _| panic!("Hidden find painted"));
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
    assert_eq!(next.on_line(1, 1), Some(2));
    Ok(())
}

#[test]
fn refreshing_matches_does_not_scroll_to_a_distant_result() {
    let t = Text::single("match\nsecond\nthird", "txt", 1);
    let mut find = Find::default();
    find.show(Some("match".into()));
    for reveal in [true, false, true] {
        if reveal {
            find.invalidate();
        } else {
            find.refresh();
        }
        find.dirty = false;
        find.receive(find.pattern.scan(&t, false, || false), 2);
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
