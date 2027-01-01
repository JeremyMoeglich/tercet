//! Keep physical coordinates and pair only comparable cells across versions.
use super::{Cell, Change, Field, Kind, Point, Row, Sheet, Value, pager::Rows};
use crate::diff;
use imara_diff::{Hunk, InternedInput};
use indexmap::IndexSet;
use std::{collections::HashMap, hash::Hash};

impl Row {
    pub(super) fn mark(&mut self, other: Option<&Row>) {
        self.changed = true;
        self.paired = other.is_some();
        for c in &mut self.cells {
            let before = other.and_then(|r| r.cell(c.col)).map(|c| &c.value);
            if before == Some(&c.value) {
                continue;
            }
            // A formula can change while its saved result stays identical.
            let formula =
                before.is_some_and(|v| v.formula != c.value.formula && v.text == c.value.text);
            let text = c.value.display(formula);
            let previous = before.map_or("", |v| v.display(formula));
            let prefix = text
                .bytes()
                .zip(previous.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            c.change = Some(Change {
                formula,
                kind: before.is_some_and(|v| v.kind != c.value.kind && v.text == c.value.text),
                prefix: text.floor_char_boundary(prefix) as u32,
            });
        }
    }
}

// A column insertion shouldn't turn every later value into a
// replacement. Only align rectangular files with unique, nonempty
// headings where one header is a subsequence of the other.
#[derive(Clone)]
pub(super) struct Headers {
    pub(super) narrow: usize,
    pub(super) slots: Vec<u32>,
    /// How many the other version has.
    pub(super) columns: usize,
}

impl Headers {
    /// By the names of all columns in each version.
    pub(super) fn of(names: [&[Box<str>]; 2]) -> Option<Self> {
        let [a, b] = names.map(<[_]>::len);
        if a == b || a.min(b) < 2 {
            return None;
        }
        let narrow = usize::from(b < a);
        let fields = |side: usize| {
            let fields: IndexSet<_> = names[side].iter().collect();
            (fields.len() == names[side].len() && !names[side].contains(&"".into()))
                .then_some(fields)
        };
        let wide = fields(1 - narrow)?;
        let slots = fields(narrow)?
            .iter()
            .map(|&name| wide.get_index_of(name).map(|i| i as u32))
            .collect::<Option<Vec<_>>>()?;
        slots.is_sorted().then_some(Self {
            narrow,
            slots,
            columns: a.max(b),
        })
    }

    fn align(rows: &mut [Vec<Row>; 2]) -> Option<Self> {
        let names = rows.each_ref().map(|rows| {
            let h = rows.first().map_or(&[][..], |row| &row.cells);
            let named = rows.first().is_some_and(|row| row.number == 1)
                && h.iter()
                    .all(|c| c.value.kind == Kind::Text && c.value.formula.is_none())
                && rows.iter().all(|row| {
                    row.cells.len() == h.len()
                        && row
                            .cells
                            .last()
                            .is_some_and(|c| c.col as usize + 1 == h.len())
                });
            let names = h.iter().filter(|_| named);
            names.map(|c| c.value.text.clone()).collect::<Vec<_>>()
        });
        let headers = Self::of(names.each_ref().map(|names| &names[..]))?;
        for r in &mut rows[headers.narrow] {
            for (c, &col) in r.cells.iter_mut().zip(&headers.slots) {
                c.col = col
            }
        }
        Some(headers)
    }
    pub(super) fn original(&self, col: u32) -> Option<u32> {
        self.slots.binary_search(&col).ok().map(|i| i as u32)
    }
    pub(super) fn extra(&self, col: u32) -> bool {
        self.original(col).is_none()
    }
}

// When a record is inserted, identical addresses can refer to entirely
// different rows. Only use the first shared column if it is complete,
// unique, and mostly shared. Keep the original worksheet coordinates.
fn keys(rows: &[Row], col: u32) -> Option<IndexSet<&Value>> {
    let mut keys = IndexSet::new();
    for row in rows {
        let v = &row.cell(col)?.value;
        if v.text.is_empty() || v.formula.is_some() || !keys.insert(v) {
            return None;
        }
    }
    Some(keys)
}

fn hunks<T: Hash + Eq>(
    before: impl Iterator<Item = T>,
    after: impl Iterator<Item = T>,
) -> imara_diff::Diff {
    let mut input = InternedInput::default();
    input.update_before(before.map(Some));
    input.update_after(after.map(Some));
    diff::compute(&input)
}

/// Where records came or went, by the values that name them.
fn keyed_gaps<K: Hash + Eq>([a, b]: [Option<IndexSet<K>>; 2]) -> Option<Vec<Hunk>> {
    let (a, b) = (a?, b?);
    let named = a.len().min(b.len()) >= 3
        && !a.iter().eq(&b)
        && a.first() == b.first()
        && a.intersection(&b).count() * 2 > a.len().min(b.len());
    // An in-place key correction is still a cell edit. Only break
    // the pairing where a run gained or lost rows.
    named.then(|| uneven(hunks(a.into_iter(), b.into_iter())))
}

fn uneven(diff: imara_diff::Diff) -> Vec<Hunk> {
    let hunks = diff.hunks();
    hunks.filter(|h| h.before.len() != h.after.len()).collect()
}

/// The same for all records by their hashes.
pub(super) fn gaps(keys: [Option<IndexSet<u64>>; 2], records: [&[u64]; 2]) -> Vec<Hunk> {
    keyed_gaps(keys).unwrap_or_else(|| {
        let [old, new] = records.map(|records| records.iter());
        uneven(hunks(old, new))
    })
}

impl Sheet {
    pub(super) fn new(name: String, mut pair: [Option<Vec<Row>>; 2], compare: bool) -> Self {
        let change = if compare {
            pair.iter().position(Option::is_none).map(|i| 1 - i)
        } else {
            None
        };
        for r in pair[0].iter_mut().flatten() {
            r.side = 0
        }
        let mut records = pair.map(Option::unwrap_or_default);
        let headers = if compare {
            Headers::align(&mut records)
        } else {
            None
        };
        let mut rows = Vec::new();
        if compare {
            let key = headers.as_ref().map_or(0, |h| h.slots[0]);
            let gaps = keyed_gaps(records.each_ref().map(|rows| keys(rows, key)));
            let gaps = gaps.unwrap_or_else(|| {
                let [old, new] = records.each_ref().map(|rows| rows.iter().map(|r| r.number));
                hunks(old, new).hunks().collect()
            });
            for (_, [mut old, mut new]) in diff::align(records, gaps) {
                if let (Some(a), Some(b)) = (&mut old, &mut new)
                    && a.cells == b.cells
                {
                    rows.extend(new);
                    continue;
                }
                if let (Some(h), Some(a), Some(b)) = (&headers, &mut old, &mut new) {
                    let (n, w) = if h.narrow == 0 { (a, b) } else { (b, a) };
                    if n.cells
                        .iter()
                        .all(|c| c.value == w.cells[c.col as usize].value)
                    {
                        w.mark(Some(n));
                        w.changed = false;
                        w.paired = false;
                        rows.extend(if h.narrow == 0 { new } else { old });
                        continue;
                    }
                }
                if let Some(r) = &mut old {
                    r.mark(new.as_ref());
                }
                if let Some(r) = &mut new {
                    r.mark(old.as_ref());
                }
                rows.extend(old);
                rows.extend(new);
            }
        } else {
            rows = records.into_iter().flatten().collect();
        }
        let rows = Rows::from(rows);
        let first = rows.loaded().iter().take_while(|r| r.number == 1);
        let pinned = 0..first.count();
        let columns = Self::layout(rows.loaded(), &[], pinned.clone());
        Self {
            name: name.into(),
            rows,
            columns,
            pinned,
            usual: None,
            headers,
            change,
            fields: vec![],
            note: None,
            stored: None,
            stop: change.is_some(),
            filter: None,
            order: None,
            whole: None,
        }
    }

    // One stop per changed cell, shared by its before and after rows.
    // A wholly added or removed row or worksheet only needs one stop.
    pub(super) fn edits(&self, sheet: usize, out: &mut Vec<Point>) {
        if self.stop {
            out.push(Point {
                sheet,
                ..Point::default()
            });
            return;
        }
        if let Some(h) = &self.headers {
            for (col, _) in self
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| h.extra(c.index))
            {
                out.push(Point { sheet, row: 0, col });
            }
        }
        let rows = self.rows.loaded();
        let start = out.len();
        // An added first row already stops there.
        if rows.first().is_none_or(|r| !r.changed || r.paired) {
            let sides = self.fields.iter().enumerate();
            for (col, _) in sides.filter(|(_, f)| f.side.is_some()) {
                out.push(Point { sheet, row: 0, col });
            }
        }
        for (row, r) in rows.iter().enumerate().filter(|(_, r)| r.changed) {
            if !r.paired {
                out.push(Point { sheet, row, col: 0 });
            } else if r.side == 0 {
                let start = out.len();
                for c in r.cells.iter().chain(&rows[row + 1].cells).filter(|c| {
                    c.change.is_some() && self.headers.as_ref().is_none_or(|h| !h.extra(c.col))
                }) {
                    let col = self.columns.partition_point(|v| v.index < c.col);
                    out.push(Point { sheet, row, col });
                }
                out[start..].sort_unstable();
            }
        }
        out[start..].sort_unstable();
    }
}

// Emit both versions of a database row, or one if it reads the same. A
// column in only one version is no reason to mark every row.
fn emit(pair: [Option<Row>; 2], fields: &[Field], out: &mut Vec<Row>) {
    let shared = |c: &Cell| fields[c.col as usize].side.is_none();
    let [mut old, mut new] = pair;
    if let (Some(a), Some(b)) = (&mut old, &mut new) {
        let mut cells = a.cells.iter().filter(|c| shared(c));
        if b.cells.iter().filter(|c| shared(c)).eq(cells.by_ref()) {
            b.cells.extend(a.cells.extract_if(.., |c| !shared(c)));
            b.cells.sort_by_key(|c| c.col);
            return out.extend(new);
        }
    }
    let whole = old.is_none() || new.is_none();
    if let Some(r) = &mut old {
        r.mark(new.as_ref());
    }
    if let Some(r) = &mut new {
        r.mark(old.as_ref());
    }
    for r in [&mut old, &mut new].into_iter().flatten() {
        for c in r.cells.iter_mut().filter(|c| !whole && !shared(c)) {
            c.change = None;
        }
    }
    out.extend(old);
    out.extend(new);
}

/// Pair rows by their key, in the new order.
pub(super) fn keyed([old, new]: [Vec<Row>; 2], key: &[usize], fields: &[Field]) -> Vec<Row> {
    let name = |r: &Row| -> Vec<(bool, Box<str>)> {
        let cells = key.iter().map(|&col| r.cell(col as u32));
        let cells = cells.map(|c| c.map(|c| (c.value.kind == Kind::Number, c.value.text.clone())));
        cells.map(Option::unwrap_or_default).collect()
    };
    let places: HashMap<_, _> = old.iter().enumerate().map(|(i, r)| (name(r), i)).collect();
    let pairs: Vec<_> = new.iter().map(|r| places.get(&name(r)).copied()).collect();
    let mut kept = vec![false; old.len()];
    for &i in pairs.iter().flatten() {
        kept[i] = true;
    }
    let mut old: Vec<_> = old.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(new.len());
    let mut at = 0;
    for (row, pair) in new.into_iter().zip(pairs) {
        // Removed rows stay in place, before any that were added there.
        while pair.map_or(kept.get(at) == Some(&false), |i| at < i) {
            if !kept[at] {
                emit([old[at].take(), None], fields, &mut out);
            }
            at += 1;
        }
        at = at.max(pair.map_or(0, |i| i + 1));
        emit(
            [pair.and_then(|i| old[i].take()), Some(row)],
            fields,
            &mut out,
        );
    }
    for (row, _) in old.into_iter().zip(kept).skip(at).filter(|(_, kept)| !kept) {
        emit([row, None], fields, &mut out);
    }
    out
}

/// Without a key, rows can only be told apart by their contents.
pub(super) fn unkeyed(rows: [Vec<Row>; 2], fields: &[Field]) -> Vec<Row> {
    let cells = |r: &Row| {
        let shared = r
            .cells
            .iter()
            .filter(|c| fields[c.col as usize].side.is_none());
        let mut hash = std::hash::DefaultHasher::new();
        shared.for_each(|c| std::hash::Hash::hash(c, &mut hash));
        std::hash::Hasher::finish(&hash)
    };
    let diff = hunks(rows[0].iter().map(cells), rows[1].iter().map(cells));
    let gaps = diff.hunks().filter(|h| h.before.len() != h.after.len());
    let gaps = gaps.collect();
    let mut out = vec![];
    for (_, pair) in diff::align(rows, gaps) {
        emit(pair, fields, &mut out);
    }
    out
}
