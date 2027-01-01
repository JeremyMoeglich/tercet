//! Two versions of delimited text, of any size. Comparing them keeps a hash of
//! each record. Only those that differ are read again, and like the rows of a
//! single file they are put together when they come into view.
use super::{
    Point, Row,
    compare::{self, Headers},
    database::Cut,
    delimited::{Field, Page, Records},
    survey::{Counts, Extents, heading},
};
use crate::{diff, document::Side};
use anyhow::{Context as _, Result, ensure};
use imara_diff::Hunk;
use indexmap::IndexSet;
use std::{
    collections::VecDeque,
    hash::{BuildHasher, Hash, Hasher, RandomState},
    ops::{Range, RangeInclusive},
    sync::{Arc, Mutex},
};

/// Rows are put together in groups of this size.
const GROUP: usize = 32;
/// Groups to keep.
const SHOWN: usize = 16;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Same,
    /// What both have is the same, but one version has more columns.
    Wider,
    /// Both versions have a row, one after the other.
    Changed,
    /// Only this version has the record.
    Only(usize),
}

/// Records of the same kind that follow each other.
struct Run {
    /// The first row, and the first record of each version.
    row: usize,
    at: [usize; 2],
    kind: Kind,
}

pub struct Pairs {
    sides: [Records; 2],
    pub headers: Option<Headers>,
    runs: Vec<Run>,
    pub len: usize,
    shown: Mutex<VecDeque<Page>>,
}

/// The hash of each record, and of the value that names it unless those aren't
/// unique.
struct Digest {
    records: Vec<u64>,
    keys: Option<IndexSet<u64>>,
}

impl Digest {
    /// Of some columns in this order, or all.
    fn of(
        records: &Records,
        columns: Option<&[u32]>,
        key: usize,
        state: &RandomState,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let mut digest = Self {
            records: vec![],
            keys: Some(IndexSet::new()),
        };
        let mut hash = state.build_hasher();
        records.cells(None, cancel, &mut |field| {
            if columns.is_none_or(|columns| columns.binary_search(&(field.col as u32)).is_ok()) {
                field.text.hash(&mut hash);
            }
            let keyed = field.col == key && !field.text.is_empty();
            if let Some(keys) = &mut digest.keys
                && (keyed && !keys.insert(state.hash_one(field.text))
                    || field.last && keys.len() <= field.place.record)
            {
                digest.keys = None;
            }
            if field.last {
                let hash = std::mem::replace(&mut hash, state.build_hasher());
                digest.records.push(hash.finish());
            }
            Ok(())
        })?;
        Ok(digest)
    }
}

/// Goes through the records of one version.
struct Cursor<'a> {
    records: &'a Records,
    page: Option<Page>,
}

impl Cursor<'_> {
    fn row(&mut self, record: usize) -> Result<&Arc<Row>> {
        let there = |(first, rows): &Page| (*first..first + rows.len()).contains(&record);
        if !self.page.as_ref().is_some_and(there) {
            self.page = self.records.page(record, Cut::Whole)?;
        }
        let (first, rows) = self.page.as_ref().context("The file has changed")?;
        rows.get(record - first).context("The file has changed")
    }
}

impl Pairs {
    /// Also returns the changed cells.
    pub fn new(
        sides: [Records; 2],
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<(Self, Vec<Point>)> {
        let mut names = [vec![], vec![]];
        for (side, records) in sides.iter().enumerate() {
            let counts = &records.surveyed(cancel, |_| false)?.counts;
            let first = records.get(0).filter(|row| counts.all(row.cells.len()));
            let cells = first.iter().flat_map(|row| &row.cells);
            names[side] = cells.map(|cell| cell.value.text.clone()).collect();
        }
        let headers = Headers::of(names.each_ref().map(|names| &names[..]));
        let state = RandomState::new();
        let digest = |side: usize| {
            let wide = headers.as_ref().filter(|h| h.narrow != side);
            let columns = wide.map(|h| &h.slots[..]);
            let key = columns.map_or(0, |slots| slots[0] as usize);
            Digest::of(&sides[side], columns, key, &state, cancel).context(Side(side))
        };
        let [old, new] = std::thread::scope(|scope| {
            let old = scope.spawn(|| digest(0));
            let new = digest(1);
            let old = old.join();
            [
                old.unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                new,
            ]
        });
        let (old, new) = (old?, new?);
        ensure!(!cancel(), "Cancelled");
        let gaps = compare::gaps([old.keys, new.keys], [&old.records, &new.records]);
        let mut pairs = Self {
            sides,
            headers,
            runs: vec![],
            len: 0,
            shown: Default::default(),
        };
        let mut edits = pairs.align([&old.records, &new.records], gaps);
        pairs.edits(&mut edits, cancel)?;
        edits.sort_unstable();
        Ok((pairs, edits))
    }

    /// Put the records in rows. Returns those that only one version has.
    fn align(&mut self, records: [&[u64]; 2], gaps: Vec<Hunk>) -> Vec<Point> {
        let mut edits = vec![];
        let equal = [Kind::Same, Kind::Wider][usize::from(self.headers.is_some())];
        for (at, pair) in diff::align(records.map(|r| vec![(); r.len()]), gaps) {
            let at = at.map(|i| i as usize);
            let kind = match pair {
                [Some(()), Some(())] if records[0][at[0]] == records[1][at[1]] => equal,
                [Some(()), Some(())] => Kind::Changed,
                [old, _] => Kind::Only(usize::from(old.is_none())),
            };
            let row = self.len;
            if self.runs.last().is_none_or(|run| run.kind != kind) {
                self.runs.push(Run { row, at, kind });
            }
            if matches!(kind, Kind::Only(_)) {
                let (sheet, col) = (0, 0);
                edits.push(Point { sheet, row, col });
            }
            self.len += if kind == Kind::Changed { 2 } else { 1 };
        }
        edits
    }

    /// One stop for each changed cell, and for each column only one version has.
    fn edits(&self, edits: &mut Vec<Point>, cancel: &dyn Fn() -> bool) -> Result<()> {
        let sheet = 0;
        if let Some(h) = &self.headers {
            let extra = (0..h.columns).filter(|col| h.extra(*col as u32));
            edits.extend(extra.map(|col| Point { sheet, row: 0, col }));
        }
        let [mut old, mut new] = self.cursors();
        for (i, run) in self.runs.iter().enumerate() {
            if run.kind != Kind::Changed {
                continue;
            }
            for (n, row) in self.rows(i).step_by(2).enumerate() {
                ensure!(!cancel(), "Cancelled");
                let (old, new) = (old.row(run.at[0] + n)?, new.row(run.at[1] + n)?);
                let most = old.cells.len().max(new.cells.len());
                for col in 0..most {
                    let [a, b] = [(0, old), (1, new)].map(|(side, row)| {
                        let col = self.original(side, col as u32);
                        row.cell(col?).map(|cell| &cell.value.text)
                    });
                    let extra = self.headers.as_ref().is_some_and(|h| h.extra(col as u32));
                    if a != b && !extra {
                        edits.push(Point { sheet, row, col });
                    }
                }
            }
        }
        Ok(())
    }

    /// The column in one version.
    fn original(&self, side: usize, col: u32) -> Option<u32> {
        match &self.headers {
            Some(h) if h.narrow == side => h.original(col),
            _ => Some(col),
        }
    }

    /// The column on screen.
    fn shown(&self, side: usize, col: usize) -> usize {
        match &self.headers {
            Some(h) if h.narrow == side => h.slots[col] as usize,
            _ => col,
        }
    }

    fn cursors(&self) -> [Cursor<'_>; 2] {
        (self.sides.each_ref()).map(|records| Cursor {
            records,
            page: None,
        })
    }

    /// The rows of a run.
    fn rows(&self, run: usize) -> Range<usize> {
        let next = self.runs.get(run + 1);
        self.runs[run].row..next.map_or(self.len, |run| run.row)
    }

    fn read(&self, cursors: &mut [Cursor; 2], row: usize) -> Result<Arc<Row>> {
        let run = self.runs.partition_point(|run| run.row <= row) - 1;
        let run = &self.runs[run];
        let n = row - run.row;
        let mut own = |side: usize, n: usize| -> Result<Row> {
            let mut row = Row::clone(cursors[side].row(run.at[side] + n)?);
            row.side = side;
            for cell in &mut row.cells {
                cell.col = self.shown(side, cell.col as usize) as u32;
            }
            Ok(row)
        };
        let row = match (run.kind, &self.headers) {
            (Kind::Changed, _) => {
                let side = n % 2;
                let mut row = own(side, n / 2)?;
                row.mark(Some(&own(1 - side, n / 2)?));
                row
            }
            (Kind::Wider, Some(h)) => {
                let mut row = own(1 - h.narrow, n)?;
                row.mark(Some(&own(h.narrow, n)?));
                (row.changed, row.paired) = (false, false);
                row
            }
            (Kind::Only(side), _) => {
                let mut row = own(side, n)?;
                row.mark(None);
                row
            }
            (Kind::Same | Kind::Wider, _) => return Ok(cursors[1].row(run.at[1] + n)?.clone()),
        };
        Ok(row.into())
    }

    pub fn get(&self, row: usize) -> Option<Arc<Row>> {
        let get = |(first, rows): &Page| rows.get(row.checked_sub(*first)?).cloned();
        let mut shown = self.shown.lock().unwrap();
        if let Some(row) = shown.iter().find_map(get) {
            return Some(row);
        }
        let first = row / GROUP * GROUP;
        let mut cursors = self.cursors();
        let rows = (first..self.len.min(first + GROUP)).map(|row| self.read(&mut cursors, row));
        // A file can be cut short before it is read again.
        let page = (first, rows.collect::<Result<_>>().ok()?);
        let row = get(&page);
        shown.push_back(page);
        if shown.len() > SHOWN {
            shown.pop_front();
        }
        row
    }

    pub fn each(
        &self,
        range: RangeInclusive<usize>,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &Row) -> Result<()>,
    ) -> Result<()> {
        let mut cursors = self.cursors();
        for row in *range.start()..self.len.min(range.end().saturating_add(1)) {
            ensure!(!cancel(), "Cancelled");
            visit(row, &*self.read(&mut cursors, row)?)?;
        }
        Ok(())
    }

    /// The row with a record of one version, and whether it shows that one.
    fn row_of(&self, side: usize, record: usize) -> (usize, bool) {
        let run = self.runs.partition_point(|run| run.at[side] <= record);
        let run = &self.runs[run - 1];
        let n = record - run.at[side];
        let shown = self.headers.as_ref().map_or(1, |h| 1 - h.narrow);
        match run.kind {
            Kind::Changed => (run.row + 2 * n + side, true),
            Kind::Only(_) => (run.row + n, true),
            Kind::Same | Kind::Wider => (run.row + n, side == shown),
        }
    }

    /// The row with this record of one version.
    pub fn position(&self, side: usize, record: usize) -> Option<usize> {
        (record < self.sides[side].len()).then(|| self.row_of(side, record).0)
    }

    /// Tell the row and column of each match on show.
    pub fn find(
        &self,
        re: &regex::Regex,
        near: Option<&regex::Regex>,
        cancel: &dyn Fn() -> bool,
        found: &mut dyn FnMut(usize, usize),
    ) -> Result<()> {
        for (side, records) in self.sides.iter().enumerate() {
            let mut at = (usize::MAX, (0, false));
            records.cells(near, cancel, &mut |field: Field| {
                let record = field.place.record;
                if at.0 != record {
                    at = (record, self.row_of(side, record));
                }
                let (row, shown) = at.1;
                if shown && re.is_match(&String::from_utf8_lossy(field.text)) {
                    found(row, self.shown(side, field.col));
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The records of one version whose first column says this.
    pub fn named(&self, side: usize, name: &str, cancel: &dyn Fn() -> bool) -> Vec<usize> {
        let key = self.headers.as_ref().map_or(0, |h| h.slots[0]);
        let Some(key) = self.original(side, key) else {
            return vec![];
        };
        self.sides[side].named(key, name, cancel)
    }

    /// The row and column at a line and column of one version.
    pub fn at(
        &self,
        side: usize,
        at: (u32, u32),
        stop: &dyn Fn() -> bool,
    ) -> Option<(usize, usize)> {
        let (record, col) = self.sides[side].at(at, stop)?;
        Some((self.row_of(side, record).0, self.shown(side, col)))
    }

    /// The fields that most records have, the rows that name the columns and
    /// what those take.
    pub fn survey(&self) -> (Option<usize>, Range<usize>, Extents) {
        let (mut counts, mut extents) = (Counts::default(), Extents::default());
        for (side, records) in self.sides.iter().enumerate() {
            let survey = records.survey();
            counts.merge(&survey.counts);
            for (col, extent) in survey.extents().columns() {
                extents.add(self.shown(side, col) as u32, extent);
            }
        }
        let usual = counts.usual();
        (usual, heading(usual, |row| self.get(row)), extents)
    }
}

#[test]
fn versions_pair_up_whatever_their_size() -> Result<()> {
    use crate::{format::FileInfo, pages::Source, table::Table};
    let long = |end: &str| format!("id,text\n1,{}{end}\n2,same\n", "x".repeat(10_000));
    let rows = |old: String, new: String| -> Result<_> {
        let mut inputs = [old, new].map(|text| Some(Source::bytes(text.into_bytes())));
        let info = FileInfo::detect("a.csv", &inputs, 0);
        let table = Table::load(&mut inputs, info, 0, &|| false)?;
        let rows = (0..).map_while(|row| table.sheets[0].rows.get(row));
        let signs = rows.map(|row| match (row.changed, row.side) {
            (false, _) => ' ',
            (true, 0) => '-',
            (true, _) => '+',
        });
        Ok((signs.collect::<String>(), table.edits.len()))
    };
    // The difference is beyond what a cell shows.
    assert_eq!(rows(long("a"), long("b"))?, (" -+ ".into(), 1));
    assert_eq!(rows(String::new(), long(""))?, ("+++".into(), 3));
    assert_eq!(rows(long(""), String::new())?, ("---".into(), 3));
    assert_eq!(rows(String::new(), String::new())?, (String::new(), 0));
    // Rows only count as the same if a new column is all that differs.
    let wider = |second: &str| format!("id,new,name\n1,x,a\n2,x,{second}\n");
    let old = "id,name\n1,a\n2,b\n";
    assert_eq!(rows(old.into(), wider("b"))?, ("   ".into(), 1));
    assert_eq!(rows(old.into(), wider("c"))?, ("  -+".into(), 2));
    Ok(())
}
