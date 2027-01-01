//! What a table looks like as a whole: how many fields its records have and
//! what each column takes to show. Anything less than all rows would cut off
//! the values, or the columns, that only come later.
use super::{
    Cell, Column, LONG, Row,
    order::{self, Tally},
    pixels,
};
use std::{collections::BTreeMap, ops::Range, sync::Arc};
use unicode_width::UnicodeWidthStr;

/// No column gets wider than this many characters.
const WIDEST: usize = 160;

#[derive(Clone, Default)]
pub struct Extent {
    shown: bool,
    pub width: usize,
    /// What the heading takes, if that is more.
    pub heading: usize,
    /// Whether the values read as numbers.
    pub numeric: Option<bool>,
}

/// What the columns take, by their index.
#[derive(Clone, Default)]
pub struct Extents(Vec<Extent>);

impl Extents {
    pub fn column(&mut self, col: u32) -> &mut Extent {
        let col = col as usize;
        if self.0.len() <= col {
            self.0.resize_with(col + 1, Default::default);
        }
        self.0[col].shown = true;
        &mut self.0[col]
    }

    /// What is in a column takes this too.
    pub fn add(&mut self, col: u32, other: &Extent) {
        let extent = self.column(col);
        extent.width = extent.width.max(other.width);
        extent.heading = extent.heading.max(other.heading);
        extent.numeric = match (extent.numeric, other.numeric) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => a.or(b),
        };
    }

    pub fn columns(&self) -> impl Iterator<Item = (usize, &Extent)> {
        let columns = self.0.iter().enumerate();
        columns.filter(|(_, extent)| extent.shown)
    }

    pub fn layout(&self) -> Vec<Column> {
        let mut next = 0;
        let columns = self.columns().map(|(index, extent)| {
            let gap = if index > next { 10. } else { 0. };
            next = index + 1;
            Column {
                index: index as u32,
                gap,
                width: pixels(extent.width.clamp(7, LONG)),
                wanted: pixels(extent.width.max(extent.heading).max(7)),
                numeric: extent.numeric == Some(true),
                late: false,
            }
        });
        columns.collect()
    }
}

/// The room a value takes in a cell.
pub fn width(text: &str) -> usize {
    if text.is_ascii() {
        text.len().min(WIDEST)
    } else {
        text[..text.floor_char_boundary(WIDEST)].width()
    }
}

/// How many records have how many fields. Those that can be comments only
/// matter if there are no others.
#[derive(Clone, Default)]
pub struct Counts(BTreeMap<usize, (u64, u64)>);

impl Counts {
    pub fn add(&mut self, fields: usize, hashed: bool) {
        let (sure, all) = self.0.entry(fields).or_default();
        *sure += u64::from(!hashed);
        *all += 1;
    }

    pub fn merge(&mut self, other: &Self) {
        for (fields, (sure, all)) in &other.0 {
            let count = self.0.entry(*fields).or_default();
            *count = (count.0 + sure, count.1 + all);
        }
    }

    /// How many fields most records have.
    pub fn usual(&self) -> Option<usize> {
        let usual = self.0.iter().max_by_key(|(_, count)| **count);
        usual.map(|(fields, _)| *fields)
    }

    /// The most fields of any record.
    pub fn most(&self) -> usize {
        self.0.last_key_value().map_or(0, |(fields, _)| *fields)
    }

    /// Whether all records have this many.
    pub fn all(&self, fields: usize) -> bool {
        self.0.len() == 1 && self.0.contains_key(&fields)
    }
}

/// The rows that name the columns. A title and comments can come before those.
/// Data on the first line is no heading.
pub fn heading(usual: Option<usize>, row: impl Fn(usize) -> Option<Arc<Row>>) -> Range<usize> {
    let width = |r: &Arc<Row>| Some(r.cells.len());
    let above = |r: &Arc<Row>| width(r) != usual && (r.cells.len() == 1 || r.comment(usual));
    let above = (0..).map_while(&row).take_while(above).count();
    let first = row(above).filter(|r| width(r) == usual);
    let start = if first.is_some() { above } else { 0 };
    let number = row(start).map(|r| r.number);
    let names = (start..).map_while(&row);
    let names: Vec<_> = names.take_while(|r| Some(r.number) == number).collect();
    // Years are numbers too, and name columns.
    let data = |c: &Cell| {
        let text = c.value.text.trim();
        order::numeric(text) && !text.bytes().all(|b| b.is_ascii_digit())
    };
    let named = !names.iter().any(|r| r.cells.iter().any(data));
    start..start + if named { names.len() } else { 0 }
}

/// The values of one column in all records.
#[derive(Clone, Default)]
struct Values {
    width: usize,
    tally: Tally,
}

impl Values {
    fn merge(&mut self, other: &Self) {
        self.width = self.width.max(other.width);
        self.tally.merge(&other.tally);
    }
}

fn of(columns: &mut Vec<Values>, col: usize) -> &mut Values {
    if columns.len() <= col {
        columns.resize_with(col + 1, Default::default);
    }
    &mut columns[col]
}

/// The records of a file up to some point.
#[derive(Clone, Default)]
pub struct Survey {
    pub counts: Counts,
    columns: Vec<Values>,
    /// Records that start like a comment. Whether they are any depends on how
    /// many fields the others have. A comment runs past its column anyway.
    hashed: BTreeMap<usize, Vec<Values>>,
    /// How many records this is about.
    pub records: usize,
    pub complete: bool,
    /// The record being read, if it starts like a comment.
    held: Option<Vec<String>>,
}

impl Survey {
    /// The next field. The rows of a heading take room but are no values.
    pub fn add(&mut self, heading: &Range<usize>, field: &super::delimited::Field) {
        let record = field.place.record;
        if field.col == 0 {
            self.held = field.text.starts_with(b"#").then(Vec::new);
        }
        let text = String::from_utf8_lossy(field.text);
        if let Some(held) = &mut self.held {
            held.push(text.into_owned());
        } else if record >= heading.start {
            let column = of(&mut self.columns, field.col);
            column.width = column.width.max(width(&text));
            if record >= heading.end {
                column.tally.add(&text);
            }
        }
        if !field.last {
            return;
        }
        let fields = field.col + 1;
        let held = self.held.take();
        self.counts.add(fields, held.is_some());
        self.records = record + 1;
        let held = held.filter(|_| record >= heading.start);
        for (col, text) in held.into_iter().flatten().enumerate() {
            let column = of(self.hashed.entry(fields).or_default(), col);
            column.width = column.width.max(width(&text));
            if record >= heading.end {
                column.tally.add(&text);
            }
        }
    }

    /// For the records further down.
    pub fn after(&self) -> Self {
        let values = |columns: &Vec<Values>| {
            let columns = columns.iter().map(|column| Values {
                width: 0,
                tally: column.tally.after(),
            });
            columns.collect()
        };
        Self {
            columns: values(&self.columns),
            hashed: self.hashed.iter().map(|(n, v)| (*n, values(v))).collect(),
            ..Self::default()
        }
    }

    /// Add the records that come next.
    pub fn merge(&mut self, next: Self) {
        self.counts.merge(&next.counts);
        for (col, values) in next.columns.iter().enumerate() {
            of(&mut self.columns, col).merge(values);
        }
        for (fields, columns) in next.hashed {
            let here = self.hashed.entry(fields).or_default();
            for (col, values) in columns.iter().enumerate() {
                of(here, col).merge(values);
            }
        }
        self.records = self.records.max(next.records);
    }

    fn values(&self, col: usize) -> Values {
        let mut values = self.columns.get(col).cloned().unwrap_or_default();
        let hashed = self
            .counts
            .usual()
            .and_then(|n| self.hashed.get(&n)?.get(col));
        if let Some(hashed) = hashed {
            values.merge(hashed);
        }
        values
    }

    pub fn reading(&self, col: u32) -> order::Reading {
        self.values(col as usize).tally.reading()
    }

    pub fn extents(&self) -> Extents {
        let mut extents = Extents::default();
        for col in 0..self.counts.most() {
            let values = self.values(col);
            let extent = extents.column(col as u32);
            extent.width = values.width;
            extent.numeric = values.tally.numeric();
        }
        extents
    }
}
