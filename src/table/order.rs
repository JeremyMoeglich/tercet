//! One order for the cells of every kind of table. In either direction,
//! numbers come before text and empty cells come last. Case doesn't matter.
use super::{Cell, Kind, Row, Sheet, read::numeric};
use rusqlite::types::ValueRef;
use std::{cmp::Ordering, sync::Arc};

#[derive(Clone, Copy, PartialEq)]
pub struct Order {
    pub col: u16,
    pub descending: bool,
}

/// The same order in a query.
pub fn sql(column: &str, descending: bool) -> String {
    let direction = if descending { "DESC" } else { "ASC" };
    let kinds = "WHEN 'text' THEN 1 WHEN 'blob' THEN 2 WHEN 'null' THEN 3 ELSE 0";
    format!("CASE typeof({column}) {kinds} END, {column} COLLATE NOCASE {direction}")
}

pub enum Key {
    /// Large integers differ by less than a float can tell.
    Number(f64, i64),
    Text(Box<[u8]>),
    Blob(Box<[u8]>),
    Empty,
}

impl From<ValueRef<'_>> for Key {
    fn from(value: ValueRef) -> Self {
        match value {
            ValueRef::Null => Self::Empty,
            ValueRef::Integer(n) => Self::Number(n as f64, n),
            ValueRef::Real(n) => Self::number(n),
            ValueRef::Text(text) => Self::Text(text.into()),
            ValueRef::Blob(data) => Self::Blob(data.into()),
        }
    }
}

impl Key {
    fn number(n: f64) -> Self {
        // There is only one zero.
        Self::Number(n + 0., n as i64)
    }

    pub fn size(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Text(data) | Self::Blob(data) => data.len(),
                _ => 0,
            }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Number(..) => 0,
            Self::Text(_) => 1,
            Self::Blob(_) => 2,
            Self::Empty => 3,
        }
    }

    fn compare(&self, other: &Self, descending: bool) -> Ordering {
        let order = match (self, other) {
            (Self::Number(a, i), Self::Number(b, j)) => a.total_cmp(b).then(i.cmp(j)),
            (Self::Text(a), Self::Text(b)) => {
                let fold = u8::to_ascii_lowercase;
                a.iter().map(fold).cmp(b.iter().map(fold))
            }
            (Self::Blob(a), Self::Blob(b)) => a.cmp(b),
            _ => return self.rank().cmp(&other.rank()),
        };
        if descending { order.reverse() } else { order }
    }
}

/// Which value comes where. Equal ones stay as they were.
pub fn places(keys: Vec<Key>, descending: bool) -> Vec<u32> {
    let mut keys: Vec<_> = keys.into_iter().zip(0..).collect();
    keys.sort_by(|(a, _), (b, _)| a.compare(b, descending));
    keys.into_iter().map(|(_, place)| place).collect()
}

impl Sheet {
    /// The rows in this order, below those that serve as a heading.
    pub(super) fn sorted(&self, order: Order) -> Vec<Arc<Row>> {
        let (heading, rows) = self.rows.loaded().split_at(self.frozen);
        // A sheet with types has numbers of its own.
        let typed = self.typed;
        let number = |kind: Kind, text: &str| {
            kind == Kind::Number || !typed && kind == Kind::Text && numeric(text)
        };
        let cells = || rows.iter().map(|r| r.cell(order.col));
        let numbers = cells()
            .flatten()
            .filter(|c| number(c.value.kind, c.display()));
        let decimal = if typed {
            '.'
        } else {
            decimal(numbers.map(Cell::display))
        };
        let keys = cells().map(|cell| match cell.map(|c| (c.value.kind, c.display())) {
            None | Some((_, "")) => Key::Empty,
            Some((kind, text)) if number(kind, text) => Key::number(parse(text, decimal)),
            Some((_, text)) => Key::Text(text.as_bytes().into()),
        });
        let places = places(keys.collect(), order.descending);
        let rows = places.into_iter().map(|i| &rows[i as usize]);
        heading.iter().chain(rows).cloned().collect()
    }
}

/// The decimal separator of a column. A group of three digits alone could
/// follow either.
fn decimal<'a>(numbers: impl Iterator<Item = &'a str>) -> char {
    let mut signs = numbers.filter_map(|text| {
        let (whole, rest) = text.rsplit_once(['.', ','])?;
        let last = char::from(text.as_bytes()[whole.len()]);
        let other = if last == '.' { ',' } else { '.' };
        if whole.contains(last) {
            Some(other)
        } else {
            let digits = rest.trim_end_matches(['%', ' ']).len();
            (whole.contains(other) || digits != 3).then_some(last)
        }
    });
    signs.next().unwrap_or('.')
}

fn parse(text: &str, decimal: char) -> f64 {
    let text = text.trim().trim_end_matches(['%', ' ']);
    let thousands = if decimal == '.' { ',' } else { '.' };
    let text = text
        .replace(thousands, "")
        .replace(decimal, ".")
        .replace('−', "-");
    text.parse().unwrap_or(f64::NAN)
}

#[test]
fn numbers_sort_by_value_in_either_notation() {
    let sorted = |cells: &[&str], descending| {
        let rows = cells.iter().zip(1..).map(|(text, number)| {
            let mut row = Row::new(number);
            row.push(0, super::Value::new(Kind::Text, (*text).into(), None));
            row
        });
        let sheet = Sheet::new(String::new(), [None, Some(rows.collect())], false, false);
        let rows = sheet.sorted(Order { col: 0, descending });
        rows.iter()
            .map(|r| r.cells[0].display().to_owned())
            .collect::<Vec<_>>()
    };
    for (cells, expected) in [
        (
            ["size", "10", "", "9.5", "n/a", "1,200", "B", "a"],
            ["size", "9.5", "10", "1,200", "a", "B", "n/a", ""],
        ),
        (
            ["Preis", "1.234", "2,5", "−3", "12 %", "1.000,75", "", "0"],
            ["Preis", "−3", "0", "2,5", "12 %", "1.000,75", "1.234", ""],
        ),
    ] {
        assert_eq!(sorted(&cells, false), expected);
        let mut down = expected;
        let numbers = down.iter().filter(|cell| numeric(cell)).count();
        down[1..1 + numbers].reverse();
        down[1 + numbers..7].reverse();
        assert_eq!(sorted(&cells, true), down);
    }
}
