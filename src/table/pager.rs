//! Rows of a database table, read as they come into view. Pages are found
//! by key, so the last of a million rows is as close as the first.
use super::{
    Field, Row,
    database::{Cut, Database, Limit, Stopped, quote, value},
};
use anyhow::{Result, ensure};
use eframe::egui::Context;
use rusqlite::{params_from_iter, types::Value as Sql};
use std::{
    collections::VecDeque,
    ops::{Deref, RangeInclusive},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const PAGE: usize = 256;
const PAGES: usize = 16;
// Without a key, each page repeats the rows before it.
const UNKEYED: usize = 100_000;
const PATIENCE: Duration = Duration::from_secs(2);

pub(super) enum Rows {
    Loaded(Vec<Row>),
    Paged(Arc<Pager>),
}

pub(super) enum RowRef<'a> {
    Loaded(&'a Row),
    Paged(Arc<[Row]>, usize),
}
impl Deref for RowRef<'_> {
    type Target = Row;
    fn deref(&self) -> &Row {
        match self {
            Self::Loaded(row) => row,
            Self::Paged(rows, i) => &rows[*i],
        }
    }
}

impl Rows {
    pub fn len(&self) -> usize {
        match self {
            Self::Loaded(rows) => rows.len(),
            Self::Paged(pager) => pager.state.lock().unwrap().len,
        }
    }

    /// A row that is in memory. Otherwise its page is read for a later frame.
    pub fn get(&self, row: usize) -> Option<RowRef<'_>> {
        match self {
            Self::Loaded(rows) => rows.get(row).map(RowRef::Loaded),
            Self::Paged(pager) => pager.get(row),
        }
    }

    /// Rows that are always in memory, as in every comparison.
    pub fn loaded(&self) -> &[Row] {
        match self {
            Self::Loaded(rows) => rows,
            Self::Paged(_) => &[],
        }
    }

    pub fn filter(&self) -> Option<&str> {
        self.pager()?.filter.as_deref()
    }

    pub fn pager(&self) -> Option<&Arc<Pager>> {
        match self {
            Self::Loaded(_) => None,
            Self::Paged(pager) => Some(pager),
        }
    }

    /// Visit complete rows. This can read from disk.
    pub fn each(
        &self,
        range: RangeInclusive<usize>,
        cut: Cut,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &Row) -> Result<()>,
    ) -> Result<()> {
        match self {
            Self::Loaded(rows) => {
                let end = rows.len().min(range.end().saturating_add(1));
                for (i, row) in rows.iter().enumerate().take(end).skip(*range.start()) {
                    ensure!(!cancel(), "Cancelled");
                    visit(i, row)?;
                }
                Ok(())
            }
            Self::Paged(pager) => pager.each(range, cut, cancel, visit),
        }
    }
}

#[derive(Default)]
struct State {
    // The key of the last row in each full page.
    bounds: Vec<Vec<Sql>>,
    len: usize,
    done: bool,
    capped: bool,
    pages: VecDeque<(usize, Arc<[Row]>)>,
    wanted: Option<usize>,
    error: Option<String>,
}

pub struct Pager {
    db: Arc<Database>,
    columns: String,
    table: String,
    key: Vec<String>,
    filter: Option<String>,
    state: Mutex<State>,
}

impl Pager {
    pub fn new(db: Arc<Database>, table: &str, fields: &[Field], key: &[String]) -> Self {
        let columns: Vec<_> = fields.iter().map(|f| quote(&f.name)).collect();
        Self {
            db,
            columns: columns.join(", "),
            table: quote(table),
            key: key.to_vec(),
            filter: None,
            state: Default::default(),
        }
    }

    /// The same table with only the rows that meet an SQL condition.
    pub fn filtered(&self, condition: &str) -> Self {
        Self {
            db: self.db.clone(),
            columns: self.columns.clone(),
            table: self.table.clone(),
            key: self.key.clone(),
            filter: Some(condition.to_owned()),
            state: Default::default(),
        }
    }

    /// Whether the condition makes sense, without looking at any rows.
    pub fn check(&self) -> Result<()> {
        let sql = self.select(&self.columns, &[], "");
        (self.db).run(Limit::default(), |conn| Ok(conn.prepare(&sql).map(drop)?))
    }

    /// Read the first page while still on the loader. A slow view is left
    /// for later, so that it doesn't hold up the other tables.
    pub fn start(&self, until: Instant) {
        let until = self.key.is_empty().then_some(until);
        let limit = || Limit { until, stop: None };
        let first = self.step(limit(), &|_| true);
        if let Err(error) = first.and_then(|()| self.load(0, limit()))
            && until.is_none_or(|end| Instant::now() < end)
        {
            self.fail(&error);
        }
    }

    pub fn keyed(&self) -> bool {
        !self.key.is_empty()
    }

    fn patience(&self) -> Limit {
        Limit {
            until: self.key.is_empty().then(|| Instant::now() + PATIENCE),
            stop: None,
        }
    }

    fn fail(&self, error: &anyhow::Error) {
        self.state.lock().unwrap().error = Some(format!("{error:#}"));
    }

    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }

    /// The number of rows, if all have been counted.
    pub fn total(&self) -> Option<usize> {
        let state = self.state.lock().unwrap();
        (state.done && !state.capped).then_some(state.len)
    }

    pub fn capped(&self) -> bool {
        self.state.lock().unwrap().capped
    }

    fn get(&self, row: usize) -> Option<RowRef<'_>> {
        let mut state = self.state.lock().unwrap();
        if row >= state.len {
            return None;
        }
        let page = row / PAGE;
        if let Some((_, rows)) = state.pages.iter().find(|(p, _)| *p == page) {
            return (row % PAGE < rows.len()).then(|| RowRef::Paged(rows.clone(), row % PAGE));
        }
        state.wanted.get_or_insert(page);
        None
    }

    // Only what the latest frame lacks is still worth reading.
    pub fn forget(&self) {
        self.state.lock().unwrap().wanted = None;
    }

    /// The first page as read on the loader, for the width of each column.
    pub fn first(&self) -> Arc<[Row]> {
        let state = self.state.lock().unwrap();
        state
            .pages
            .front()
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default()
    }

    fn waiting(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.error.is_none() && (state.wanted.is_some() || !state.done)
    }

    // An empty bound is the start of the table.
    fn select(&self, columns: &str, bound: &[Sql], limit: &str) -> String {
        let key = self.key.join(", ");
        let mut tests = vec![];
        if !bound.is_empty() {
            let marks = vec!["?"; bound.len()].join(", ");
            tests.push(format!("({key}) > ({marks})"));
        }
        // The line break ends a comment.
        tests.extend(self.filter.iter().map(|f| format!("({f}\n)")));
        let mut sql = format!("SELECT {columns} FROM {}", self.table);
        if !tests.is_empty() {
            sql = format!("{sql} WHERE {}", tests.join(" AND "));
        }
        if self.keyed() {
            sql = format!("{sql} ORDER BY {key}");
        }
        format!("{sql} {limit}")
    }

    fn read(&self, page: usize, cut: Cut, limit: Limit) -> Result<Vec<Row>> {
        let start = page * PAGE;
        let mut bound = vec![];
        let mut tail = format!("LIMIT {PAGE}");
        if !self.keyed() {
            tail = format!("{tail} OFFSET {start}");
        } else if let Some(before) = page.checked_sub(1) {
            let state = self.state.lock().unwrap();
            let Some(key) = state.bounds.get(before) else {
                return Ok(vec![]);
            };
            bound = key.clone();
        }
        let mut rows = Vec::with_capacity(PAGE);
        self.query(&tail, &bound, limit, &mut |i, r| {
            rows.push(row(start + i, r, cut)?);
            Ok(())
        })?;
        Ok(rows)
    }

    fn query(
        &self,
        tail: &str,
        bound: &[Sql],
        limit: Limit,
        visit: &mut dyn FnMut(usize, &rusqlite::Row) -> Result<()>,
    ) -> Result<()> {
        let sql = self.select(&self.columns, bound, tail);
        self.db.run(limit, |conn| {
            let mut statement = conn.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(bound))?;
            let mut i = 0;
            while let Some(row) = rows.next()? {
                visit(i, row)?;
                i += 1;
            }
            Ok(())
        })
    }

    fn load(&self, page: usize, limit: Limit) -> Result<()> {
        let has = |state: &State| state.pages.iter().any(|(p, _)| *p == page);
        if has(&self.state.lock().unwrap()) {
            return Ok(());
        }
        let rows = self.read(page, Cut::Preview, limit)?;
        let mut state = self.state.lock().unwrap();
        state.pages.push_back((page, rows.into()));
        if state.pages.len() > PAGES {
            state.pages.pop_front();
        }
        Ok(())
    }

    // Find where the next pages end. That is also how the rows are counted.
    fn step(&self, limit: Limit, enough: &dyn Fn(&State) -> bool) -> Result<()> {
        if !self.keyed() {
            let rows = self.select("1", &[], &format!("LIMIT {}", UNKEYED + 1));
            let sql = format!("SELECT count(*) FROM ({rows})");
            let count = |conn: &rusqlite::Connection| {
                Ok(conn.query_row(&sql, [], |r| r.get::<_, u32>(0))? as usize)
            };
            let len: usize = self.db.run(limit, count)?;
            let mut state = self.state.lock().unwrap();
            state.len = len.min(UNKEYED);
            state.capped = len > UNKEYED;
            state.done = true;
            return Ok(());
        }
        self.db.run(limit, |conn| {
            // Holding the connection keeps others from adding these pages.
            let bound = {
                let state = self.state.lock().unwrap();
                if state.done {
                    return Ok(());
                }
                state.bounds.last().cloned().unwrap_or_default()
            };
            let mut statement = conn.prepare(&self.select(&self.key.join(", "), &bound, ""))?;
            let mut rows = statement.query(params_from_iter(&bound))?;
            let mut rest = 0;
            while let Some(r) = rows.next()? {
                rest += 1;
                if rest == PAGE {
                    rest = 0;
                    let key = (0..self.key.len()).map(|i| r.get(i));
                    let key = key.collect::<rusqlite::Result<_>>()?;
                    let mut state = self.state.lock().unwrap();
                    state.bounds.push(key);
                    state.len = state.bounds.len() * PAGE;
                    if enough(&state) {
                        return Ok(());
                    }
                }
            }
            let mut state = self.state.lock().unwrap();
            state.len += rest;
            state.done = true;
            Ok(())
        })
    }

    /// Count until this row is known or the table ends.
    pub fn reach(&self, row: usize, cancel: &dyn Fn() -> bool) -> Result<()> {
        loop {
            {
                let state = self.state.lock().unwrap();
                if state.done || state.len > row {
                    return Ok(());
                }
            }
            ensure!(!cancel(), "Cancelled");
            self.step(self.patience(), &|state| state.len > row || cancel())?;
        }
    }

    /// The place of the first row with these values.
    pub fn find(
        &self,
        columns: &[&str],
        values: &[Sql],
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<usize>> {
        ensure!(self.keyed(), "This table has no order to find a row in");
        let read = |tests: &str, columns: &str, values: &[Sql]| -> Result<Option<Vec<Sql>>> {
            let sql = format!("SELECT {columns} FROM {} WHERE {tests}", self.table);
            self.db.run(Limit::default(), |conn| {
                let mut statement = conn.prepare(&sql)?;
                let width = statement.column_count();
                let mut rows = statement.query(params_from_iter(values))?;
                let row = rows.next()?;
                let row = row.map(|r| (0..width).map(|i| r.get(i)).collect());
                Ok(row.transpose()?)
            })
        };
        let key = self.key.join(", ");
        let marks = vec!["?"; self.key.len()].join(", ");
        let tests: Vec<_> = columns
            .iter()
            .map(|c| format!("{} = ?", quote(c)))
            .collect();
        let Some(target) = read(&tests.join(" AND "), &key, values)? else {
            return Ok(None);
        };
        // Only the database knows how its keys sort.
        let tests = format!("({key}) = ({marks}) AND ({key}) <= ({marks})");
        let within = |page: usize| -> Result<bool> {
            let bound = self.state.lock().unwrap().bounds[page].clone();
            Ok(read(&tests, "1", &[target.clone(), bound].concat())?.is_some())
        };
        let mut pages;
        loop {
            let done;
            (pages, done) = {
                let state = self.state.lock().unwrap();
                (state.bounds.len(), state.done)
            };
            if done || pages > 0 && within(pages - 1)? {
                break;
            }
            self.reach((pages + PAGE) * PAGE, cancel)?;
        }
        let mut page = 0;
        while page < pages {
            let middle = (page + pages) / 2;
            if within(middle)? {
                pages = middle;
            } else {
                page = middle + 1;
            }
        }
        let mut tests = format!("({key}) <= ({marks})");
        let mut values = target;
        if let Some(before) = page.checked_sub(1) {
            tests = format!("{tests} AND ({key}) > ({marks})");
            values.extend(self.state.lock().unwrap().bounds[before].iter().cloned());
        }
        let count = read(&tests, "count(*)", &values)?;
        let Some([Sql::Integer(count @ 1..)]) = count.as_deref() else {
            return Ok(None);
        };
        self.load(page, Limit::default())?;
        Ok(Some(page * PAGE + *count as usize - 1))
    }

    /// Have this row ready for the first frame.
    pub fn prepare(&self, row: usize) {
        let ready = self.reach(row, &|| false);
        if let Err(error) = ready.and_then(|()| self.load(row / PAGE, self.patience())) {
            self.fail(&error);
        }
    }

    fn each(
        &self,
        range: RangeInclusive<usize>,
        cut: Cut,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &Row) -> Result<()>,
    ) -> Result<()> {
        let (start, end) = range.into_inner();
        if !self.keyed() {
            let count = UNKEYED.min(end.saturating_add(1)).saturating_sub(start);
            let tail = format!("LIMIT {count} OFFSET {start}");
            return self.query(&tail, &[], self.patience(), &mut |i, r| {
                ensure!(!cancel(), "Cancelled");
                visit(start + i, &row(start + i, r, cut)?)
            });
        }
        for page in start / PAGE..=end / PAGE {
            let first = page * PAGE;
            self.reach(first, cancel)?;
            ensure!(!cancel(), "Cancelled");
            let rows = self.read(page, cut, Limit::default())?;
            for (i, row) in rows.iter().enumerate() {
                if (start..=end).contains(&(first + i)) {
                    visit(first + i, row)?;
                }
            }
            if rows.len() < PAGE {
                break;
            }
        }
        Ok(())
    }

    /// Read the whole table once, for comparing it.
    pub fn scan(
        &self,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &rusqlite::Row) -> Result<()>,
    ) -> Result<()> {
        self.query("", &[], Limit::default(), &mut |i, r| {
            ensure!(i % PAGE != 0 || !cancel(), "Cancelled");
            visit(i, r)
        })
    }
}

fn row(i: usize, r: &rusqlite::Row, cut: Cut) -> Result<Row> {
    let mut row = Row::new(i as u32 + 1);
    for col in 0..r.as_ref().column_count() {
        row.push(col, value(r.get_ref(col)?, cut));
    }
    Ok(row)
}

/// Reads for the table on screen. Counting continues between its pages.
pub struct Reader {
    send: mpsc::Sender<(Arc<Pager>, Context)>,
    busy: Arc<AtomicBool>,
    /// The query that is running belongs to a table no longer shown.
    left: Arc<AtomicBool>,
    current: Option<Arc<Pager>>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.send = mpsc::channel().0;
        self.left.store(true, Ordering::Release);
    }
}

impl Reader {
    pub fn new() -> Self {
        let (send, receive) = mpsc::channel::<(Arc<Pager>, Context)>();
        let [busy, left] = [(); 2].map(|()| Arc::new(AtomicBool::new(false)));
        let (working, abandon) = (busy.clone(), left.clone());
        std::thread::spawn(move || {
            const SLICE: Duration = Duration::from_millis(20);
            while let Ok((mut pager, ctx)) = receive.recv() {
                let mut slice = SLICE;
                while pager.waiting() {
                    // Another table can come up while this one is counted.
                    abandon.store(false, Ordering::Release);
                    match receive.try_recv() {
                        Ok((next, _)) => {
                            (pager, slice) = (next, SLICE);
                            continue;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let wanted = pager.state.lock().unwrap().wanted.take();
                    let (left, shown) = (abandon.clone(), pager.clone());
                    let limit = Limit {
                        stop: Some(Box::new(move || {
                            left.load(Ordering::Acquire)
                                || wanted.is_none() && shown.state.lock().unwrap().wanted.is_some()
                        })),
                        ..pager.patience()
                    };
                    let result = if let Some(page) = wanted {
                        pager.load(page, limit)
                    } else {
                        let start = Instant::now();
                        let enough = |s: &State| s.wanted.is_some() || start.elapsed() > slice;
                        let result = pager.step(limit, &enough);
                        // Resuming can mean to sort again, so do so less and less.
                        slice = (slice * 2).min(Duration::from_secs(1));
                        result
                    };
                    if let Err(error) = result
                        && !error.is::<Stopped>()
                    {
                        pager.fail(&error);
                    }
                    if wanted.is_some() {
                        ctx.request_repaint();
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(100));
                    }
                }
                working.store(false, Ordering::Release);
                ctx.request_repaint();
            }
        });
        Self {
            send,
            busy,
            left,
            current: None,
        }
    }

    pub fn wake(&mut self, pager: &Arc<Pager>, ctx: &Context) {
        let other = self.current.as_ref().is_none_or(|p| !Arc::ptr_eq(p, pager));
        // A new table also ends the work on the last one.
        if other || pager.waiting() && !self.busy.load(Ordering::Acquire) {
            self.busy.store(true, Ordering::Release);
            self.current = Some(pager.clone());
            let _ = self.send.send((pager.clone(), ctx.clone()));
            self.left.store(other, Ordering::Release);
        }
    }
}
