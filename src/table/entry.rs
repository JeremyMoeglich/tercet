//! One value of a table, read on its own, or a whole row as JSON. The history
//! keeps where it is and never what it says.
use super::{
    Input, Kind, Location, Point, Row, Sheet, Table, Value,
    database::{self, Cut},
    pager::{Pager, Rows},
    pixels,
    view::{letter, limited},
};
use crate::{document::Mode, format::Options, pages::Source};
use anyhow::{Context as _, Result, anyhow, ensure};
use rusqlite::types::Value as Sql;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(PartialEq)]
pub struct Entry {
    /// The table around it, with this cell or row selected.
    pub location: Arc<Location>,
    pub options: Options,
    pub name: String,
    /// The version that was selected, unless a comparison shows a change.
    pub only: Option<Mode>,
}

/// A value in each version to show. A table on its own has just the second.
pub struct Values([Option<Part>; 2]);

/// One value, or all of a row without a column.
enum Part {
    Shown {
        sheet: Arc<Sheet>,
        row: Arc<Row>,
        at: usize,
        col: Option<u32>,
    },
    /// The rows of a database are cut short in memory.
    Stored {
        sheet: Arc<Sheet>,
        pager: Arc<Pager>,
        col: Option<u32>,
        id: Box<[Sql]>,
        row: usize,
        /// Binary data that was compared has to be the same.
        checksum: Option<String>,
    },
}

impl Part {
    fn read(&self) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Shown {
                sheet,
                row,
                at,
                col: None,
            } => {
                let mut record = Err(anyhow!("This row no longer exists"));
                let mut read = |_: usize, row: &Row| {
                    record = Ok(Some(sheet.record(row)));
                    Ok(())
                };
                match &sheet.rows {
                    // Long cells are cut short on the page.
                    rows @ (Rows::Records(_) | Rows::Pairs(_)) => {
                        rows.each(*at..=*at, Cut::Whole, &|| false, &mut read)?
                    }
                    _ => read(*at, row)?,
                }
                record
            }
            Self::Shown {
                row,
                col: Some(col),
                ..
            } => {
                let cell = row.cell(*col).filter(|c| c.value.kind != Kind::Null);
                Ok(cell.map(|c| c.display().as_bytes().to_vec()))
            }
            Self::Stored {
                sheet,
                pager,
                col: None,
                id,
                row,
                ..
            } => Ok(Some(sheet.record(&pager.whole(id, *row)?))),
            Self::Stored {
                sheet,
                pager,
                col: Some(col),
                id,
                row,
                checksum,
            } => {
                let column = database::quote(&sheet.fields[*col as usize].name);
                let data = pager.value(&column, id, *row)?;
                let same =
                    |sum: &String| data.as_deref().map(database::checksum).as_ref() == Some(sum);
                ensure!(
                    checksum.as_ref().is_none_or(same),
                    "This value has changed since the comparison"
                );
                Ok(data)
            }
        }
    }
}

impl Values {
    fn one(side: usize, part: Option<Part>) -> Self {
        let mut parts = [None, None];
        parts[side] = part;
        Self(parts)
    }

    pub fn read(&self) -> Result<[Option<Source>; 2]> {
        let read = |side: usize| {
            let data = self.0[side].as_ref().map(Part::read).transpose()?;
            anyhow::Ok(data.flatten().map(Source::bytes))
        };
        Ok([read(0)?, read(1)?])
    }
}

impl Table {
    /// The definitions of all tables, which come first.
    pub(super) fn schema(&self, sheet: usize) -> bool {
        self.kind == Input::Database && sheet == 0
    }

    /// Whether there is more to a cell than its column has room for.
    pub(super) fn opens(&self, p: Point) -> bool {
        let s = &self.sheets[p.sheet];
        let Some(column) = s.columns.get(p.col) else {
            return false;
        };
        let row = s.rows.get(p.row);
        let Some(cell) = row.as_ref().and_then(|r| r.cell(column.index)) else {
            return false;
        };
        let text = cell.display();
        let start = &text[..text.floor_char_boundary(160)];
        match cell.value.kind {
            _ if self.kind.delimited() => false,
            Kind::Null => false,
            Kind::Blob => !text.starts_with(' '),
            _ if self.schema(p.sheet) => p.col + 1 == s.columns.len(),
            _ => text.contains(['\n', '\r']) || pixels(start.width()) > column.width,
        }
    }

    /// The selected row or cell as something to open.
    pub fn entry(&self, options: Options) -> Option<Entry> {
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let row = self.current()?;
        let col = self.opened(p)?;
        let Values(parts) = self.parts(s, p.row, &row, col);
        let only = match parts {
            _ if !self.compare => None,
            [Some(_), Some(_)] => None,
            [Some(_), None] => Some(Mode::Previous),
            _ => Some(Mode::Current),
        };
        let name = if self.schema(p.sheet) {
            format!("{}/{}.sql", s.name, row.cell(0)?.value.text)
        } else if self.kind.delimited() {
            format!("line {}", row.line())
        } else if s.fields.is_empty() {
            let number = || format!("row {}", row.number);
            let place = col.map_or_else(number, |col| s.address(&row, col));
            format!("{}/{place}", s.name)
        } else {
            let id = row.id.iter().map(|id| {
                let value = database::value(id.into(), Cut::Preview);
                limited(&value.text, 40)
            });
            let id = id.collect::<Vec<_>>().join(", ");
            let id = if id.is_empty() {
                format!("row {}", row.number)
            } else {
                id
            };
            let field = col.map(|col| &s.fields[col as usize].name);
            let field = field.map(|name| format!("/{name}")).unwrap_or_default();
            format!("{}/{id}{field}", s.name)
        };
        Some(Entry {
            location: Arc::new(self.location()),
            options,
            name,
            only,
        })
    }

    /// The column to open a value from, or none for the whole row. All of a
    /// row in the schema leads to its definition.
    fn opened(&self, p: Point) -> Option<Option<u32>> {
        let columns = &self.sheets[p.sheet].columns;
        let col = if self.schema(p.sheet) {
            columns.last()
        } else {
            columns.get(p.col)
        };
        Some((!self.whole_row()).then_some(col?.index))
    }

    /// The values at a place, if that is what is selected.
    pub fn selected_values(&self, location: &Location) -> Option<Values> {
        let row = self.current()?;
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let col = self.opened(p)?;
        (self.location() == *location).then(|| self.parts(s, p.row, &row, col))
    }

    /// Look for the values in a table that has been read again.
    pub fn values(&self, location: &Location, stop: &dyn Fn() -> bool) -> Result<Values> {
        let sheet = self.sheets.iter().position(|s| s.name == location.sheet);
        let sheet = sheet.with_context(|| format!("{} no longer exists", location.sheet))?;
        let s = &self.sheets[sheet];
        let side = location.side;
        let col = s.column(&location.spot, side).map(|i| s.columns[i].index);
        // A database names its columns. Otherwise the heading is a guess.
        let same = |col: &u32| s.fields.is_empty() || s.heading(side, *col) == location.spot.field;
        let col = if location.whole {
            None
        } else if self.schema(sheet) {
            s.columns.last().map(|c| c.index)
        } else {
            Some(col.filter(same).context("This column no longer exists")?)
        };
        let Some(pager) = s.rows.pager() else {
            if let Rows::Records(records) = &s.rows {
                records.wait_for(location.row as usize, stop);
            }
            let row = s.locate(location, stop);
            let found = s.rows.get(row).context("This row no longer exists")?;
            ensure!(
                s.fields.is_empty() && !location.whole || s.holds(&found, location),
                "This row no longer exists"
            );
            return Ok(self.parts(s, row, &found, col));
        };
        let filter = location.filter.as_deref();
        let order = s.ordered(location);
        let pager = if filter.is_some() || order.is_some() {
            Arc::new(pager.view(&s.fields, filter, order))
        } else {
            pager.clone()
        };
        let row = (location.row as usize).saturating_sub(1);
        let part = s.stored(pager, row, &location.id, col, None);
        Ok(Values::one(s.change.unwrap_or(1), Some(part)))
    }

    fn parts(&self, s: &Arc<Sheet>, at: usize, row: &Arc<Row>, col: Option<u32>) -> Values {
        if let Some(pager) = s.rows.pager() {
            let part = s.stored(pager.clone(), at, &row.id, col, None);
            return Values::one(s.change.unwrap_or(1), Some(part));
        }
        let cell = |row: &Row| row.cell(col?).map(|c| (c.value.kind, c.value.text.clone()));
        let part = |at: usize, row: &Arc<Row>, side: usize| {
            let cell = cell(row);
            if col.is_some() && cell.is_none() {
                return None;
            }
            let blob = cell.filter(|(kind, _)| *kind == Kind::Blob);
            if let (Some((_, text)), Some(pagers)) = (blob, &s.stored) {
                let sum = text.rsplit(" · ").next().map(Into::into);
                let number = row.number as usize - 1;
                return Some(s.stored(pagers[side].clone(), number, &row.id, col, sum));
            }
            let (sheet, row) = (s.clone(), row.clone());
            Some(Part::Shown {
                sheet,
                row,
                at,
                col,
            })
        };
        let changed = |col| row.cell(col).is_none_or(|c| c.change.is_some());
        if row.changed && row.paired && col.is_none_or(changed) {
            let first = at - row.side;
            return Values([0, 1].map(|side| {
                let at = first + side;
                part(at, &s.rows.get(at)?, side)
            }));
        }
        // A row that both versions share also has the columns only one has.
        let field = col.and_then(|col| s.fields.get(col as usize)?.side);
        let side = field.filter(|_| !row.changed).unwrap_or(row.side);
        let side = if self.compare { side } else { 1 };
        Values::one(side, part(at, row, side))
    }
}

impl Sheet {
    fn stored(
        self: &Arc<Self>,
        pager: Arc<Pager>,
        row: usize,
        id: &[Sql],
        col: Option<u32>,
        checksum: Option<String>,
    ) -> Part {
        Part::Stored {
            sheet: self.clone(),
            pager,
            col,
            id: id.into(),
            row,
            checksum,
        }
    }

    /// All of a row as JSON. Text stays text even if it looks like a number,
    /// but an object or array that a cell holds becomes part of the record.
    fn record(&self, row: &Row) -> Vec<u8> {
        let names = self.names(row.side);
        let mut out = String::from("{");
        for cell in &row.cells {
            let side = self.fields.get(cell.col as usize).and_then(|f| f.side);
            if side.is_some_and(|side| side != row.side) {
                continue;
            }
            let i = self.columns.binary_search_by_key(&cell.col, |c| c.index);
            // The columns of a file can still be unknown.
            let name = i.map_or_else(|_| letter(cell.col), |i| names[i].clone());
            if out.len() > 1 {
                out.push(',');
            }
            out.push_str(&json(&name));
            out.push(':');
            out.push_str(&cell.value.json());
        }
        out.push('}');
        out.into()
    }

    /// Whether a row is the record of an earlier place.
    pub(super) fn holds(&self, row: &Row, location: &Location) -> bool {
        if location.id.is_empty() || row.id.is_empty() {
            row.label(self.key()) == location.record.as_deref()
        } else {
            row.id == location.id
        }
    }

    /// The name of a cell without fields, as its own version has it.
    pub(super) fn address(&self, row: &Row, col: u32) -> String {
        let col = match &self.headers {
            Some(h) if row.side == h.narrow => h.original(col),
            _ => Some(col),
        };
        col.map_or_else(
            || "—".into(),
            |col| format!("{}{}", letter(col), row.number),
        )
    }
}

fn json(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

impl Value {
    fn json(&self) -> String {
        let text = self.text.trim();
        let value = match self.kind {
            Kind::Null => "null".into(),
            Kind::Bool => text.to_lowercase(),
            Kind::Number if serde_json::from_str::<serde_json::Number>(text).is_ok() => text.into(),
            _ if text.starts_with(['{', '['])
                && serde_json::from_str::<&serde_json::value::RawValue>(text).is_ok() =>
            {
                text.into()
            }
            _ => json(&self.text),
        };
        match &self.formula {
            Some(formula) if self.text.is_empty() => json(formula),
            Some(formula) => format!("{{\"formula\":{},\"value\":{value}}}", json(formula)),
            None => value,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::FileInfo;
    use rusqlite::Connection;

    fn load(mut inputs: [Option<Source>; 2]) -> Table {
        let info = FileInfo::detect("data", &inputs, 0);
        Table::load(&mut inputs, info, 0, &|| false).unwrap()
    }

    fn read(values: &Values) -> [Option<Vec<u8>>; 2] {
        let values = values.read().unwrap();
        values.map(|value| value.map(|mut value| value.all().unwrap()))
    }

    #[test]
    fn the_same_value_is_read_after_the_file_has_changed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = Connection::open(dir.path().join("data"))?;
        conn.execute_batch(
            "CREATE TABLE a(k TEXT PRIMARY KEY, n, v);
             WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < 600)
             INSERT INTO a SELECT 'k' || n, n, n || hex(zeroblob(4000)) FROM i;
             CREATE VIEW b AS SELECT n, v FROM a ORDER BY n;",
        )?;
        let open = || anyhow::Ok(load([None, Some(Source::disk(dir.path(), "data")?)]));
        let text = |n: usize| Some(format!("{n}{}", "0".repeat(8000)).into_bytes());
        let mut table = open()?;
        let mut look = |sheet, row, col| {
            table.select(Point { sheet, row, col }, false);
            if let Some(pager) = table.sheets[sheet].rows.pager() {
                pager.reach(row, &Default::default(), &|| false).unwrap();
            }
            assert!(table.opens(table.selection));
            let entry = table.entry(Options::default()).unwrap();
            let values = table.selected_values(&entry.location).unwrap();
            (entry, read(&values))
        };
        let (record, value) = look(1, 200, 2);
        assert_eq!((&*record.name, value), ("a/k201/v", [None, text(201)]));
        let (place, value) = look(2, 200, 1);
        assert_eq!((&*place.name, value), ("b/row 201/v", [None, text(201)]));
        // Any cell of the schema leads to the definition in its row.
        table.select(Point::default(), false);
        let entry = table.entry(Options::default()).unwrap();
        let again = table.values(&entry.location, &|| false)?;
        for values in [table.selected_values(&entry.location).unwrap(), again] {
            assert!(
                read(&values)[1]
                    .as_ref()
                    .unwrap()
                    .starts_with(b"CREATE TABLE a")
            );
        }

        conn.execute_batch("DELETE FROM a WHERE n < 100; UPDATE a SET v = v || 'x' WHERE n = 201")?;
        let found = read(&open()?.values(&record.location, &|| false)?);
        assert_eq!(found[1].as_ref().map(Vec::len), Some(8004));
        // A view has nothing but the place to go by.
        assert_eq!(
            read(&open()?.values(&place.location, &|| false)?),
            [None, text(300)]
        );
        conn.execute_batch("DELETE FROM a WHERE n = 201")?;
        assert!(open()?.values(&record.location, &|| false)?.read().is_err());
        conn.execute_batch("ALTER TABLE a RENAME COLUMN v TO w")?;
        assert!(open()?.values(&record.location, &|| false).is_err());
        Ok(())
    }

    #[test]
    fn a_comparison_opens_both_versions_of_what_has_changed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = |name: &str, rows: &str| -> Result<_> {
            let path = dir.path().join(name);
            Connection::open(&path)?.execute_batch(&format!(
                "CREATE TABLE t(id INTEGER PRIMARY KEY, a, b); INSERT INTO t VALUES {rows}"
            ))?;
            Ok(Some(Source::bytes(std::fs::read(path)?)))
        };
        // Both images begin with the same bytes.
        let image = |end: &str| format!("x'{}{end}'", "07".repeat(50));
        let (old, new) = (image("01"), image("02"));
        let mut table = load([
            source("old", &format!("(1, 'one', {old}), (2, 'gone', {old})"))?,
            source("new", &format!("(1, 'one', {new}), (3, 'here', {new})"))?,
        ]);
        let last = |value: &Option<Vec<u8>>| value.as_ref().map(|v| (v.len(), v[v.len() - 1]));
        let mut look = |row, col| {
            table.select(Point { sheet: 1, row, col }, false);
            let entry = table.entry(Options::default()).unwrap();
            let values = table.selected_values(&entry.location).unwrap();
            let again = table.values(&entry.location, &|| false).unwrap();
            assert_eq!(read(&values), read(&again));
            (entry.only, read(&values).each_ref().map(last))
        };
        let (a, b) = (Some((51, 1)), Some((51, 2)));
        assert_eq!(look(0, 2), (None, [a, b]));
        assert_eq!(look(1, 2), (None, [a, b]));
        assert_eq!(look(1, 1), (Some(Mode::Current), [None, Some((3, b'e'))]));
        assert_eq!(look(2, 2), (Some(Mode::Previous), [a, None]));
        assert_eq!(look(3, 2), (Some(Mode::Current), [None, b]));
        Ok(())
    }

    #[test]
    fn a_row_opens_with_the_names_of_its_columns_and_leads_to_the_next() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = Connection::open(dir.path().join("data"))?;
        conn.execute_batch(
            "CREATE TABLE a(k INTEGER PRIMARY KEY, v, b);
             WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < 600)
             INSERT INTO a SELECT n, '[' || n || ']', x'07' FROM i;",
        )?;
        let mut table = load([None, Some(Source::disk(dir.path(), "data")?)]);
        let whole = |table: &mut Table, sheet: usize, row: usize| {
            table.select(Point { sheet, row, col: 0 }, false);
            table.anchor.col = table.sheets[sheet].columns.len() - 1;
        };
        let record = |table: &Table| {
            let entry = table.entry(Options::default()).unwrap();
            let values = table.selected_values(&entry.location).unwrap();
            let read = read(&values).map(|v| v.map(|v| String::from_utf8(v).unwrap()));
            (entry.name, read)
        };
        // The last row of the first page.
        whole(&mut table, 1, 255);
        for k in 256..=257 {
            let json = format!(r#"{{"k":{k},"v":[{k}],"b":"07 · 1 bytes"}}"#);
            assert_eq!(record(&table), (format!("a/{k}"), [None, Some(json)]));
            assert!(table.step(false));
        }
        whole(&mut table, 1, 599);
        table.sheets[1]
            .rows
            .pager()
            .unwrap()
            .fetch(599, &(Arc::new(|| false) as super::super::Stop));
        assert!(!table.step(false));

        // Both versions of a row are one step, and the heading is none.
        let mut table = load([
            Some(Source::bytes(b"id,a\n1,x\n2,x\n3,x\n".to_vec())),
            Some(Source::bytes(b"id,a\n1,x\n2,y\n3,x\n".to_vec())),
        ]);
        whole(&mut table, 0, 1);
        assert!(!table.step(true) && table.step(false));
        let json = |a: &str| Some(format!(r#"{{"id":"2","a":"{a}"}}"#));
        assert_eq!(record(&table).1, [json("x"), json("y")]);
        assert!(table.step(false));
        assert_eq!(record(&table).0, "line 4");
        assert!(table.step(true) && table.step(true) && !table.step(true));

        let copied = |table: &Table| {
            let (sheets, a, b) = (table.sheets.clone(), table.anchor, table.selection);
            let mut out = vec![];
            let cells = super::super::Cells {
                sheets,
                a,
                b,
                all: false,
            };
            cells.write(&mut out, || false).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(copied(&table), "id\ta\n1\tx");
        whole(&mut table, 0, 0);
        assert_eq!(copied(&table), "id\ta");
        Ok(())
    }
}
