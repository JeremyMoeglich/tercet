//! Rows of a database table, read as they come into view. Pages are found
//! by key, so the last of a million rows is as close as the first.
use super::{
    Field, Row,
    database::{Cut, Database, quote, value},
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
            state: Default::default(),
        }
    }

    /// Read the first page while still on the loader. A slow view is left
    /// for later, so that it doesn't hold up the other tables.
    pub fn start(&self, until: Instant) {
        let until = self.key.is_empty().then_some(until);
        let result = self.step(until).and_then(|()| self.load(0, until));
        if let Err(error) = result
            && until.is_none_or(|end| Instant::now() < end)
        {
            self.fail(&error);
        }
    }

    pub fn keyed(&self) -> bool {
        !self.key.is_empty()
    }

    fn patience(&self) -> Option<Instant> {
        self.key.is_empty().then(|| Instant::now() + PATIENCE)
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
    fn order(&self, bound: &[Sql]) -> String {
        let key = self.key.join(", ");
        if bound.is_empty() {
            return format!("ORDER BY {key}");
        }
        let marks = vec!["?"; bound.len()].join(", ");
        format!("WHERE ({key}) > ({marks}) ORDER BY {key}")
    }

    fn read(&self, page: usize, cut: Cut, until: Option<Instant>) -> Result<Vec<Row>> {
        let start = page * PAGE;
        let mut bound = vec![];
        let tail = if self.keyed() {
            if let Some(before) = page.checked_sub(1) {
                let state = self.state.lock().unwrap();
                let Some(key) = state.bounds.get(before) else {
                    return Ok(vec![]);
                };
                bound = key.clone();
            }
            format!("{} LIMIT {PAGE}", self.order(&bound))
        } else {
            format!("LIMIT {PAGE} OFFSET {start}")
        };
        let mut rows = Vec::with_capacity(PAGE);
        self.query(&tail, &bound, until, &mut |i, r| {
            rows.push(row(start + i, r, cut)?);
            Ok(())
        })?;
        Ok(rows)
    }

    fn query(
        &self,
        tail: &str,
        bound: &[Sql],
        until: Option<Instant>,
        visit: &mut dyn FnMut(usize, &rusqlite::Row) -> Result<()>,
    ) -> Result<()> {
        let sql = format!("SELECT {} FROM {} {tail}", self.columns, self.table);
        self.db.run(until, |conn| {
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

    fn load(&self, page: usize, until: Option<Instant>) -> Result<()> {
        let has = |state: &State| state.pages.iter().any(|(p, _)| *p == page);
        if has(&self.state.lock().unwrap()) {
            return Ok(());
        }
        let rows = self.read(page, Cut::Preview, until)?;
        let mut state = self.state.lock().unwrap();
        state.pages.push_back((page, rows.into()));
        if state.pages.len() > PAGES {
            state.pages.pop_front();
        }
        Ok(())
    }

    // Find where the next page ends. That is also how the rows are counted.
    fn step(&self, until: Option<Instant>) -> Result<()> {
        let table = &self.table;
        if !self.keyed() {
            let limit = UNKEYED + 1;
            let sql = format!("SELECT count(*) FROM (SELECT 1 FROM {table} LIMIT {limit})");
            let count = |conn: &rusqlite::Connection| {
                Ok(conn.query_row(&sql, [], |r| r.get::<_, u32>(0))? as usize)
            };
            let len: usize = self.db.run(until, count)?;
            let mut state = self.state.lock().unwrap();
            state.len = len.min(UNKEYED);
            state.capped = len > UNKEYED;
            state.done = true;
            return Ok(());
        }
        self.db.run(until, |conn| {
            // Holding the connection keeps others from adding this page.
            let bound = {
                let state = self.state.lock().unwrap();
                if state.done {
                    return Ok(());
                }
                state.bounds.last().cloned().unwrap_or_default()
            };
            let (key, order, last) = (self.key.join(", "), self.order(&bound), PAGE - 1);
            let sql = format!("SELECT {key} FROM {table} {order} LIMIT 1 OFFSET {last}");
            let mut statement = conn.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(&bound))?;
            if let Some(r) = rows.next()? {
                let key = (0..self.key.len()).map(|i| r.get(i));
                let key = key.collect::<rusqlite::Result<_>>()?;
                let mut state = self.state.lock().unwrap();
                state.bounds.push(key);
                state.len = state.bounds.len() * PAGE;
                return Ok(());
            }
            let sql = format!("SELECT count(*) FROM (SELECT 1 FROM {table} {order} LIMIT {PAGE})");
            let mut statement = conn.prepare(&sql)?;
            let rest: u32 = statement.query_row(params_from_iter(&bound), |r| r.get(0))?;
            let mut state = self.state.lock().unwrap();
            state.len += rest as usize;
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
            self.step(self.patience())?;
        }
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
            let rows = self.read(page, cut, None)?;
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
        let tail = if self.keyed() {
            self.order(&[])
        } else {
            String::new()
        };
        self.query(&tail, &[], None, &mut |i, r| {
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
    current: Option<Arc<Pager>>,
}

impl Reader {
    pub fn new() -> Self {
        let (send, receive) = mpsc::channel::<(Arc<Pager>, Context)>();
        let busy = Arc::new(AtomicBool::new(false));
        let working = busy.clone();
        std::thread::spawn(move || {
            while let Ok((mut pager, ctx)) = receive.recv() {
                while pager.waiting() {
                    // Another table can come up while this one is counted.
                    match receive.try_recv() {
                        Ok((next, _)) => pager = next,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => (),
                    }
                    let wanted = pager.state.lock().unwrap().wanted.take();
                    let start = Instant::now();
                    let result = if let Some(page) = wanted {
                        pager.load(page, pager.patience())
                    } else {
                        loop {
                            let result = pager.step(pager.patience());
                            let state = pager.state.lock().unwrap();
                            let more = !state.done && state.wanted.is_none();
                            if result.is_err() || !more || start.elapsed().as_millis() > 20 {
                                break result;
                            }
                        }
                    };
                    if let Err(error) = result {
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
            current: None,
        }
    }

    pub fn wake(&mut self, pager: &Arc<Pager>, ctx: &Context) {
        let other = self.current.as_ref().is_none_or(|p| !Arc::ptr_eq(p, pager));
        if pager.waiting() && (!self.busy.swap(true, Ordering::AcqRel) || other) {
            self.current = Some(pager.clone());
            let _ = self.send.send((pager.clone(), ctx.clone()));
        }
    }
}
