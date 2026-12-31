//! SQLite databases, only ever read. Looking at one must not create files
//! beside it, wait for long on its writer or run anything from its schema.
//! A single version is read a page at a time. A comparison holds the rows
//! that differ and pairs them by primary key.
use super::{
    Field, Kind, Row, Sheet, Value,
    compare::{keyed, unkeyed},
    links::Link,
    pager::{Pager, Rows, identity},
    read::Budget,
};
use crate::{
    document::Side,
    pages::{Input, Source},
};
use anyhow::{Context as _, Result, ensure};
use rusqlite::{
    Connection, ErrorCode, OpenFlags,
    config::DbConfig,
    types::{Value as Sql, ValueRef},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const MAGIC: &[u8] = b"SQLite format 3\0";
pub const SCHEMA: &str = "Schema";
// SQLite can only open a path or a buffer.
pub const MEMORY: u64 = 256 << 20;
// Enough of a cell to read it in place. Copying reads the whole value.
const PREVIEW: usize = 4096;
// Views can wait until someone looks at them.
const VIEWS: Duration = Duration::from_millis(300);
// Count all rows ahead of time only if that takes no noticeable time.
const SMALL: u64 = 64 << 20;
// Unchanged rows give way in larger comparisons.
const FULL: usize = 200_000;

pub struct Database {
    conn: Mutex<Connection>,
    limit: Arc<Mutex<Limit>>,
}

pub type Stop = Arc<dyn Fn() -> bool + Send + Sync>;

/// When to give up on a query that is still running.
#[derive(Clone, Default)]
pub struct Limit {
    pub until: Option<Instant>,
    pub stop: Option<Stop>,
}

impl Limit {
    fn late(&self) -> bool {
        self.until.is_some_and(|end| Instant::now() > end)
    }
}

/// Nobody needs the result of this query any more.
#[derive(Debug)]
pub struct Stopped;
impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Stopped")
    }
}

/// What SQLite says is wrong, without the query around it.
pub fn reason(error: rusqlite::Error) -> anyhow::Error {
    match error {
        rusqlite::Error::SqlInputError { msg, .. } => anyhow::anyhow!("{msg}"),
        error => error.into(),
    }
}

struct Item {
    name: String,
    kind: String,
    fields: Vec<Field>,
    key: Vec<String>,
}

pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The way a reader would write a name, with quotes only if it needs them.
fn plain(name: &str) -> String {
    let word = !name.starts_with(|c: char| c.is_ascii_digit())
        && (name.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'_');
    // Safe because this only looks up the bytes of a string.
    let keyword = unsafe {
        rusqlite::ffi::sqlite3_keyword_check(name.as_ptr().cast(), name.len() as i32) != 0
    };
    if word && !keyword && !name.is_empty() {
        name.to_owned()
    } else {
        quote(name)
    }
}

/// The condition that a column has this value.
pub fn condition(name: &str, value: &Sql) -> Option<String> {
    let literal = match value {
        Sql::Null => return Some(format!("{} IS NULL", plain(name))),
        Sql::Integer(n) => n.to_string(),
        Sql::Real(n) => format!("{n:?}").replace("inf", "9e999"),
        Sql::Text(text) if text.contains('\0') => return None,
        Sql::Text(text) => format!("'{}'", text.replace('\'', "''")),
        Sql::Blob(data) => format!(
            "X'{}'",
            data.iter().map(|b| format!("{b:02X}")).collect::<String>()
        ),
    };
    Some(format!("{} = {literal}", plain(name)))
}

impl Database {
    /// The second value warns about changes that only a writer could show.
    fn open(mut source: Source) -> Result<(Self, bool)> {
        let log = |source: &Source| source.prefix.get(19) == Some(&2);
        let mut hidden = false;
        let mut conn = if let (Input::File(..), Some(path)) = (&source.input, &source.path) {
            let beside = |suffix| {
                let mut path = path.clone().into_os_string();
                path.push(suffix);
                PathBuf::from(path)
            };
            // Joining a write-ahead log needs its shared index, which SQLite
            // would create. Without one there is no writer to agree with.
            let logged = log(&source) && beside("-wal").metadata().is_ok_and(|m| m.len() > 0);
            let shared = logged && beside("-shm").exists();
            hidden = logged && !shared;
            let mut url = url::Url::from_file_path(path)
                .ok()
                .context("Cannot open this path as a database")?;
            url.set_query(Some(if log(&source) && !shared {
                "mode=ro&immutable=1"
            } else {
                "mode=ro"
            }));
            Connection::open_with_flags(
                url.as_str(),
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?
        } else {
            source.buffer_up_to(MEMORY)?;
            ensure!(
                source.prefix.len() as u64 <= MEMORY,
                "A database in Git or an archive is limited to 256 MiB"
            );
            // A buffer has no log, but the header can still ask for one.
            if log(&source) {
                source.prefix[18..20].fill(1);
            }
            let mut conn = Connection::open_in_memory()?;
            let data = source.prefix.as_slice();
            conn.deserialize_read_exact("main", data, data.len(), true)?;
            conn
        };
        conn.busy_timeout(Duration::from_secs(2))?;
        // Leave the log to its writer, even when that has gone.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        // Sort in memory. Rows of a view could otherwise reach the disk.
        conn.execute_batch(
            "PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; PRAGMA cell_size_check=ON",
        )?;
        let limit = Arc::new(Mutex::new(Limit::default()));
        let current = limit.clone();
        conn.progress_handler(
            10_000,
            Some(move || {
                let limit = current.lock().unwrap();
                limit.late() || limit.stop.as_ref().is_some_and(|stop| stop())
            }),
        )?;
        let database = Self {
            conn: Mutex::new(conn),
            limit,
        };
        Ok((database, hidden))
    }

    /// Views can compute forever, so those need a limit.
    pub fn run<T>(&self, limit: &Limit, run: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        *self.limit.lock().unwrap() = limit.clone();
        let result = run(&conn);
        *self.limit.lock().unwrap() = Limit::default();
        result.map_err(|error| match error.downcast_ref::<rusqlite::Error>() {
            Some(e) if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) => {
                if limit.late() {
                    anyhow::anyhow!("This view takes too long to compute")
                } else {
                    anyhow::anyhow!(Stopped)
                }
            }
            _ => error.downcast().map_or_else(|error| error, reason),
        })
    }

    fn items(&self) -> Result<Vec<Item>> {
        let mut items = self.run(&Limit::default(), |conn| {
            let list = conn
                .prepare(
                    "SELECT name, type, wr FROM pragma_table_list
                 WHERE schema = 'main' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
                 ORDER BY type = 'shadow', type = 'view', name COLLATE NOCASE",
                )?
                .query_map([], |r| {
                    Ok((
                        Item {
                            name: r.get(0)?,
                            kind: r.get(1)?,
                            fields: vec![],
                            key: vec![],
                        },
                        r.get::<_, bool>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>();
            Ok(list?)
        })?;
        for (item, no_rowid) in &mut items {
            // Opening a broken view reports its error in place.
            item.fields = self.fields(&item.name).unwrap_or_default();
            if !matches!(item.kind.as_str(), "table" | "shadow") {
                continue;
            }
            item.key = if *no_rowid {
                let key = Field::primary(&item.fields).into_iter();
                key.map(|i| quote(&item.fields[i].name)).collect()
            } else {
                // A column can take over a name of the row number.
                let taken = |name: &&str| {
                    let mut fields = item.fields.iter();
                    !fields.any(|f| f.name.eq_ignore_ascii_case(name))
                };
                let mut names = ["rowid", "_rowid_", "oid"].into_iter();
                names.find(taken).map(Into::into).into_iter().collect()
            };
        }
        Ok(items.into_iter().map(|(item, _)| item).collect())
    }

    fn fields(&self, table: &str) -> Result<Vec<Field>> {
        self.run(&Limit::default(), |conn| {
            let mut links = BTreeMap::<u32, Link>::new();
            let mut statement = conn.prepare(
                "SELECT id, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1)
                 ORDER BY id, seq",
            )?;
            let mut rows = statement.query([table])?;
            while let Some(r) = rows.next()? {
                let link = links.entry(r.get(0)?).or_default();
                link.table = r.get(1)?;
                link.columns.push((r.get(2)?, r.get(3)?));
            }
            let mut links: Vec<_> = links.into_values().map(Arc::new).collect();
            // A column can be part of several. Its own says the most.
            links.sort_by_key(|link| link.columns.len());
            let link = |name: &str| {
                let uses = |link: &&Arc<Link>| {
                    let mut columns = link.columns.iter();
                    columns.any(|(from, _)| from.eq_ignore_ascii_case(name))
                };
                links.iter().find(uses).cloned()
            };
            let fields = conn.prepare(
                "SELECT name, type, \"notnull\", pk FROM pragma_table_xinfo(?1) WHERE hidden <> 1",
            )?
            .query_map([table], |r| {
                let name: String = r.get(0)?;
                Ok(Field {
                    link: link(&name),
                    name: name.into(),
                    kind: r.get(1)?,
                    required: r.get(2)?,
                    key: r.get(3)?,
                    side: None,
                })
            })?
            .collect::<rusqlite::Result<_>>();
            Ok(fields?)
        })
    }

    // The definitions themselves, first in the list of tables.
    fn definitions(&self) -> Result<Vec<[String; 3]>> {
        self.run(&Limit::default(), |conn| {
            let list = conn
                .prepare(
                    "SELECT name, type, sql FROM sqlite_schema
                 WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND sql IS NOT NULL
                 ORDER BY type = 'trigger', type = 'index', type = 'view', name COLLATE NOCASE",
                )?
                .query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]))?
                .collect::<rusqlite::Result<_>>();
            Ok(list?)
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Cut {
    Preview,
    /// All text, but only the start of binary data.
    Text,
    Whole,
}

pub fn value(value: ValueRef, cut: Cut) -> Value {
    let (kind, text) = match value {
        ValueRef::Null => (Kind::Null, String::new()),
        ValueRef::Integer(n) => (Kind::Number, n.to_string()),
        ValueRef::Real(n) => (Kind::Number, format!("{n:?}")),
        ValueRef::Text(bytes) => {
            let long = cut == Cut::Preview && bytes.len() > PREVIEW;
            let mut shown = if long { &bytes[..PREVIEW] } else { bytes };
            if long
                && let Err(e) = std::str::from_utf8(shown)
                && e.error_len().is_none()
            {
                shown = &shown[..e.valid_up_to()];
            }
            let mut text = String::from_utf8_lossy(shown).into_owned();
            if long {
                text.push('…');
            }
            (Kind::Text, text)
        }
        ValueRef::Blob(bytes) => {
            use std::fmt::Write;
            let whole = cut == Cut::Whole;
            let shown = if whole {
                bytes.len()
            } else {
                bytes.len().min(32)
            };
            let mut text = String::with_capacity(shown * 2 + 32);
            for b in &bytes[..shown] {
                let _ = write!(text, "{b:02X}");
            }
            if !whole {
                let more = match shown {
                    0 => "",
                    _ if shown < bytes.len() => "… · ",
                    _ => " · ",
                };
                let _ = write!(text, "{more}{} bytes", bytes.len());
            }
            (Kind::Blob, text)
        }
    };
    Value::new(kind, text.into(), None)
}

/// What a cell holds, unless only the start of it was read.
pub fn sql(value: &Value) -> Option<Sql> {
    let text = &*value.text;
    match value.kind {
        Kind::Number => (text.parse().map(Sql::Integer))
            .or_else(|_| text.parse().map(Sql::Real))
            .ok(),
        Kind::Null => Some(Sql::Null),
        Kind::Text if text.len() > PREVIEW && text.ends_with('…') => None,
        Kind::Text | Kind::Date | Kind::Bool | Kind::Error => Some(Sql::Text(text.to_owned())),
        Kind::Blob => {
            let digits = text.split(" · ").next()?.as_bytes();
            let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
            let bytes = digits.chunks(2).map(byte);
            bytes.collect::<Option<_>>().map(Sql::Blob)
        }
    }
}

pub(super) struct Contents {
    pub sheets: Vec<Sheet>,
    /// Changes wait in a log that only a writer can join.
    pub hidden: bool,
}

type Definitions = Option<Vec<[String; 3]>>;

pub(super) fn load(
    inputs: &mut [Option<Source>; 2],
    cancel: &dyn Fn() -> bool,
) -> Result<Contents> {
    let compare = inputs.iter().all(Option::is_some);
    let mut hidden = false;
    let mut small = true;
    let mut definitions = [None, None];
    let mut tables = indexmap::IndexMap::<String, [Option<(Item, Arc<Database>)>; 2]>::new();
    // Follow the order of the new version.
    for side in [1, 0] {
        let Some(source) = inputs[side].take() else {
            continue;
        };
        // A new database is an empty file until something is written.
        if source.size == 0 {
            continue;
        }
        small &= source.size <= SMALL;
        let (db, log) = Database::open(source).context(Side(side))?;
        hidden |= log;
        definitions[side] = Some(db.definitions().context(Side(side))?);
        let db = Arc::new(db);
        for item in db.items().context(Side(side))? {
            let pair = tables.entry(item.name.clone()).or_default();
            pair[side] = Some((item, db.clone()));
        }
        ensure!(!cancel(), "Cancelled");
    }
    let mut budget = Budget::default();
    let views = Instant::now() + VIEWS;
    let mut sheets = Vec::with_capacity(tables.len() + 1);
    for (name, pair) in tables {
        ensure!(!cancel(), "Cancelled");
        sheets.push(match pair {
            [Some(old), Some(new)] => compare_table(name, old, new, views, &mut budget, cancel)?,
            [old, new] => {
                let side = usize::from(new.is_some());
                let mut sheet = paged(new.or(old).unwrap(), views);
                sheet.change = compare.then_some(side);
                sheet.stop = compare;
                sheet
            }
        });
    }
    let counted = !compare && small;
    if counted {
        for pager in sheets.iter().filter_map(|s| s.rows.pager()) {
            // An unreadable table shows its error in place.
            if pager.keyed() && pager.error().is_none() {
                let _ = pager.reach(usize::MAX, &Limit::default(), cancel);
                ensure!(!cancel(), "Cancelled");
            }
        }
    }
    sheets.insert(0, overview(definitions, &sheets, counted, compare));
    Ok(Contents { sheets, hidden })
}

fn overview(
    definitions: [Definitions; 2],
    sheets: &[Sheet],
    counted: bool,
    compare: bool,
) -> Sheet {
    let mut names = vec!["Name", "Type", "Definition"];
    if counted {
        names.insert(2, "Rows");
    }
    let text = |text: String| Value::new(Kind::Text, text.into(), None);
    let mut rows = [vec![], vec![]];
    for (side, list) in definitions.into_iter().enumerate() {
        for (i, [name, kind, sql]) in list.into_iter().flatten().enumerate() {
            let mut row = Row::new(i as u32 + 1);
            row.side = side;
            let sheet = sheets.iter().find(|s| *s.name == *name);
            row.push(0, text(name));
            if counted {
                let listed = sheet.filter(|_| matches!(kind.as_str(), "table" | "view"));
                let total = listed.and_then(|s| s.rows.pager()?.total());
                let total = total.map(|n| n.to_string()).unwrap_or_default();
                row.push(2, Value::new(Kind::Number, total.into(), None));
            }
            row.push(1, text(kind));
            row.push(names.len() - 1, text(sql));
            row.cells.sort_by_key(|c| c.col);
            rows[side].push(row);
        }
    }
    let fields: Vec<_> = names.into_iter().map(Field::named).collect();
    let rows = if compare {
        keyed(rows, &[0, 1], &fields)
    } else {
        rows.into_iter().flatten().collect()
    };
    Sheet::plain(SCHEMA.into(), rows.into(), fields)
}

fn paged((item, db): (Item, Arc<Database>), views: Instant) -> Sheet {
    let pager = Pager::new(db, &item.name, &item.fields, &item.key);
    pager.start(views);
    Sheet::plain(item.name, Rows::Paged(pager.into()), item.fields)
}

// Columns only in the old version keep their place among the others.
fn merge(old: &[Field], new: &[Field]) -> Vec<Field> {
    let mut fields = new.to_vec();
    for f in &mut fields {
        f.side = place(old, &f.name).is_none().then_some(1);
    }
    let mut at = 0;
    for f in old {
        if let Some(i) = place(&fields, &f.name) {
            at = i + 1;
        } else {
            fields.insert(at, f.clone());
            fields[at].side = Some(0);
            at += 1;
        }
    }
    fields
}

fn place(fields: &[Field], name: &str) -> Option<usize> {
    fields.iter().position(|f| *f.name == *name)
}

fn compare_table(
    name: String,
    old: (Item, Arc<Database>),
    new: (Item, Arc<Database>),
    views: Instant,
    budget: &mut Budget,
    cancel: &dyn Fn() -> bool,
) -> Result<Sheet> {
    // Everything else follows from the tables and definitions.
    if old.0.kind != "table" || new.0.kind != "table" {
        let mut sheet = paged(new, views);
        sheet.note = Some("Not compared".into());
        return Ok(sheet);
    }
    let fields = merge(&old.0.fields, &new.0.fields);
    let mut budget_left = true;
    let pagers = [&old, &new]
        .map(|(item, db)| Arc::new(Pager::new(db.clone(), &item.name, &item.fields, &item.key)));
    let items = [&old.0, &new.0];
    match differences(items, &pagers, &fields, budget, &mut budget_left, cancel) {
        Ok(None) => Ok(paged(new, views)),
        Ok(Some((rows, whole))) => {
            let blob = |r: &Row| r.cells.iter().any(|c| c.value.kind == Kind::Blob);
            let stored = rows.iter().any(blob).then_some(pagers);
            let mut sheet = Sheet::plain(name, rows.into(), fields);
            sheet.stored = stored;
            sheet.note = (!whole).then(|| "Unchanged rows are hidden".into());
            Ok(sheet)
        }
        Err(error) => {
            ensure!(!cancel(), "Cancelled");
            let mut sheet = paged(new, views);
            sheet.stop = true;
            sheet.note = Some(if budget_left {
                format!("Cannot compare · {error:#}")
            } else {
                "Too many changes to compare".into()
            });
            Ok(sheet)
        }
    }
}

pub fn checksum(data: &[u8]) -> String {
    format!("{:08x}", crc32fast::hash(data))
}

/// The rows to show, and whether those are all rows. None if both match.
fn differences(
    pair: [&Item; 2],
    pagers: &[Arc<Pager>; 2],
    fields: &[Field],
    budget: &mut Budget,
    fits: &mut bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<(Vec<Row>, bool)>> {
    let slots = pair.map(|item| {
        let slots = item.fields.iter().map(|f| place(fields, &f.name).unwrap());
        slots.collect::<Vec<_>>()
    });
    let shared: Vec<_> = (0..fields.len())
        .filter_map(|slot| {
            let [a, b] = slots.each_ref().map(|s| s.iter().position(|v| *v == slot));
            Some([a?, b?])
        })
        .collect();
    // First find out which rows differ, keeping only their hashes.
    let hash = |side: usize, row: &rusqlite::Row| -> Result<u64> {
        let mut hash = DefaultHasher::new();
        for columns in &shared {
            match row.get_ref(columns[side])? {
                ValueRef::Null => 0.hash(&mut hash),
                ValueRef::Integer(n) => (1, n).hash(&mut hash),
                ValueRef::Real(n) => (2, n.to_bits()).hash(&mut hash),
                ValueRef::Text(text) => (3, text).hash(&mut hash),
                ValueRef::Blob(data) => (4, data).hash(&mut hash),
            }
        }
        Ok(hash.finish())
    };
    let mut counts = HashMap::<u64, i64>::new();
    let mut cells = 0;
    for (side, pager) in pagers.iter().enumerate() {
        pager.scan(cancel, &mut |_, row| {
            cells += slots[side].len();
            *counts.entry(hash(side, row)?).or_default() += [-1, 1][side];
            Ok(())
        })?;
    }
    let counts = counts.into_iter().filter(|(_, n)| *n != 0);
    let differ: HashSet<u64> = counts.map(|(hash, _)| hash).collect();
    if differ.is_empty() && fields.iter().all(|f| f.side.is_none()) {
        return Ok(None);
    }
    let whole = cells <= FULL;
    let mut rows = [vec![], vec![]];
    for (side, pager) in pagers.iter().enumerate() {
        pager.scan(cancel, &mut |i, r| {
            if !whole && !differ.contains(&hash(side, r)?) {
                return Ok(());
            }
            let mut row = Row::new(i as u32 + 1);
            row.side = side;
            for (col, &slot) in slots[side].iter().enumerate() {
                let data = r.get_ref(col)?;
                let mut cell = value(data, Cut::Text);
                if let ValueRef::Blob(data) = data {
                    // Tell apart binary data with the same start and size.
                    cell.text = format!("{} · {}", cell.text, checksum(data)).into();
                }
                *fits = budget.add(cell.text.len()).is_ok();
                ensure!(*fits, "Too many changes");
                row.push(slot, cell);
            }
            row.cells.sort_by_key(|c| c.col);
            row.id = identity(r, slots[side].len())?;
            rows[side].push(row);
            Ok(())
        })?;
    }
    let keys = pair.map(|item| {
        let key = Field::primary(&item.fields).into_iter();
        let key = key.map(|i| place(fields, &item.fields[i].name).unwrap());
        key.collect::<Vec<_>>()
    });
    let rows = if !keys[0].is_empty() && keys[0] == keys[1] {
        keyed(rows, &keys[0], fields)
    } else {
        unkeyed(rows, fields)
    };
    Ok(Some((rows, whole)))
}

#[cfg(test)]
mod tests {
    use super::{
        super::{order::Order, pager::Seek},
        *,
    };

    fn write(path: &std::path::Path, sql: &str) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(sql).unwrap();
        conn
    }

    fn cells(sheet: &Sheet) -> Vec<String> {
        let mut out = vec![];
        let mut visit = |_: usize, r: &Row| {
            let sign = [["", ""], ["-", "+"]][usize::from(r.changed)][r.side];
            let cells = r.cells.iter().map(|c| {
                let mark = if c.change.is_some() { "*" } else { "" };
                format!("{mark}{}", c.display())
            });
            out.push(format!("{sign}{}", cells.collect::<Vec<_>>().join("|")));
            Ok(())
        };
        let all = 0..=usize::MAX;
        (sheet.rows.each(all, Cut::Whole, &|| false, &mut visit)).unwrap();
        out
    }

    #[test]
    fn comparison_pairs_rows_by_key_and_columns_by_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = |name: &str, sql: &str| -> Result<_> {
            let path = dir.path().join(name);
            drop(write(&path, sql));
            Ok(Some(Source::bytes(std::fs::read(path)?)))
        };
        let mut inputs = [
            source(
                "old",
                "CREATE TABLE t(id INTEGER PRIMARY KEY, gone, name);
                 INSERT INTO t VALUES (1, 'a', 'x'), (2, 'b', 'y'), (4, 'c', NULL);
                 CREATE TABLE same(v); INSERT INTO same VALUES (1);",
            )?,
            source(
                "new",
                "CREATE TABLE t(id INTEGER PRIMARY KEY, name, extra);
                 INSERT INTO t VALUES (1, 'x', 7), (3, 'z', 8), (4, '', 9);
                 CREATE TABLE same(v); INSERT INTO same VALUES (1);",
            )?,
        ];
        let sheets = load(&mut inputs, &|| false)?.sheets;
        let names: Vec<_> = sheets.iter().map(|s| &*s.name).collect();
        assert_eq!(names, [SCHEMA, "same", "t"]);
        assert!(matches!(sheets[1].rows, Rows::Paged(_)));
        let fields: Vec<_> = (sheets[2].fields.iter().map(|f| (&*f.name, f.side))).collect();
        assert_eq!(
            fields,
            [
                ("id", None),
                ("gone", Some(0)),
                ("name", None),
                ("extra", Some(1))
            ]
        );
        assert_eq!(
            cells(&sheets[2]),
            ["1|a|x|7", "-*2|*b|*y", "+*3|*z|*8", "-4|c|*", "+4|*|9"]
        );
        Ok(())
    }

    #[test]
    fn pages_cover_every_row_with_or_without_a_rowid() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("data");
        drop(write(
            &path,
            "CREATE TABLE a(rowid TEXT, v);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1024)
             INSERT INTO a SELECT 'same', i FROM n;
             DELETE FROM a WHERE v = 300;
             CREATE TABLE b(x, y, PRIMARY KEY (x, y)) WITHOUT ROWID;
             INSERT INTO b SELECT v / 300, v FROM a;
             CREATE VIEW c AS SELECT v FROM a;",
        ));
        let mut inputs = [None, Some(Source::disk(dir.path(), "data")?)];
        let sheets = load(&mut inputs, &|| false)?.sheets;
        let values = (1..=1024).filter(|v| *v != 300);
        let expected =
            |text: &dyn Fn(usize) -> String| values.clone().map(text).collect::<Vec<_>>();
        assert_eq!(cells(&sheets[1]), expected(&|v| format!("same|{v}")));
        assert_eq!(cells(&sheets[2]), expected(&|v| format!("{}|{v}", v / 300)));
        assert_eq!(cells(&sheets[3]), expected(&|v| v.to_string()));
        assert!(sheets[1..].iter().all(|s| s.rows.len() == 1023));

        let mut inputs = [None, Some(Source::disk(dir.path(), "data")?)];
        for sheet in &load(&mut inputs, &|| false)?.sheets[1..3] {
            let whole = sheet.rows.pager().unwrap();
            let column = quote(&sheet.fields[1].name);
            let view = |filter: Option<&str>, descending: Option<bool>| {
                let order = descending.map(|descending| Order { col: 1, descending });
                Arc::new(whole.view(&sheet.fields, filter, order))
            };
            let find = |pager: &Arc<Pager>, v: i64| {
                let tests = vec![(column.clone(), Sql::Integer(v))];
                pager.seek(Some(Seek {
                    tests,
                    near: 7,
                    reveal: false,
                }));
                pager.settle(&(Arc::new(|| false) as Stop));
                let found = pager.found().unwrap();
                (found.row, found.exact)
            };
            let even = format!("{column} % 2 = 0 -- even");
            for v in [2, 256, 258, 512, 514, 1024] {
                let place = v as usize - 1 - usize::from(v > 300);
                assert_eq!(find(&view(None, None), v), (place, true));
                assert_eq!(find(&view(None, Some(false)), v), (place, true));
                assert_eq!(find(&view(None, Some(true)), v), (1022 - place, true));
                let place = v as usize / 2 - 1 - usize::from(v > 300);
                assert_eq!(find(&view(Some(&even), None), v), (place, true));
                assert_eq!(find(&view(Some(&even), Some(true)), v), (510 - place, true));
            }
            assert_eq!(find(&view(None, None), 300), (7, false));
            assert_eq!(find(&view(Some(&even), Some(true)), 3), (7, false));
            let wrong = view(Some("v % 2 = 0 or y % 2 = 0"), None);
            assert!(wrong.reach(0, &Limit::default(), &|| false).is_err());
            for descending in [None, Some(false), Some(true)] {
                let rows = Rows::Paged(view(Some(&even), descending));
                let mut values = vec![];
                rows.each(0..=usize::MAX, Cut::Whole, &|| false, &mut |_, r| {
                    values.push(r.cells[1].display().parse::<usize>()?);
                    Ok(())
                })?;
                let mut expected: Vec<_> = (1..=512).map(|v| v * 2).filter(|v| *v != 300).collect();
                if descending == Some(true) {
                    expected.reverse();
                }
                assert_eq!((&values, rows.len()), (&expected, 511));
                rows.pager()
                    .unwrap()
                    .all(Cut::Text, &|| false, &mut |i, r| {
                        assert_eq!(r.cells[1].display(), values[i].to_string());
                        expected.retain(|v| *v != values[i]);
                        Ok(())
                    })?;
                assert!(expected.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn cells_read_back_as_the_values_they_show() {
        for value in [
            Sql::Integer(-3),
            Sql::Real(1.),
            Sql::Real(1e300),
            Sql::Text("a · b".into()),
            Sql::Blob(vec![0, 10, 255]),
        ] {
            assert_eq!(
                sql(&super::value((&value).into(), Cut::Preview)),
                Some(value)
            );
        }
        let cut = super::value(ValueRef::Blob(&[7; 40]), Cut::Preview);
        assert_eq!(sql(&cut), None);
    }

    #[test]
    fn suggested_conditions_find_the_value_they_came_from() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("CREATE TABLE t(plain, \"group\", \"a \"\"b\")")?;
        for value in [
            Sql::Null,
            Sql::Integer(-3),
            Sql::Real(0.1),
            Sql::Real(f64::NEG_INFINITY),
            Sql::Text("it's \"ü\"\n".into()),
            Sql::Blob(vec![0, 10, 255]),
        ] {
            conn.execute("DELETE FROM t", [])?;
            conn.execute("INSERT INTO t VALUES (?1, ?1, ?1)", [&value])?;
            for name in ["plain", "group", "a \"b"] {
                let read = sql(&super::value((&value).into(), Cut::Preview)).unwrap();
                let test = condition(name, &read).unwrap();
                let sql = format!("SELECT count(*) FROM t WHERE {test}");
                assert_eq!(conn.query_row(&sql, [], |r| r.get::<_, i64>(0))?, 1);
            }
        }
        Ok(())
    }

    #[test]
    fn write_ahead_log_is_joined_only_with_its_writer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("live");
        let writer = write(
            &path,
            "PRAGMA journal_mode = WAL; CREATE TABLE t(v); INSERT INTO t VALUES (1);",
        );
        let look = |name: &str| -> Result<_> {
            let mut inputs = [None, Some(Source::disk(dir.path(), name)?)];
            let contents = load(&mut inputs, &|| false)?;
            Ok((contents.sheets.get(1).map(cells), contents.hidden))
        };
        writer.execute_batch("PRAGMA wal_checkpoint; INSERT INTO t VALUES (2);")?;
        let both = Some(vec!["1".to_owned(), "2".to_owned()]);
        let first = Some(vec!["1".to_owned()]);
        assert_eq!(look("live")?, (both.clone(), false));
        // A copy without the shared index has no writer to ask.
        std::fs::copy(&path, dir.path().join("copy"))?;
        std::fs::copy(dir.path().join("live-wal"), dir.path().join("copy-wal"))?;
        assert_eq!(look("copy")?, (first, true));
        drop(writer);
        assert_eq!(look("live")?, (both, false));
        let mut names: Vec<_> = std::fs::read_dir(dir.path())?
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["copy", "copy-wal", "live"]);
        Ok(())
    }
}
