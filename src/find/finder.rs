//! Find for viewers that aren't lines of text. The query and the bar are
//! shared with text. A viewer only says where the reader is and what matches,
//! and goes to the match it gets back.
use super::{Cursor, Find, Pattern};
use crate::{
    icons::Icons,
    work::{Slice, Work},
};
use eframe::egui::{Context, Ui};

#[derive(Default)]
pub struct Found<H> {
    /// The matches in reading order.
    pub hits: H,
    /// The first one from where the reader was.
    pub first: usize,
    /// The reader isn't on that one.
    pub ahead: bool,
    /// How many more there are than can be listed, and what finds them.
    pub rest: Option<(usize, regex::Regex)>,
    /// Why some of the contents weren't searched.
    pub partly: Option<String>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Finder<T> {
    /// Where the reader opened Find or last stepped to. Typing starts from
    /// here every time, however far the matches so far were away.
    from: Option<T>,
    found: Work<Found<Vec<T>>>,
    cursor: Cursor,
    shown: bool,
}

impl<T: Copy + Default + Send + Sync + 'static> Finder<T> {
    /// `scan` lists the matches and which one comes first from a place.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        find: &mut Find,
        hint: &'static str,
        here: T,
        scan: impl FnOnce(&Context, &Pattern, T) -> Work<Found<Vec<T>>>,
    ) -> Option<T> {
        let input = find.field(ui, icons, hint, self.position());
        self.shown = input.is_some();
        let Some(input) = input else {
            // F3 goes on from finished results only.
            if self.cursor.index.is_none() {
                self.refresh();
            }
            return None;
        };
        if let Some(back) = input.step {
            find.step(back);
        }
        let hit = self.update(ui.ctx(), find, input.changed, here, scan);
        if find.has_query() {
            let found = self.found.get();
            let error = found.and_then(|f| f.error.as_deref());
            let error = error.or(self.found.error());
            let rest = found.and_then(|f| f.rest.as_ref()).map(|(rest, _)| *rest);
            let partly = found.and_then(|f| f.partly.as_deref());
            input.status(ui, self.position(), rest, partly, error);
        }
        hit
    }

    fn update(
        &mut self,
        ctx: &Context,
        find: &mut Find,
        typed: bool,
        here: T,
        scan: impl FnOnce(&Context, &Pattern, T) -> Work<Found<Vec<T>>>,
    ) -> Option<T> {
        if std::mem::take(&mut find.dirty) {
            let from = self.from.filter(|_| typed);
            self.refresh();
            self.from = from;
        }
        let from = *self.from.get_or_insert(here);
        if !find.has_query() {
            return None;
        }
        if matches!(self.found, Work::Empty) {
            self.found = scan(ctx, &find.pattern, from);
        }
        let found = self.found.get().filter(|f| f.error.is_none())?;
        let asked = std::mem::take(&mut find.asked);
        let index = self.cursor.go(asked, found, found.hits.len())?;
        find.moved = true;
        let hit = found.hits[index];
        if asked.steps != 0 {
            self.from = Some(hit);
        }
        Some(hit)
    }

    /// Search what is shown now, without moving the reader.
    pub fn refresh(&mut self) {
        *self = Self {
            shown: self.shown,
            ..Self::default()
        };
    }

    pub fn position(&self) -> Option<(usize, usize)> {
        Some((self.cursor.index?, self.found.get()?.hits.len()))
    }

    /// The one that the reader is on.
    pub fn current(&self) -> Option<usize> {
        self.cursor.index.filter(|_| !self.cursor.ahead)
    }

    pub fn has_matches(&self) -> bool {
        self.position().is_some_and(|(_, count)| count > 0)
    }

    /// The matches to paint, while Find is open.
    pub fn marks(&self) -> &[T] {
        let found = self.found.get().filter(|_| self.shown);
        found.map_or(&[], |f| &f.hits)
    }

    /// Whether to paint something that may be one of those that aren't listed.
    pub fn unlisted(&self, text: &str) -> bool {
        let found = self.found.get().filter(|_| self.shown);
        let rest = found.and_then(|f| f.rest.as_ref());
        rest.is_some_and(|(_, expression)| expression.is_match(text))
    }
}

/// Compile the pattern once, even when a scan starts here and finishes on
/// a worker.
pub fn scan<H: Default + Send + Sync + 'static>(
    ctx: &Context,
    pattern: &Pattern,
    mut visit: impl FnMut(&mut Found<H>, &regex::Regex, Slice<'_>) -> bool + Send + 'static,
) -> Work<Found<H>> {
    let pattern = pattern.clone();
    let mut compiled = None;
    Work::scan(ctx, move |found: &mut Found<H>, slice| {
        if slice.pause(pattern.query.len() > 64 || pattern.word || pattern.regex) {
            return false;
        }
        let re = match compiled.take().map_or_else(|| pattern.compile(), Ok) {
            Ok(re) => re,
            Err(error) => {
                found.error = Some(error);
                return true;
            }
        };
        // Regex scratch space belongs to its first thread. A cheap
        // clone avoids taking a lock for every cell after handoff.
        compiled = Some(re.clone());
        visit(found, &re, slice)
    })
}

#[test]
fn finder_starts_at_the_reader_and_moves_only_on_request() {
    let ctx = Context::default();
    let mut find = Find::default();
    let mut finder = Finder::<usize>::default();
    // Places divisible by the query match.
    let update = |finder: &mut Finder<usize>, find: &mut Find, typed: Option<&str>, here| {
        if let Some(query) = typed {
            find.pattern.query = query.into();
            find.invalidate();
        }
        finder.update(&ctx, find, typed.is_some(), here, |_, pattern, from| {
            let n = pattern.query.parse::<usize>().unwrap();
            let hits = (0..30).filter(|i| i % n == 0).collect::<Vec<_>>();
            let first = hits.partition_point(|&hit| hit < from);
            Work::Ready(Found {
                ahead: hits.get(first) != Some(&from),
                hits,
                first,
                ..Default::default()
            })
        })
    };
    find.show(None, None);
    assert_eq!(update(&mut finder, &mut find, None, 6), None);
    // Each keystroke starts again from where Find opened.
    assert_eq!(update(&mut finder, &mut find, Some("9"), 6), Some(9));
    assert_eq!(update(&mut finder, &mut find, Some("7"), 9), Some(7));
    find.step(false);
    assert_eq!(update(&mut finder, &mut find, None, 7), Some(14));
    // Closed, F3 goes on and Ctrl+F starts from the reader, with the query.
    find.hide();
    find.step(false);
    assert_eq!(update(&mut finder, &mut find, None, 14), Some(21));
    find.hide();
    find.show(None, None);
    assert_eq!(update(&mut finder, &mut find, None, 28), Some(28));
    find.step(false);
    assert_eq!(update(&mut finder, &mut find, None, 28), Some(0));
    // The file changes, and with it the viewer.
    let mut finder = Finder::default();
    find.refresh();
    assert_eq!(update(&mut finder, &mut find, None, 10), None);
    assert_eq!(finder.position(), Some((2, 5)));
    find.step(false);
    assert_eq!(update(&mut finder, &mut find, None, 10), Some(14));
    finder.refresh();
    find.step(true);
    assert_eq!(update(&mut finder, &mut find, None, 10), Some(7));
}
