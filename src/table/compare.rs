//! Keep physical coordinates and pair only comparable cells across versions.
use super::{Change, Kind, Point, Row, Sheet, Value};
use crate::diff;
use imara_diff::InternedInput;
use indexmap::IndexSet;
impl Row {
    fn mark(&mut self, other: Option<&Row>) {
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
pub(super) struct Headers {
    pub(super) narrow: usize,
    pub(super) slots: Vec<u16>,
}

impl Headers {
    fn align(rows: &mut [Vec<Row>; 2]) -> Option<Self> {
        let [a, b] = rows
            .each_ref()
            .map(|r| r.first().map_or(0, |h| h.cells.len()));
        if a == b || a.min(b) < 2 {
            return None;
        }
        let narrow = usize::from(b < a);
        let names = |side: usize| {
            let r = &rows[side];
            let h = &r[0].cells;
            let fields: IndexSet<_> = h.iter().map(|c| c.value.text.as_ref()).collect();
            (r[0].number == 1
                && h.iter()
                    .all(|c| c.value.kind == Kind::Text && c.value.formula.is_none())
                && fields.len() == h.len()
                && !fields.contains("")
                && r.iter().all(|row| {
                    row.cells.len() == h.len()
                        && row
                            .cells
                            .last()
                            .is_some_and(|c| c.col as usize + 1 == h.len())
                }))
            .then_some(fields)
        };
        let wide = names(1 - narrow)?;
        let slots = names(narrow)?
            .iter()
            .map(|&name| wide.get_index_of(name).map(|i| i as u16))
            .collect::<Option<Vec<_>>>()?;
        if !slots.is_sorted() {
            return None;
        }
        for r in &mut rows[narrow] {
            for (c, &col) in r.cells.iter_mut().zip(&slots) {
                c.col = col
            }
        }
        Some(Self { narrow, slots })
    }
    pub(super) fn original(&self, col: u16) -> Option<u16> {
        self.slots.binary_search(&col).ok().map(|i| i as u16)
    }
    pub(super) fn extra(&self, col: u16) -> bool {
        self.original(col).is_none()
    }
}

// When a record is inserted, identical addresses can refer to entirely
// different rows. Only use the first shared column if it is complete,
// unique, and mostly shared. Keep the original worksheet coordinates.
fn keys(rows: &[Row], col: u16) -> Option<IndexSet<&Value>> {
    let mut keys = IndexSet::new();
    for row in rows {
        let v = &row.cell(col)?.value;
        if v.text.is_empty() || v.formula.is_some() || !keys.insert(v) {
            return None;
        }
    }
    Some(keys)
}

fn compare<T: std::hash::Hash + Eq>(
    before: impl Iterator<Item = T>,
    after: impl Iterator<Item = T>,
) -> imara_diff::Diff {
    let mut input = InternedInput::default();
    input.update_before(before.map(Some));
    input.update_after(after.map(Some));
    diff::compute(&input)
}

fn gaps([before, after]: &[Vec<Row>; 2], workbook: bool, key: u16) -> Vec<imara_diff::Hunk> {
    if before.len().min(after.len()) >= 3
        && (before.len() != after.len()
            || before
                .iter()
                .zip(after)
                .any(|(a, b)| a.cell(key) != b.cell(key)))
        && let (Some(a), Some(b)) = (keys(before, key), keys(after, key))
        && a.first() == b.first()
        && a.intersection(&b).count() * 2 > a.len().min(b.len())
    {
        // An in-place key correction is still a cell edit. Only break
        // the pairing where a run gained or lost rows.
        compare(a.into_iter(), b.into_iter())
            .hunks()
            .filter(|h| h.before.len() != h.after.len())
            .collect()
    } else if workbook {
        compare(
            before.iter().map(|r| r.number),
            after.iter().map(|r| r.number),
        )
        .hunks()
        .collect()
    } else {
        compare(
            before.iter().map(|r| r.cells.as_slice()),
            after.iter().map(|r| r.cells.as_slice()),
        )
        .hunks()
        .filter(|h| h.before.len() != h.after.len())
        .collect()
    }
}

impl Sheet {
    pub(super) fn new(
        name: String,
        mut pair: [Option<Vec<Row>>; 2],
        compare: bool,
        workbook: bool,
    ) -> Self {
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
            let gaps = gaps(&records, workbook, key);
            for (_, [mut old, mut new]) in diff::align(records, gaps) {
                if let (Some(a), Some(b)) = (&mut old, &mut new)
                    && a.cells == b.cells
                {
                    b.source[0] = std::mem::take(&mut a.source[0]);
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
                        w.source[n.side] = std::mem::take(&mut n.source[n.side]);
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
        let (columns, frozen) = Self::layout(&rows);
        Self {
            name: name.into(),
            rows,
            columns,
            headers,
            change,
            frozen,
        }
    }

    // One stop per changed cell, shared by its before and after rows.
    // A wholly added or removed row or worksheet only needs one stop.
    pub(super) fn edits(&self, sheet: usize, out: &mut Vec<Point>) {
        if self.change.is_some() {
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
        for (row, r) in self.rows.iter().enumerate().filter(|(_, r)| r.changed) {
            if !r.paired {
                out.push(Point { sheet, row, col: 0 });
            } else if r.side == 0 {
                let start = out.len();
                for c in r.cells.iter().chain(&self.rows[row + 1].cells).filter(|c| {
                    c.change.is_some() && self.headers.as_ref().is_none_or(|h| !h.extra(c.col))
                }) {
                    let col = self.columns.partition_point(|v| v.index < c.col);
                    out.push(Point { sheet, row, col });
                }
                out[start..].sort_unstable();
            }
        }
    }
}
