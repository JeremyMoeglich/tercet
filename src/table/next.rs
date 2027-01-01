//! Showing other rows of a table: in another order, only those that meet a
//! condition, or around a row that a value refers to. What is on screen stays
//! until there is something to take its place.
use super::{
    Action, Location, Point, Row, Sheet, Table,
    database::Stop,
    order::Order,
    pager::{Rows, Seek},
    view::LINE,
};
use crate::work::Work;
use eframe::egui::Context;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Anything that takes longer gets a message, and rows are shown even if the
/// selected one hasn't been found among them yet.
const SOON: Duration = Duration::from_millis(200);
/// The most to hold up a reload for finding the old place, or a step for the
/// next row.
const RELOAD: Duration = Duration::from_secs(1);
/// More rows than a screen has room for.
const SCREEN: usize = 200;

pub(super) struct Next {
    start: Instant,
    pub sheet: usize,
    filter: Option<String>,
    pub order: Option<Order>,
    view: Work<anyhow::Result<Arc<Sheet>>>,
    pub goal: Goal,
}

pub(super) enum Goal {
    Sort,
    Filter,
    /// A row whose place is known.
    Row(Point),
    /// The row that a value refers to, or what to say if there is none.
    Record {
        col: usize,
        missing: String,
    },
    /// Where the reader was before. A record that was in view stays at the
    /// same height, even if rows came or went above it.
    Place {
        at: Point,
        /// Its row there.
        place: usize,
        seen: bool,
        whole: bool,
        offset: (f32, f64),
        moved: bool,
    },
}

impl Goal {
    /// The same table is only shown in another way.
    pub fn stays(&self) -> bool {
        matches!(self, Self::Sort | Self::Filter)
    }

    /// The last row it takes to show a place as it was. Without all of those
    /// in view it would scroll up.
    fn last(&self) -> usize {
        match self {
            Self::Place { at, offset, .. } => {
                at.row.max((offset.1 / f64::from(LINE)) as usize + SCREEN)
            }
            _ => 0,
        }
    }
}

impl Next {
    fn ready(&self) -> Option<&Arc<Sheet>> {
        self.view.get()?.as_ref().ok()
    }

    /// Going to a place that the history already has.
    pub fn returns(&self) -> bool {
        matches!(self.goal, Goal::Place { .. })
    }

    fn slow(&self) -> bool {
        self.start.elapsed() > SOON
    }

    /// What the reader is waiting for, once that takes noticeably long.
    pub fn status(&self) -> Option<&str> {
        let status = match self.goal {
            Goal::Sort => "Sorting…",
            Goal::Filter | Goal::Row(_) => "Filtering…",
            Goal::Record { .. } | Goal::Place { .. } => "Looking for the row…",
        };
        self.slow().then_some(status)
    }
}

impl Sheet {
    /// The order at an earlier place, unless its column is gone.
    pub(super) fn ordered(&self, location: &Location) -> Option<Order> {
        let (spot, descending) = location.order.as_ref()?;
        let col = self.columns[self.column(spot, 1)?].index;
        let same = self.heading(1, col) == spot.field;
        same.then_some(Order {
            col,
            descending: *descending,
        })
    }
}

impl Table {
    /// Get these rows of a table ready. Unless it is the same table, `seek`
    /// says which one to look for.
    pub(super) fn request(
        &mut self,
        ctx: Option<&Context>,
        sheet: usize,
        filter: Option<&str>,
        order: Option<Order>,
        goal: Goal,
        seek: Option<Seek>,
    ) {
        let s = &self.sheets[sheet];
        let whole = s.all().clone();
        let view = if s.filter.as_deref() == filter && s.order == order {
            Work::Ready(Ok(s.clone()))
        } else if filter.is_none() && order.is_none() {
            Work::Ready(Ok(whole))
        } else if let Some(pager) = whole.rows.pager() {
            let pager = pager.view(&whole.fields, filter, order);
            Work::Ready(Ok(whole.view(Rows::Paged(pager.into()), filter, order)))
        } else {
            // Whoever waits for the rows arranges them.
            Work::Empty
        };
        let next = Next {
            start: Instant::now(),
            sheet,
            filter: filter.map(Into::into),
            order,
            view,
            goal,
        };
        if let Some(pager) = next.ready().and_then(|view| view.rows.pager()) {
            pager.seek(seek.or_else(|| self.selected(&next.goal, order)));
        }
        self.next = Some(next);
        self.updated = true;
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }

    /// The condition and order that this table has or is about to have.
    pub(super) fn wanted(&self, sheet: usize) -> (Option<&str>, Option<Order>) {
        match &self.next {
            Some(next) if next.sheet == sheet => (next.filter.as_deref(), next.order),
            _ => {
                let s = &self.sheets[sheet];
                (s.filter.as_deref(), s.order)
            }
        }
    }

    pub(super) fn filter(&mut self, ctx: &Context, condition: Option<&str>) {
        let sheet = self.selection.sheet;
        let order = self.wanted(sheet).1;
        self.request(Some(ctx), sheet, condition, order, Goal::Filter, None);
    }

    /// Ascending, then descending, then as the file has it.
    pub(super) fn sort(&mut self, ctx: &Context, col: u32) {
        let sheet = self.selection.sheet;
        let order = self.wanted(sheet).1;
        let order = match order.filter(|o| o.col == col) {
            None => Some(false),
            Some(order) => (!order.descending).then_some(true),
        };
        let order = order.map(|descending| Order { col, descending });
        self.arrange(ctx, order);
    }

    pub(super) fn arrange(&mut self, ctx: &Context, order: Option<Order>) {
        let sheet = self.selection.sheet;
        let filter = self.wanted(sheet).0.map(str::to_owned);
        let filter = filter.as_deref();
        self.request(Some(ctx), sheet, filter, order, Goal::Sort, None);
    }

    /// The selected row, unless its record is still being looked for.
    pub(super) fn current(&self) -> Option<Arc<Row>> {
        let rows = &self.sheets[self.selection.sheet].rows;
        let row = rows.get(self.selection.row)?;
        self.sought().is_none().then_some(row)
    }

    fn first(&self) -> bool {
        self.selection.row <= self.sheets[self.selection.sheet].pinned.end
    }

    /// What it takes to find the selected record in the next rows.
    fn selected(&self, goal: &Goal, order: Option<Order>) -> Option<Seek> {
        // From the first row, the reader is looking for what comes first.
        if !goal.stays() || matches!(goal, Goal::Sort) && self.first() {
            return None;
        }
        let s = &self.sheets[self.selection.sheet];
        let pager = s.rows.pager()?;
        let tests = match self.sought() {
            Some(seek) => seek.tests.clone(),
            None => pager.record(&self.current()?.id),
        };
        Some(Seek {
            tests,
            near: 0,
            reveal: order.is_none() || matches!(goal, Goal::Filter),
        })
    }

    /// The selected record, if its row isn't known yet.
    pub(super) fn sought(&self) -> Option<Arc<Seek>> {
        let s = &self.sheets[self.selection.sheet];
        let next = self.next.as_ref().and_then(|next| next.ready());
        // The next row can be in the same table. This one is still selected.
        let here = next.is_none_or(|next| !Arc::ptr_eq(next, s));
        s.rows.pager().filter(|_| here)?.sought()
    }

    /// The reader has selected something else.
    pub(super) fn redirect(&mut self) {
        let sheet = self.selection.sheet;
        if let Some(pager) = self.sheets[sheet].rows.pager() {
            pager.seek(None);
        }
        let same = |next: &mut Next| next.goal.stays() && next.sheet == sheet;
        let next = self.next.take_if(same);
        if let Some(next) = &next
            && let Some(pager) = next.ready().and_then(|view| view.rows.pager())
        {
            pager.seek(self.selected(&next.goal, next.order));
        }
        self.next = next;
    }

    /// Show the next rows if they are ready. Leaving a place needs a word
    /// with whoever keeps the history.
    pub(super) fn advance(&mut self, ctx: &Context) -> Option<Action> {
        let Some(next) = &mut self.next else {
            self.settle();
            return None;
        };
        if matches!(next.view, Work::Empty) {
            let whole = self.sheets[next.sheet].all().clone();
            let (filter, order) = (next.filter.clone(), next.order);
            next.view = Work::thread(ctx, move |cancel| {
                whole.arranged(filter.as_deref(), order, cancel)
            });
        }
        let failed = next.view.get().and_then(|view| view.as_ref().err());
        let failed = failed.map(|error| format!("{error:#}"));
        if let Some(error) = failed.or(next.view.error().map(Into::into)) {
            let filters = matches!(next.goal, Goal::Filter);
            self.next = None;
            self.updated = true;
            // What is wrong with a condition belongs beside it.
            if filters {
                self.draft.error = Some(error);
                return None;
            }
            return Some(Action::Missing(error));
        }
        let view = next.ready();
        let pager = view.and_then(|view| view.rows.pager());
        if let (Some(pager), Some(reader)) = (pager, &mut self.reader) {
            reader.wake(pager, ctx);
        }
        let ready = match (view.map(|view| &view.rows), &next.goal) {
            (Some(Rows::Paged(pager)), goal) => {
                let record = matches!(goal, Goal::Record { .. });
                pager.ready() || !record && next.slow() && pager.opened()
            }
            (Some(Rows::Records(records)), goal) => records.reaches(goal.last()),
            (view, _) => view.is_some(),
        };
        if !ready {
            if let Some(wait) = SOON.checked_sub(next.start.elapsed()) {
                ctx.request_repaint_after(wait);
            }
            return None;
        }
        if next.goal.stays() || next.returns() {
            if let (Some(view), Goal::Place { at, place, .. }) = (view.cloned(), &mut next.goal)
                && view.rows.pager().is_none()
            {
                let near = (*place).min(view.rows.len().saturating_sub(1));
                at.row = view.position(at.row as u32 + 1).unwrap_or(near);
            }
            self.arrive();
            return None;
        }
        let error = pager.and_then(|pager| pager.error());
        let error = error.or_else(|| match &next.goal {
            Goal::Record { missing, .. } => {
                let found = pager.and_then(|pager| pager.found());
                (!found.is_some_and(|found| found.exact)).then(|| missing.clone())
            }
            _ => None,
        });
        if let Some(error) = error {
            if let Some(pager) = pager {
                pager.seek(None);
            }
            self.next = None;
            return Some(Action::Missing(error));
        }
        Some(Action::Arrive)
    }

    // The selected record can turn up after its table.
    fn settle(&mut self) {
        let s = &self.sheets[self.selection.sheet];
        let Some(pager) = s.rows.pager() else { return };
        let Some(found) = pager.found() else { return };
        pager.seek(None);
        // By now the reader can have scrolled on.
        self.reveal |= found.reveal && self.offset.1 <= 0.;
        self.selection.row = found.row;
        self.anchor.row = found.row;
        self.updated = true;
    }

    /// Replace the rows on screen.
    pub(super) fn arrive(&mut self) {
        let Some(next) = self.next.take() else {
            return;
        };
        let Some(view) = next.ready().cloned() else {
            return;
        };
        let sheet = next.sheet;
        let pager = view.rows.pager();
        if next.goal.stays()
            && let Some(error) = pager.filter(|p| !p.opened()).and_then(|p| p.error())
        {
            self.draft.error = Some(error);
            self.updated = true;
            return;
        }
        let changed = !Arc::ptr_eq(&view, &self.sheets[sheet]);
        let found = pager.and_then(|pager| pager.found());
        if let Some(pager) = pager.filter(|_| found.is_some()) {
            pager.seek(None);
        }
        let row = found.map_or(0, |found| found.row);
        let mut offset = (self.offset.0, 0.);
        let mut reveal = true;
        let mut whole = next.goal.stays() && self.whole_row();
        let p = match next.goal {
            Goal::Sort | Goal::Filter => {
                let old = self.selection;
                let sorts = matches!(next.goal, Goal::Sort);
                reveal = found.map_or(!sorts || view.order.is_none(), |found| found.reveal);
                if !changed {
                    offset = self.offset;
                }
                let row = if pager.is_some() {
                    row
                } else if sorts && self.first() {
                    old.row
                } else {
                    let row = self.sheets[sheet].rows.get(old.row);
                    let row = row.and_then(|row| view.position(row.number));
                    row.unwrap_or(view.pinned.end)
                };
                let row = row.min(view.rows.len().saturating_sub(1));
                Point { row, ..old }
            }
            Goal::Row(p) => {
                offset = Default::default();
                p
            }
            Goal::Record { col, .. } => {
                offset = Default::default();
                Point { sheet, row, col }
            }
            Goal::Place {
                at,
                place,
                seen,
                whole: row_selected,
                offset: before,
                moved,
            } => {
                (offset, reveal, whole) = (before, moved, row_selected);
                self.seen = seen;
                let at = match &view.rows {
                    Rows::Paged(_) => Point { row, ..at },
                    _ => at,
                };
                // The first rows stay in view for those who watch them.
                if seen && offset.1 > 0. {
                    offset.1 += (at.row as f64 - place as f64) * f64::from(LINE);
                }
                at
            }
        };
        if changed {
            let mut sheets = self.sheets.to_vec();
            sheets[sheet] = view;
            self.sheets = sheets.into();
            self.laid = None;
            self.finder.refresh();
        }
        let filter = next.filter.unwrap_or_default();
        let kept = match next.goal {
            Goal::Sort => true,
            // The reader can be typing the next condition already.
            Goal::Filter if self.draft.sheet == sheet => {
                filter.is_empty() || self.draft.condition() != filter
            }
            _ => false,
        };
        if !kept {
            self.draft = super::Draft {
                sheet,
                text: filter,
                focus: Some(false),
                ..Default::default()
            };
        }
        self.draft.error = None;
        self.place(p, false);
        if whole {
            self.anchor.col = self.sheets[sheet].columns.len() - 1;
        }
        self.offset = offset;
        self.reveal = reveal;
    }

    /// Select the same place in the row before or after this one, if there is
    /// one. Both versions of a row count as one. It stays at the same height.
    pub fn step(&mut self, back: bool) -> bool {
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let pair = s.rows.get(p.row);
        let pair = pair.filter(|r| r.changed && r.paired).map(|r| r.side);
        let next = if back {
            (p.row - pair.unwrap_or(0)).checked_sub(1)
        } else {
            Some(p.row + pair.map_or(1, |side| 2 - side))
        };
        let Some(row) = next.filter(|row| *row >= s.pinned.end) else {
            return false;
        };
        let end = Instant::now() + RELOAD;
        let stop: Stop = Arc::new(move || Instant::now() > end);
        let there = match &s.rows {
            rows @ (Rows::Loaded(_) | Rows::Pairs(_)) => row < rows.len(),
            Rows::Paged(pager) => pager.fetch(row, &stop),
            Rows::Records(records) => {
                records.wait_for(row, &*stop);
                row < records.len()
            }
        };
        if !there {
            return false;
        }
        let whole = self.whole_row();
        self.select(Point { row, ..p }, false);
        if whole {
            self.anchor.col = self.sheets[p.sheet].columns.len() - 1;
        }
        let moved = row as f64 - p.row as f64;
        self.offset.1 = (self.offset.1 + moved * f64::from(LINE)).max(0.);
        true
    }

    /// Go back to a place, which may have moved. Without `stale` this is
    /// the window's own thread, so whatever takes time is left for later.
    pub(super) fn go_back(&mut self, location: &Location, stale: Option<Stop>) {
        let sheet = self.sheets.iter().position(|s| s.name == location.sheet);
        let Some(sheet) = sheet else { return };
        let s = &self.sheets[sheet];
        let pager = s.rows.pager();
        let arranges = pager.is_some() || !self.compare;
        let order = s.ordered(location).filter(|_| arranges);
        let filter = location.filter.as_deref().filter(|_| arranges);
        let col = s.column(&location.spot, location.side);
        let at = Point {
            sheet,
            row: (location.row as usize).saturating_sub(1),
            col: col.unwrap_or_default(),
        };
        let seek = pager.map(|pager| Seek {
            tests: pager.record(&location.id),
            near: location.place,
            reveal: location.seen,
        });
        let same = s
            .columns
            .get(at.col)
            .is_some_and(|c| c.index == location.spot.col);
        let goal = Goal::Place {
            at,
            place: location.place,
            seen: location.seen,
            whole: location.whole,
            offset: location.offset,
            moved: self.compare != location.compare || !same,
        };
        self.request(None, sheet, filter, order, goal, seek);
        let Some(next) = &mut self.next else { return };
        let mut error = None;
        if let (Work::Empty, Some(stale)) = (&next.view, &stale) {
            let whole = self.sheets[sheet].all();
            let filter = next.filter.as_deref();
            let view = whole.arranged(filter, next.order, &|| stale());
            // The condition can name a column that is gone.
            let view = view.unwrap_or_else(|e| {
                error = Some(format!("{e:#}"));
                whole.clone()
            });
            next.view = Work::Ready(Ok(view));
        }
        let Some(view) = next.ready().cloned() else {
            return;
        };
        if let Some(pager) = view.rows.pager() {
            if let Some(stale) = stale {
                let end = Instant::now() + RELOAD;
                let opened = pager.clone();
                let stop: Stop =
                    Arc::new(move || stale() || Instant::now() > end && opened.opened());
                pager.settle(&stop);
            } else if !pager.ready() {
                return;
            }
        } else {
            let stop = || stale.as_ref().is_none_or(|stale| stale());
            if let Rows::Records(records) = &view.rows {
                let last = next.goal.last();
                records.wait_for(last, &stop);
                if stale.is_none() && !records.reaches(last) {
                    return;
                }
            }
            if let Goal::Place { at, .. } = &mut next.goal {
                at.row = view.locate(location, &stop);
            }
        }
        self.arrive();
        // All rows are back, and the selected one is somewhere among them.
        self.reveal |= error.is_some();
        self.draft.error = error;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{format::FileInfo, pages::Source};

    #[test]
    fn the_same_record_is_selected_after_rows_went_away_above() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("data");
        let conn = rusqlite::Connection::open(&path)?;
        conn.execute_batch(
            "CREATE TABLE a(id INTEGER PRIMARY KEY, v);
             CREATE TABLE b(x TEXT, y, v, PRIMARY KEY (x, y)) WITHOUT ROWID;
             CREATE TABLE c(v);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
             INSERT INTO a SELECT i, i * 7 % 1000 FROM n;
             INSERT INTO b SELECT id / 100, id, v FROM a;
             INSERT INTO c SELECT v FROM a;",
        )?;
        let load = || -> anyhow::Result<Table> {
            let mut inputs = [None, Some(Source::disk(dir.path(), "data")?)];
            let info = FileInfo::detect("data", &inputs, 0);
            Table::load(&mut inputs, info, 0, &|| false)
        };
        let filter = "v % 2 = 0 AND v < 900";
        let mut saved = vec![];
        for sheet in 1..=3 {
            let col = [1, 2, 0][sheet - 1];
            let descending = Order {
                col,
                descending: true,
            };
            for (filter, order) in [
                (None, None),
                (Some(filter), None),
                (None, Some(descending)),
                (Some(filter), Some(descending)),
            ] {
                let mut table = load()?;
                table.open_sheet(sheet);
                let goal = Goal::Row(Point {
                    sheet,
                    row: 0,
                    col: 0,
                });
                table.request(None, sheet, filter, order, goal, None);
                let next = table
                    .next
                    .as_ref()
                    .and_then(|next| next.ready()?.rows.pager());
                next.unwrap().seek(Some(Seek {
                    tests: vec![],
                    near: 400,
                    reveal: false,
                }));
                next.unwrap().settle(&(Arc::new(|| false) as Stop));
                table.arrive();
                table.select(
                    Point {
                        sheet,
                        row: 400,
                        col: 0,
                    },
                    false,
                );
                let row = table.sheets[sheet].rows.get(400).unwrap();
                saved.push((table.take_location().unwrap(), row));
            }
        }
        for table in ["a", "b", "c"] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE v IN (2, 4, 898, 999)"),
                [],
            )?;
        }
        for (location, old) in saved {
            let mut table = load()?;
            table.restore(None, Some(&location), Some(Arc::new(|| false)));
            let p = table.selection;
            let row = table.sheets[p.sheet].rows.get(p.row).unwrap();
            assert!(p.row < 400);
            assert!(row.id == old.id && row.cells == old.cells);
        }
        Ok(())
    }

    #[test]
    fn rows_that_are_still_filtered_survive_a_reload() -> anyhow::Result<()> {
        let load = |last: &str| {
            let rows = (1..=100).map(|i| format!("{i},x\n")).collect::<String>();
            let text = format!("id,v\n{rows}{last}");
            let mut inputs = [None, Some(Source::bytes(text.into_bytes()))];
            let info = FileInfo::detect("data.csv", &inputs, 0);
            Table::load(&mut inputs, info, 0, &|| false)
        };
        let ctx = Context::default();
        let mut old = load("")?;
        old.draft.typing = true;
        old.draft.text = "id > 90".into();
        old.filter(&ctx, Some("id > 90"));
        let order = Order {
            col: 0,
            descending: true,
        };
        old.sort(&ctx, 0);
        old.sort(&ctx, 0);
        let place = old.take_location().unwrap();
        // A value that is opened now is still read from the rows on screen.
        assert!(old.location().filter.is_none());
        let mut new = load("101,x\n")?;
        new.restore(None, Some(&place), Some(Arc::new(|| false)));
        new.keep(&mut old);
        let s = &new.sheets[0];
        assert_eq!((s.filter.as_deref(), s.rows.len()), (Some("id > 90"), 12));
        assert!(s.order == Some(order));
        // The field gives up the keyboard, as it does without a reload.
        assert_eq!(
            (&*new.draft.text, new.draft.focus),
            ("id > 90", Some(false))
        );
        Ok(())
    }
}
