//! One value of a table, read on its own. The history keeps where it is and
//! never what it says.
use super::{
    Input, Kind, Location, Point, Row, Sheet, Table, database,
    pager::Pager,
    pixels,
    view::{letter, limited},
};
use crate::{document::Mode, format::Options, pages::Source};
use anyhow::{Context as _, Result, ensure};
use rusqlite::types::Value as Sql;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(PartialEq)]
pub struct Entry {
    /// The table around it, with this cell selected.
    pub location: Arc<Location>,
    pub options: Options,
    pub name: String,
    /// The version that was selected, unless a comparison shows a change.
    pub only: Option<Mode>,
}

/// A value in each version to show. A table on its own has just the second.
pub struct Values([Option<Part>; 2]);

enum Part {
    Shown(Arc<Row>, u16),
    /// The rows of a database are cut short in memory.
    Stored {
        pager: Arc<Pager>,
        column: String,
        id: Box<[Sql]>,
        row: usize,
        /// Binary data that was compared has to be the same.
        checksum: Option<String>,
    },
}

impl Part {
    fn read(&self) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Shown(row, col) => {
                let cell = row.cell(*col).filter(|c| c.value.kind != Kind::Null);
                Ok(cell.map(|c| c.display().as_bytes().to_vec()))
            }
            Self::Stored {
                pager,
                column,
                id,
                row,
                checksum,
            } => {
                let data = pager.value(column, id, *row)?;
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

    /// The selected cell as something to open.
    pub fn entry(&self, options: Options) -> Option<Entry> {
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let row = self.current()?;
        let col = s.columns.get(p.col)?.index;
        let Values(parts) = self.parts(s, p.row, &row, col);
        let only = match parts {
            _ if !self.compare => None,
            [Some(_), Some(_)] => None,
            [Some(_), None] => Some(Mode::Previous),
            _ => Some(Mode::Current),
        };
        let name = if self.schema(p.sheet) {
            format!("{}/{}.sql", s.name, row.cell(0)?.value.text)
        } else if let Some(field) = s.fields.get(usize::from(col)) {
            let id = row.id.iter().map(|id| {
                let value = database::value(id.into(), database::Cut::Preview);
                limited(&value.text, 40)
            });
            let id = id.collect::<Vec<_>>().join(", ");
            let id = if id.is_empty() {
                format!("row {}", row.number)
            } else {
                id
            };
            format!("{}/{id}/{}", s.name, field.name)
        } else {
            format!("{}/{}", s.name, s.address(&row, col))
        };
        Some(Entry {
            location: Arc::new(self.location()),
            options,
            name,
            only,
        })
    }

    /// The values at a place, if that is what is selected.
    pub fn selected_values(&self, location: &Location) -> Option<Values> {
        let row = self.current()?;
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let col = s.columns.get(p.col)?.index;
        (self.location() == *location).then(|| self.parts(s, p.row, &row, col))
    }

    /// Look for the values in a table that has been read again.
    pub fn values(&self, location: &Location) -> Result<Values> {
        let sheet = self.sheets.iter().find(|s| s.name == location.sheet);
        let s = sheet.with_context(|| format!("{} no longer exists", location.sheet))?;
        let side = location.side;
        let col = s.column(&location.spot, side).map(|i| s.columns[i].index);
        // A database names its columns. Otherwise the heading is a guess.
        let same = |col: &u16| {
            s.fields.is_empty() || s.heading(side, *col) == location.spot.field.as_deref()
        };
        let col = col.filter(same).context("This column no longer exists")?;
        let Some(pager) = s.rows.pager() else {
            let row = s.locate(location);
            let found = s.rows.get(row).context("This row no longer exists")?;
            ensure!(
                s.fields.is_empty() || s.holds(&found, location),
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

    fn parts(&self, s: &Sheet, at: usize, row: &Arc<Row>, col: u16) -> Values {
        let cell = row.cell(col);
        if let Some(pager) = s.rows.pager() {
            let part = s.stored(pager.clone(), at, &row.id, col, None);
            return Values::one(s.change.unwrap_or(1), Some(part));
        }
        let part = |row: &Arc<Row>, side: usize| {
            let cell = row.cell(col)?;
            let blob = cell.value.kind == Kind::Blob;
            Some(match s.stored.as_ref().filter(|_| blob) {
                Some(pagers) => {
                    let sum = cell.value.text.rsplit(" · ").next();
                    let at = row.number as usize - 1;
                    s.stored(pagers[side].clone(), at, &row.id, col, sum.map(Into::into))
                }
                None => Part::Shown(row.clone(), col),
            })
        };
        if row.changed && row.paired && cell.is_none_or(|c| c.change.is_some()) {
            let first = at - row.side;
            return Values([0, 1].map(|side| part(&s.rows.get(first + side)?, side)));
        }
        // A row that both versions share also has the columns only one has.
        let field = s.fields.get(usize::from(col)).and_then(|f| f.side);
        let side = field.filter(|_| !row.changed).unwrap_or(row.side);
        Values::one(if self.compare { side } else { 1 }, part(row, side))
    }
}

impl Sheet {
    fn stored(
        &self,
        pager: Arc<Pager>,
        row: usize,
        id: &[Sql],
        col: u16,
        checksum: Option<String>,
    ) -> Part {
        Part::Stored {
            pager,
            column: database::quote(&self.fields[usize::from(col)].name),
            id: id.into(),
            row,
            checksum,
        }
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
    pub(super) fn address(&self, row: &Row, col: u16) -> String {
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

        conn.execute_batch("DELETE FROM a WHERE n < 100; UPDATE a SET v = v || 'x' WHERE n = 201")?;
        let found = read(&open()?.values(&record.location)?);
        assert_eq!(found[1].as_ref().map(Vec::len), Some(8004));
        // A view has nothing but the place to go by.
        assert_eq!(read(&open()?.values(&place.location)?), [None, text(300)]);
        conn.execute_batch("DELETE FROM a WHERE n = 201")?;
        assert!(open()?.values(&record.location)?.read().is_err());
        conn.execute_batch("ALTER TABLE a RENAME COLUMN v TO w")?;
        assert!(open()?.values(&record.location).is_err());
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
            let again = table.values(&entry.location).unwrap();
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
}
