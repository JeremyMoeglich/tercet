//! Rows of a database table, read as they come into view. Pages are found
//! by key, so the last of a million rows is as close as the first.
use super::{
    Field, Row,
    database::{Cut, Database, Limit, MEMORY, Stop, Stopped, quote, value},
    delimited::Records,
    order::{self, Order},
    pairs::Pairs,
};
use crate::work::caught;
use anyhow::{Result, bail, ensure};
use eframe::egui::Context;
use rusqlite::{
    params_from_iter,
    types::{Value as Sql, ValueRef},
};
use std::{
    collections::VecDeque,
    ops::RangeInclusive,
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
/// How long to count before looking for something more urgent.
const SLICE: Duration = Duration::from_millis(20);
// An order needs all values of its column at once. If they are too large,
// only the first page is shown.
const SORTED: usize = 512 << 20;

pub(super) enum Rows {
    Loaded(Vec<Arc<Row>>),
    Paged(Arc<Pager>),
    Records(Arc<Records>),
    Pairs(Box<Pairs>),
}

impl From<Vec<Row>> for Rows {
    fn from(rows: Vec<Row>) -> Self {
        Self::Loaded(rows.into_iter().map(Arc::new).collect())
    }
}

impl Rows {
    pub fn len(&self) -> usize {
        match self {
            Self::Loaded(rows) => rows.len(),
            Self::Paged(pager) => pager.state.lock().unwrap().len,
            Self::Records(records) => records.len(),
            Self::Pairs(pairs) => pairs.len,
        }
    }

    /// A row that is in memory. Otherwise its page is read for a later frame.
    pub fn get(&self, row: usize) -> Option<Arc<Row>> {
        match self {
            Self::Loaded(rows) => rows.get(row).cloned(),
            Self::Paged(pager) => pager.get(row),
            Self::Records(records) => records.get(row),
            Self::Pairs(pairs) => pairs.get(row),
        }
    }

    /// Rows that are always in memory.
    pub fn loaded(&self) -> &[Arc<Row>] {
        match self {
            Self::Loaded(rows) => rows,
            Self::Paged(_) | Self::Records(_) | Self::Pairs(_) => &[],
        }
    }

    pub fn pager(&self) -> Option<&Arc<Pager>> {
        match self {
            Self::Paged(pager) => Some(pager),
            Self::Loaded(_) | Self::Records(_) | Self::Pairs(_) => None,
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
            Self::Records(records) => records.each(range, cancel, visit),
            Self::Pairs(pairs) => pairs.each(range, cancel, visit),
        }
    }
}

/// A row to look for by its values.
pub struct Seek {
    pub tests: Vec<(String, Sql)>,
    /// Where to go if there is none.
    pub near: usize,
    /// Scroll to it, even if it takes long to find.
    pub reveal: bool,
}

#[derive(Clone, Copy)]
pub struct Found {
    pub row: usize,
    pub exact: bool,
    pub reveal: bool,
}

/// The keys of all rows as the table has them, and which comes where.
struct Sorted {
    keys: Vec<Sql>,
    places: Vec<u32>,
}

#[derive(Default)]
struct State {
    /// The first page has been read.
    open: bool,
    /// The key of the last row in each full page, unless there is an order.
    bounds: Vec<Vec<Sql>>,
    sorted: Option<Arc<Sorted>>,
    len: usize,
    done: bool,
    capped: bool,
    pages: VecDeque<(usize, Arc<[Arc<Row>]>)>,
    wanted: Option<usize>,
    seek: Option<Arc<Seek>>,
    found: Option<Found>,
    error: Option<String>,
}

pub struct Pager {
    db: Arc<Database>,
    columns: String,
    table: String,
    key: Vec<String>,
    /// What singles out a record, also after the file has changed.
    identity: Vec<String>,
    filter: Option<String>,
    /// The column to sort by, and whether the largest value comes first.
    order: Option<(String, bool)>,
    state: Mutex<State>,
}

impl Pager {
    pub fn new(db: Arc<Database>, table: &str, fields: &[Field], key: &[String]) -> Self {
        let columns: Vec<_> = fields.iter().map(|f| quote(&f.name)).collect();
        let primary = Field::primary(fields).into_iter();
        let mut identity: Vec<_> = primary.map(|i| quote(&fields[i].name)).collect();
        if identity.is_empty() {
            identity = key.to_vec();
        }
        Self {
            db,
            columns: columns.join(", "),
            table: quote(table),
            key: key.to_vec(),
            identity,
            filter: None,
            order: None,
            state: Default::default(),
        }
    }

    /// The same table with only the rows that meet an SQL condition, or in
    /// the order of a column.
    pub fn view(&self, fields: &[Field], filter: Option<&str>, order: Option<Order>) -> Self {
        let order = order.map(|o| (quote(&fields[o.col as usize].name), o.descending));
        // Sorting doesn't change how many rows there are.
        let len = self.total().filter(|_| filter.is_none() && order.is_some());
        Self {
            db: self.db.clone(),
            columns: self.columns.clone(),
            table: self.table.clone(),
            key: self.key.clone(),
            identity: self.identity.clone(),
            filter: filter.map(Into::into),
            order,
            state: Mutex::new(State {
                len: len.unwrap_or_default(),
                ..Default::default()
            }),
        }
    }

    /// Read the first page while still on the loader. A slow view is left
    /// for later, so that it doesn't hold up the other tables.
    pub fn start(&self, until: Instant) {
        let until = (!self.keyed()).then_some(until);
        if let Err(error) = self.open(&Limit { until, stop: None })
            && until.is_none_or(|end| Instant::now() < end)
        {
            self.fail(&error);
        }
    }

    fn open(&self, limit: &Limit) -> Result<()> {
        if !self.sorts() {
            self.step(limit, &|_| true)?;
        }
        self.load(0, limit)?;
        self.state.lock().unwrap().open = true;
        Ok(())
    }

    pub fn keyed(&self) -> bool {
        !self.key.is_empty()
    }

    /// Without a key, SQLite sorts again for every page.
    fn sorts(&self) -> bool {
        self.order.is_some() && self.keyed()
    }

    fn patience(&self, stop: Option<Stop>) -> Limit {
        Limit {
            until: (!self.keyed()).then(|| Instant::now() + PATIENCE),
            stop,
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

    /// Only the first rows are known so far.
    pub fn sorting(&self) -> bool {
        self.sorts() && !self.state.lock().unwrap().done
    }

    fn get(&self, row: usize) -> Option<Arc<Row>> {
        let mut state = self.state.lock().unwrap();
        if row >= state.len {
            return None;
        }
        let page = row / PAGE;
        if let Some((_, rows)) = state.pages.iter().find(|(p, _)| *p == page) {
            return rows.get(row % PAGE).cloned();
        }
        if state.done || !self.sorts() {
            state.wanted.get_or_insert(page);
        }
        None
    }

    // Only what the latest frame lacks is still worth reading.
    pub fn forget(&self) {
        self.state.lock().unwrap().wanted = None;
    }

    /// The first page as read on the loader, for the width of each column.
    pub fn first(&self) -> Arc<[Arc<Row>]> {
        let state = self.state.lock().unwrap();
        state
            .pages
            .front()
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default()
    }

    /// Have the reader look for a row, unless it is in memory.
    pub fn seek(&self, seek: Option<Seek>) {
        let mut state = self.state.lock().unwrap();
        state.found = seek.as_ref().and_then(|seek| {
            Some(Found {
                row: self.known(&state, &seek.tests)?,
                exact: true,
                reveal: seek.reveal,
            })
        });
        state.seek = seek.filter(|_| state.found.is_none()).map(Arc::new);
    }

    fn known(&self, state: &State, tests: &[(String, Sql)]) -> Option<usize> {
        let (names, id): (Vec<_>, Vec<_>) = tests.iter().map(|(name, id)| (name, id)).unzip();
        if tests.is_empty() || !self.identity.iter().eq(names) {
            return None;
        }
        state.pages.iter().find_map(|(page, rows)| {
            let row = rows.iter().position(|r| r.id.iter().eq(id.iter().copied()));
            Some(page * PAGE + row?)
        })
    }

    pub fn sought(&self) -> Option<Arc<Seek>> {
        self.state.lock().unwrap().seek.clone()
    }

    pub fn found(&self) -> Option<Found> {
        self.state.lock().unwrap().found
    }

    /// The tests for a record that has been read before.
    pub fn record(&self, id: &[Sql]) -> Vec<(String, Sql)> {
        if id.len() != self.identity.len() {
            return vec![];
        }
        self.identity
            .iter()
            .cloned()
            .zip(id.iter().cloned())
            .collect()
    }

    /// Whether there is something to show.
    pub fn opened(&self) -> bool {
        self.state.lock().unwrap().open
    }

    /// Whether everything that was asked for can be shown.
    pub fn ready(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.error.is_some() || state.open && state.seek.is_none()
    }

    fn waiting(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.error.is_none() && (state.wanted.is_some() || state.seek.is_some() || !state.done)
    }

    // An empty bound is the start of the table.
    fn select(&self, columns: &str, bound: &[Sql], sorted: bool, limit: &str) -> String {
        let key = self.key.join(", ");
        let mut tests = vec![];
        if !bound.is_empty() {
            let marks = vec!["?"; bound.len()].join(", ");
            tests.push(format!("({key}) > ({marks})"));
        }
        tests.extend(self.condition());
        let mut sql = format!("SELECT {columns} FROM {}", self.table);
        if !tests.is_empty() {
            sql = format!("{sql} WHERE {}", tests.join(" AND "));
        }
        let order = self.order.as_ref().filter(|_| sorted);
        let mut terms: Vec<_> = order.iter().map(|(c, down)| order::sql(c, *down)).collect();
        terms.extend(self.key.iter().cloned());
        if !terms.is_empty() {
            sql = format!("{sql} ORDER BY {}", terms.join(", "));
        }
        format!("{sql} {limit}")
    }

    fn condition(&self) -> Option<String> {
        // The line break ends a comment.
        self.filter.as_ref().map(|f| format!("({f}\n)"))
    }

    /// All columns, then those that single out a record.
    fn identified(&self) -> String {
        [std::slice::from_ref(&self.columns), &self.identity]
            .concat()
            .join(", ")
    }

    fn read(&self, page: usize, cut: Cut, limit: &Limit) -> Result<Vec<Arc<Row>>> {
        let start = page * PAGE;
        let mut out = Vec::with_capacity(PAGE);
        let mut push = |r: Option<&rusqlite::Row>| -> Result<()> {
            let i = start + out.len();
            // A row can be deleted while the others are sorted.
            let gone = || Ok(Row::new(i as u32 + 1));
            let read = |r| row(i, r, cut, self.identity.len());
            out.push(Arc::new(r.map_or_else(gone, read)?));
            Ok(())
        };
        let columns = self.identified();
        let (sorted, bound) = {
            let state = self.state.lock().unwrap();
            let bound = match page.checked_sub(1) {
                Some(before) if self.keyed() && !self.sorts() => state.bounds.get(before).cloned(),
                _ => Some(vec![]),
            };
            (state.sorted.clone(), bound)
        };
        if let Some(sorted) = sorted {
            let key = self.key.join(", ");
            let marks = vec!["?"; self.key.len()].join(", ");
            let sql = format!(
                "SELECT {columns} FROM {} WHERE ({key}) = ({marks})",
                self.table
            );
            self.db.run(limit, |conn| {
                let mut statement = conn.prepare(&sql)?;
                for &place in sorted.places.iter().skip(start).take(PAGE) {
                    let width = self.key.len();
                    let key = &sorted.keys[place as usize * width..][..width];
                    let mut rows = statement.query(params_from_iter(key))?;
                    push(rows.next()?)?;
                }
                Ok(())
            })?;
            return Ok(out);
        }
        let Some(bound) = bound else {
            return Ok(vec![]);
        };
        let mut tail = format!("LIMIT {PAGE}");
        if !self.keyed() {
            tail = format!("{tail} OFFSET {start}");
        }
        let sql = self.select(&columns, &bound, true, &tail);
        self.query(&sql, &bound, limit, &mut |_, r| push(Some(r)))?;
        Ok(out)
    }

    fn query(
        &self,
        sql: &str,
        values: &[Sql],
        limit: &Limit,
        visit: &mut dyn FnMut(usize, &rusqlite::Row) -> Result<()>,
    ) -> Result<()> {
        self.db.run(limit, |conn| {
            let mut statement = conn.prepare(sql)?;
            let mut rows = statement.query(params_from_iter(values))?;
            let mut i = 0;
            while let Some(row) = rows.next()? {
                visit(i, row)?;
                i += 1;
            }
            Ok(())
        })
    }

    fn load(&self, page: usize, limit: &Limit) -> Result<()> {
        let has = |state: &State| state.pages.iter().any(|(p, _)| *p == page);
        if has(&self.state.lock().unwrap()) {
            return Ok(());
        }
        let rows = self.read(page, Cut::Preview, limit)?;
        let mut state = self.state.lock().unwrap();
        state.len = state.len.max(page * PAGE + rows.len());
        state.pages.push_back((page, rows.into()));
        if state.pages.len() > PAGES {
            state.pages.pop_front();
        }
        Ok(())
    }

    // Find where the next pages end. That is also how the rows are counted.
    fn step(&self, limit: &Limit, enough: &dyn Fn(&State) -> bool) -> Result<()> {
        if self.sorts() {
            return self.sort(limit);
        }
        if !self.keyed() {
            let rows = self.select("1", &[], false, &format!("LIMIT {}", UNKEYED + 1));
            let sql = format!("SELECT count(*) FROM ({rows})");
            let len = self.count(&sql, &[], limit)?;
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
            let sql = self.select(&self.key.join(", "), &bound, false, "");
            let mut statement = conn.prepare(&sql)?;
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
            state.len = state.bounds.len() * PAGE + rest;
            state.done = true;
            Ok(())
        })
    }

    // Sorting once and keeping the keys makes every page equally close.
    fn sort(&self, limit: &Limit) -> Result<()> {
        let Some((column, descending)) = &self.order else {
            return Ok(());
        };
        let columns = [std::slice::from_ref(column), &self.key]
            .concat()
            .join(", ");
        let (mut values, mut keys, mut size) = (vec![], Vec::<Sql>::new(), 0);
        let mut more = true;
        while more {
            // A writer has to wait for the end of a query.
            let start = Instant::now();
            let bound = keys[keys.len().saturating_sub(self.key.len())..].to_vec();
            let sql = self.select(&columns, &bound, false, "");
            more = self.db.run(limit, |conn| {
                let mut statement = conn.prepare(&sql)?;
                let mut rows = statement.query(params_from_iter(&bound))?;
                while let Some(r) = rows.next()? {
                    let value = order::Key::from(r.get_ref(0)?);
                    size += value.size();
                    if size > SORTED {
                        return Ok(false);
                    }
                    values.push(value);
                    for i in 1..=self.key.len() {
                        keys.push(r.get(i)?);
                    }
                    if values.len() % PAGE == 0 && start.elapsed() > SLICE {
                        return Ok(true);
                    }
                }
                Ok(false)
            })?;
        }
        if size > SORTED {
            let mut state = self.state.lock().unwrap();
            state.len = state.len.min(PAGE);
            (state.capped, state.done) = (true, true);
            return Ok(());
        }
        let places = order::places(values, *descending);
        let mut state = self.state.lock().unwrap();
        state.len = places.len();
        state.sorted = Some(Arc::new(Sorted { keys, places }));
        state.done = true;
        Ok(())
    }

    /// Count until this row is known or the table ends.
    pub fn reach(&self, row: usize, limit: &Limit, cancel: &dyn Fn() -> bool) -> Result<()> {
        loop {
            {
                let state = self.state.lock().unwrap();
                if state.done || state.len > row && !self.sorts() {
                    return Ok(());
                }
            }
            ensure!(!cancel(), "Cancelled");
            self.step(limit, &|state| state.len > row || cancel())?;
        }
    }

    fn count(&self, sql: &str, values: &[Sql], limit: &Limit) -> Result<usize> {
        self.db.run(limit, |conn| {
            Ok(conn.query_row(sql, params_from_iter(values), |r| r.get::<_, u32>(0))? as usize)
        })
    }

    /// The number of rows with these values.
    pub fn matching(&self, tests: &[(String, Sql)], limit: &Limit) -> Result<usize> {
        let (tests, values) = self.tests(tests);
        let sql = format!("SELECT count(*) FROM {} WHERE {tests}", self.table);
        self.count(&sql, &values, limit)
    }

    fn tests(&self, tests: &[(String, Sql)]) -> (String, Vec<Sql>) {
        let (tests, values): (Vec<_>, _) = (tests
            .iter()
            .cloned()
            .map(|(name, value)| (format!("{name} = ?"), value)))
        .unzip();
        let tests = tests.into_iter().chain(self.condition());
        (tests.collect::<Vec<_>>().join(" AND "), values)
    }

    /// The place of the first row that passes these tests.
    fn find(&self, tests: &[(String, Sql)], limit: &Limit) -> Result<Option<usize>> {
        if !self.keyed() || tests.is_empty() {
            return Ok(None);
        }
        let key = self.key.join(", ");
        let marks = vec!["?"; self.key.len()].join(", ");
        let (tests, values) = self.tests(tests);
        let sql = format!(
            "SELECT {key} FROM {} WHERE {tests} ORDER BY {key} LIMIT 1",
            self.table
        );
        let mut target = None;
        self.query(&sql, &values, limit, &mut |_, r| {
            let key = (0..self.key.len()).map(|i| r.get(i));
            target = Some(key.collect::<rusqlite::Result<Vec<Sql>>>()?);
            Ok(())
        })?;
        let Some(target) = target else {
            return Ok(None);
        };
        if self.sorts() {
            self.reach(0, limit, &|| false)?;
            let sorted = self.state.lock().unwrap().sorted.clone();
            return Ok(sorted.and_then(|sorted| {
                let mut keys = sorted.keys.chunks_exact(self.key.len());
                let place = keys.position(|key| *key == target)?;
                sorted.places.iter().position(|p| *p as usize == place)
            }));
        }
        // Only the database knows how its keys sort.
        let sql = format!(
            "SELECT count(*) FROM {} WHERE ({key}) = ({marks}) AND ({key}) <= ({marks})",
            self.table
        );
        let within = |page: usize| -> Result<bool> {
            let bound = self.state.lock().unwrap().bounds[page].clone();
            Ok(self.count(&sql, &[target.clone(), bound].concat(), limit)? > 0)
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
            self.reach((pages + PAGE) * PAGE, limit, &|| false)?;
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
        let mut tests = vec![format!("({key}) <= ({marks})")];
        let mut values = target;
        if let Some(before) = page.checked_sub(1) {
            tests.push(format!("({key}) > ({marks})"));
            values.extend(self.state.lock().unwrap().bounds[before].iter().cloned());
        }
        tests.extend(self.condition());
        let tests = tests.join(" AND ");
        let sql = format!("SELECT count(*) FROM {} WHERE {tests}", self.table);
        let count = self.count(&sql, &values, limit)?;
        Ok((page * PAGE + count).checked_sub(1))
    }

    fn resolve(&self, seek: &Arc<Seek>, limit: &Limit) -> Result<()> {
        let row = self.find(&seek.tests, limit)?;
        if row.is_none() {
            self.reach(seek.near, limit, &|| false)?;
        }
        let last = self.state.lock().unwrap().len.saturating_sub(1);
        let found = Found {
            row: row.unwrap_or(seek.near.min(last)),
            exact: row.is_some(),
            reveal: seek.reveal,
        };
        self.load(found.row / PAGE, limit)?;
        let mut state = self.state.lock().unwrap();
        if state.seek.as_ref().is_some_and(|s| Arc::ptr_eq(s, seek)) {
            state.seek = None;
            state.found = Some(found);
        }
        Ok(())
    }

    /// Do what is most urgent. Returns false if that was only counting.
    fn advance(self: &Arc<Self>, stop: &Stop, slice: Duration) -> Result<bool> {
        let limit = self.patience(Some(stop.clone()));
        let (open, wanted, seek) = {
            let mut state = self.state.lock().unwrap();
            let open = state.open;
            let wanted = state.wanted.take_if(|_| open);
            (open, wanted, state.seek.clone())
        };
        if !open {
            self.open(&limit)?;
        } else if let Some(page) = wanted {
            self.load(page, &limit)?;
        } else if let Some(seek) = seek {
            self.resolve(&seek, &limit)?;
        } else {
            let start = Instant::now();
            let urgent = |s: &State| s.wanted.is_some() || s.seek.is_some();
            let (shown, stop) = (self.clone(), stop.clone());
            let limit = Limit {
                // Values read for an order are of no use until all are there.
                stop: Some(Arc::new(move || {
                    stop() || !shown.sorts() && urgent(&shown.state.lock().unwrap())
                })),
                ..limit
            };
            self.step(&limit, &|s| urgent(s) || start.elapsed() > slice)?;
            return Ok(!self.waiting());
        }
        Ok(true)
    }

    /// Whether there is such a row, which is in memory from then on.
    pub fn fetch(self: &Arc<Self>, row: usize, stop: &Stop) -> bool {
        if self.get(row).is_none() {
            self.seek(Some(Seek {
                tests: vec![],
                near: row,
                reveal: false,
            }));
            self.settle(stop);
            self.seek(None);
        }
        self.get(row).is_some()
    }

    /// Wait until everything that was asked for can be shown.
    pub fn settle(self: &Arc<Self>, stop: &Stop) {
        while !self.ready() && !stop() {
            if let Err(error) = self.advance(stop, SLICE)
                && !error.is::<Stopped>()
            {
                self.fail(&error);
            }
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
            // One more tells whether these are all.
            let count = (UNKEYED + 1).min(end.saturating_add(1));
            let count = count.saturating_sub(start);
            let tail = format!("LIMIT {count} OFFSET {start}");
            let sql = self.select(&self.columns, &[], true, &tail);
            return self.query(&sql, &[], &self.patience(None), &mut |i, r| {
                ensure!(!cancel(), "Cancelled");
                ensure!(start + i < UNKEYED, "A view is read up to row {UNKEYED}");
                visit(start + i, &row(start + i, r, cut, 0)?)
            });
        }
        for page in start / PAGE..=end / PAGE {
            let first = page * PAGE;
            self.reach(first, &Limit::default(), cancel)?;
            ensure!(!cancel(), "Cancelled");
            let rows = self.read(page, cut, &Limit::default())?;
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

    /// Visit every row, but not in order if there is a faster way.
    pub fn all(
        &self,
        cut: Cut,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &Row) -> Result<()>,
    ) -> Result<()> {
        if !self.sorts() {
            return self.each(0..=usize::MAX, cut, cancel, visit);
        }
        self.reach(0, &Limit::default(), cancel)?;
        let Some(sorted) = self.state.lock().unwrap().sorted.clone() else {
            self.each(0..=PAGE - 1, cut, cancel, visit)?;
            bail!("Too large to sort");
        };
        let mut rows = vec![0; sorted.places.len()];
        for (row, place) in sorted.places.iter().enumerate() {
            rows[*place as usize] = row;
        }
        let limit = format!("LIMIT {PAGE}");
        let mut bound: &[Sql] = &[];
        let keys = sorted.keys.chunks(self.key.len() * PAGE);
        for (rows, keys) in rows.chunks(PAGE).zip(keys) {
            let sql = self.select(&self.columns, bound, false, &limit);
            self.query(&sql, bound, &Limit::default(), &mut |i, r| {
                ensure!(!cancel(), "Cancelled");
                let Some(&place) = rows.get(i) else {
                    return Ok(());
                };
                visit(place, &row(place, r, cut, 0)?)
            })?;
            bound = &keys[keys.len() - self.key.len()..];
        }
        Ok(())
    }

    /// One whole value as it is stored, or none for NULL. The record says more
    /// than its place, which can be taken over by another.
    pub fn value(&self, column: &str, id: &[Sql], row: usize) -> Result<Option<Vec<u8>>> {
        let mut found = None;
        self.one(column, id, row, &mut |r| {
            let data = r.get_ref(0)?;
            found = match data {
                ValueRef::Null => None,
                ValueRef::Text(data) | ValueRef::Blob(data) => {
                    ensure!(data.len() as u64 <= MEMORY, "This value exceeds 256 MiB");
                    Some(data.to_vec())
                }
                _ => Some(value(data, Cut::Whole).text.into_string().into()),
            };
            Ok(())
        })?;
        Ok(found)
    }

    /// The same for all of its values.
    pub fn whole(&self, id: &[Sql], at: usize) -> Result<Row> {
        let mut found = Row::new(0);
        self.one(&self.columns, id, at, &mut |r| {
            found = row(at, r, Cut::Text, 0)?;
            Ok(())
        })?;
        Ok(found)
    }

    fn one(
        &self,
        columns: &str,
        id: &[Sql],
        row: usize,
        visit: &mut dyn FnMut(&rusqlite::Row) -> Result<()>,
    ) -> Result<()> {
        let tests = self.record(id);
        let (sql, values) = if tests.is_empty() || id.contains(&Sql::Null) {
            let tail = format!("LIMIT 1 OFFSET {row}");
            (self.select(columns, &[], true, &tail), vec![])
        } else {
            let (names, values): (Vec<_>, _) = tests.into_iter().unzip();
            let tests: Vec<_> = names.iter().map(|name| format!("{name} = ?")).collect();
            let tests = tests.join(" AND ");
            let sql = format!("SELECT {columns} FROM {} WHERE {tests} LIMIT 1", self.table);
            (sql, values)
        };
        let mut found = false;
        self.query(&sql, &values, &self.patience(None), &mut |_, r| {
            found = true;
            visit(r)
        })?;
        ensure!(found, "This row no longer exists");
        Ok(())
    }

    /// Read the whole table once, for comparing it. The identity of each row
    /// follows its values.
    pub fn scan(
        &self,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &rusqlite::Row) -> Result<()>,
    ) -> Result<()> {
        let sql = self.select(&self.identified(), &[], false, "");
        self.query(&sql, &[], &Limit::default(), &mut |i, r| {
            ensure!(i % PAGE != 0 || !cancel(), "Cancelled");
            visit(i, r)
        })
    }
}

/// The last `identity` values of a row single it out.
fn row(i: usize, r: &rusqlite::Row, cut: Cut, identity: usize) -> Result<Row> {
    let mut row = Row::new(i as u32 + 1);
    let columns = r.as_ref().column_count() - identity;
    for col in 0..columns {
        row.push(col, value(r.get_ref(col)?, cut));
    }
    row.id = self::identity(r, columns)?;
    Ok(row)
}

/// The values from this column on, unless they are too long to be retained in
/// the navigation history.
pub fn identity(r: &rusqlite::Row, start: usize) -> Result<Box<[Sql]>> {
    let id = (start..r.as_ref().column_count()).map(|i| r.get(i));
    let id: Vec<Sql> = id.collect::<rusqlite::Result<_>>()?;
    let short = |value: &Sql| match value {
        Sql::Text(text) => text.len() <= 128,
        Sql::Blob(data) => data.len() <= 128,
        _ => true,
    };
    let id = if id.iter().all(short) { id } else { vec![] };
    Ok(id.into())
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
                    let left = abandon.clone();
                    let stop: Stop = Arc::new(move || left.load(Ordering::Acquire));
                    match caught(|| pager.advance(&stop, slice)).flatten() {
                        Ok(true) => ctx.request_repaint(),
                        Ok(false) => {
                            // Resuming can mean to sort again, so do so less and less.
                            slice = (slice * 2).min(Duration::from_secs(1));
                            ctx.request_repaint_after(Duration::from_millis(100));
                        }
                        Err(error) if error.is::<Stopped>() => (),
                        Err(error) => {
                            pager.fail(&error);
                            ctx.request_repaint();
                        }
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
