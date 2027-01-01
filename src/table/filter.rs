//! Showing some rows of a table, or another order of them. A database has a
//! query for that. For the rows of a file, SQLite checks the condition on one
//! after the other, so that a file of any size can be filtered and none of it
//! is kept.
use super::{
    Cell, Kind, Row, Rows, Sheet, Table,
    database::{self, quote},
    order::{Key, Order, Reading, places},
    view::letter,
};
use anyhow::{Result, ensure};
use rusqlite::{
    Connection, Statement, params_from_iter,
    types::{Value as Sql, ValueRef},
};
use std::{collections::HashSet, sync::Arc};

pub struct Filter<'a> {
    fill: Statement<'a>,
    query: Statement<'a>,
    columns: Vec<(u32, Reading)>,
    row: Vec<Sql>,
}

impl<'a> Filter<'a> {
    /// The connection gets a table with a single row, which each one takes in
    /// turn.
    fn new(conn: &'a Connection, s: &Sheet, condition: &str) -> Result<Self> {
        let mentioned = condition.to_lowercase();
        let (mut columns, mut fields, mut cells) = (vec![], vec![], vec![]);
        for (c, name) in s.columns.iter().zip(s.names(1)) {
            // Reading the other columns would only take time.
            if name.contains('"') || mentioned.contains(&name.to_lowercase()) {
                let (name, reading) = (quote(&name), s.reading(c.index));
                fields.push(format!("{name} {}", reading.affinity()));
                cells.push(format!("{name} = ?"));
                columns.push((c.index, reading));
            }
        }
        if fields.is_empty() {
            // The condition can do without any, but a table can't.
            fields.push(quote(""));
            cells.push(format!("{} = NULL", quote("")));
        }
        let fields = fields.join(", ");
        // A change on its own would take much longer than one in a transaction.
        let table = format!("CREATE TABLE t({fields}); INSERT INTO t DEFAULT VALUES; BEGIN");
        conn.execute_batch(&table).map_err(database::reason)?;
        // The line break ends a comment.
        let query = conn.prepare(&format!(
            "SELECT ({condition}\n) IS TRUE FROM (SELECT * FROM t)"
        ));
        let mut filter = Self {
            fill: conn.prepare(&format!("UPDATE t SET {}", cells.join(", ")))?,
            query: query.map_err(database::reason)?,
            columns,
            row: vec![],
        };
        filter.clear();
        Ok(filter)
    }

    fn clear(&mut self) {
        let empty = self.columns.iter().map(|(_, reading)| reading.value(""));
        self.row.clear();
        self.row.extend(empty);
    }

    /// Fill in a cell of the next row.
    pub fn set(&mut self, col: u32, text: &[u8]) {
        if let Ok(i) = self.columns.binary_search_by_key(&col, |(index, _)| *index) {
            self.row[i] = self.columns[i].1.value(&String::from_utf8_lossy(text));
        }
    }

    /// Whether the cells since the last row meet the condition.
    pub fn passes(&mut self) -> Result<bool> {
        self.fill.execute(params_from_iter(&self.row))?;
        let passes = self.query.query_row([], |r| r.get(0));
        self.clear();
        passes.map_err(database::reason)
    }
}

impl Sheet {
    /// What a condition and an opened row call the columns. One without a
    /// heading of its own goes by its letter.
    pub(super) fn names(&self, side: usize) -> Vec<String> {
        let mut taken = HashSet::new();
        let names = self.columns.iter().map(|c| {
            let heading = self.heading(side, c.index);
            let heading = heading.as_deref().map(str::trim).filter(|h| !h.is_empty());
            let heading = heading.filter(|h| !taken.contains(&h.to_ascii_lowercase()));
            let mut name = heading.map_or_else(|| letter(c.index), Into::into);
            while !taken.insert(name.to_ascii_lowercase()) {
                name.push('_');
            }
            name
        });
        names.collect()
    }

    /// How the cells of a column read, as far as they are known.
    fn reading(&self, col: u32) -> Reading {
        if let Rows::Records(records) = &self.rows {
            return records.survey().reading(col);
        }
        let rows = self.rows.loaded().iter().skip(self.pinned.end);
        let cells = rows.filter_map(|r| Some(r.cell(col)?.display()));
        Reading::of(&cells.collect::<Vec<_>>())
    }

    /// The rows that meet a condition, in this order, below those that serve
    /// as a heading.
    pub(super) fn arranged(
        self: &Arc<Self>,
        condition: Option<&str>,
        order: Option<Order>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Arc<Self>> {
        let top = self.pinned.end;
        let mut whole = self.clone();
        if let Rows::Records(records) = &self.rows {
            // A condition can be about a column that only comes late, and any
            // value can be the one that isn't a number.
            records.surveyed(cancel, |_| false)?;
            whole = Arc::new(self.surveyed());
        }
        let conn = Connection::open_in_memory()?;
        let filter = condition.map(|c| Filter::new(&conn, &whole, c));
        let mut filter = filter.transpose()?;
        let rows = match &self.rows {
            Rows::Records(records) => {
                let order = order.map(|order| (order, whole.reading(order.col)));
                Rows::Records(records.arrange(filter, order, top, cancel)?.into())
            }
            rows => {
                let (heading, rows) = rows.loaded().split_at(top);
                let mut shown = Vec::with_capacity(rows.len());
                for row in rows {
                    ensure!(!cancel(), "Cancelled");
                    if let Some(filter) = &mut filter {
                        row.cells
                            .iter()
                            .for_each(|c| filter.set(c.col, c.display().as_bytes()));
                        if !filter.passes()? {
                            continue;
                        }
                    }
                    shown.push(row.clone());
                }
                if let Some(order) = order {
                    let keys = shown.iter().map(|row| key(row, order.col)).collect();
                    let places = places(keys, order.descending).into_iter();
                    shown = places.map(|i| shown[i as usize].clone()).collect();
                }
                Rows::Loaded(heading.iter().cloned().chain(shown).collect())
            }
        };
        Ok(whole.view(rows, condition, order))
    }
}

/// A worksheet knows which of its cells are numbers.
fn key(row: &Row, col: u32) -> Key {
    match row.cell(col).map(|c| (&c.value, c.display())) {
        None | Some((_, "")) => Key::Empty,
        Some((value, text)) if value.kind == Kind::Number => {
            Key::number(text.parse().unwrap_or(f64::NAN))
        }
        Some((_, text)) => Key::from(ValueRef::Text(text.as_bytes())),
    }
}

impl Table {
    /// The condition that the selected cell meets.
    pub(super) fn condition(&self) -> Option<String> {
        let s = &self.sheets[self.selection.sheet];
        if self.selection.row < s.pinned.end {
            // No row has the value of its heading.
            return None;
        }
        let col = s.columns.get(self.selection.col)?.index;
        let row = self.current()?;
        let cell = row.cell(col);
        // There is none if only the start of the value is known.
        let mut value = cell.map_or(Some(Sql::Null), |c| database::sql(&c.value))?;
        if s.rows.pager().is_none() {
            value = s.all().reading(col).value(cell.map_or("", Cell::display));
        }
        database::condition(&s.names(1)[self.selection.col], &value)
    }
}

#[test]
fn a_condition_reads_the_cells_of_a_file_like_the_reader_does() -> Result<()> {
    use crate::{format::FileInfo, pages::Source};
    let text = "# from the shop\n\
        id, Total,code,size,state,state\n\
        1,9.5,007,2 KB,open,a\n\
        2,\"1,200\",012,900 B,,b\n\
        3,,100,1 MB,it's,c\n\
        4,10,7,3 KB,open\n";
    let load = |name: &str, text: &str| {
        let mut inputs = [None, Some(Source::bytes(text.as_bytes().to_vec()))];
        let info = FileInfo::detect(name, &inputs, 0);
        Table::load(&mut inputs, info, 0, &|| false)
    };
    let mut table = load("a.csv", text)?;
    let sheet = table.sheets[0].clone();
    let shown = |sheet: &Arc<Sheet>, condition: &str, order: Option<Order>| -> Result<String> {
        let sheet = sheet.arranged(Some(condition), order, &|| false)?;
        let mut ids = String::new();
        let rows = sheet.pinned.end..=usize::MAX;
        (sheet.rows).each(rows, database::Cut::Whole, &|| false, &mut |_, row| {
            ids += row.cells[0].display();
            Ok(())
        })?;
        Ok(ids)
    };
    for (condition, ids) in [
        ("total > 9.6", "24"),
        ("total = '10'", "4"),
        ("Total IS NULL", "3"),
        ("size < 3000", "12"),
        ("code = '007' -- and not 7", "1"),
        ("state <> 'open'", "23"),
        ("state = ''", "2"),
        // The second column of that name goes by its letter.
        ("F = 'b' OR F = ''", "24"),
    ] {
        assert_eq!(shown(&sheet, condition, None)?, ids, "{condition}");
    }
    let (col, descending) = (3, true);
    let order = Some(Order { col, descending });
    assert_eq!(shown(&sheet, "id <> 3", order)?, "412");
    for name in ["nope", "rowid"] {
        let error = shown(&sheet, &format!("{name} = 1"), None).unwrap_err();
        assert_eq!(error.to_string(), format!("no such column: {name}"));
    }
    // What Alt+F suggests leads back to the same row.
    for row in 2..6 {
        for col in 0..6 {
            table.select(super::Point { sheet: 0, row, col }, false);
            let id = (row - 1).to_string();
            let condition = table.condition().unwrap();
            assert!(
                shown(&sheet, &condition, None)?.contains(&id),
                "{condition}"
            );
        }
    }
    let sheet = load("b.csv", "1.5,x\n2.5,y\n")?.sheets[0].clone();
    assert_eq!(shown(&sheet, "A > 2", None)?, "2.5");
    Ok(())
}
