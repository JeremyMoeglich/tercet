//! A read-only view over records. Keep original row and column coordinates,
//! even across embedded newlines or large gaps in a sparse worksheet.
mod compare;
mod database;
mod delimited;
mod entry;
mod filter;
mod links;
mod next;
mod order;
mod pager;
mod read;
mod view;

use crate::work::Work;
use crate::{
    document::{Jump, Side},
    find::{self, Finder, Found, Pattern},
    format::{FileInfo, Format},
    pages::Source,
};
use anyhow::{Context, Result, ensure};
use compare::Headers;
use database::Cut;
use delimited::Records;
use eframe::egui::Rangef;
use indexmap::IndexMap;
use links::{Link, Uses};
use next::Next;
use order::Order;
use pager::{Pager, Reader, Rows};
use rusqlite::types::Value as Sql;
use std::{collections::BTreeMap, ops::Range, sync::Arc};
use unicode_width::UnicodeWidthStr;

pub use database::{MAGIC, Stop};
pub use entry::{Entry, Values};
pub use read::NotWorkbook;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Input {
    Csv,
    Tsv,
    Workbook,
    Database,
}
impl Input {
    pub fn of(info: FileInfo) -> Self {
        info.table.unwrap_or(if info.format == Format::Archive {
            Self::Workbook
        } else {
            Self::Csv
        })
    }
    pub fn detect(name: &str, format: Format) -> Option<Self> {
        match (format, crate::document::extension(name).as_str()) {
            (Format::Text, "csv") => Some(Self::Csv),
            (Format::Text, "tsv" | "tab") => Some(Self::Tsv),
            (Format::Archive, "xlsx" | "xlsm" | "xltx" | "xltm") => Some(Self::Workbook),
            _ => None,
        }
    }
    /// Read from text that has a view of its own.
    fn delimited(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv)
    }
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Kind {
    Text,
    Number,
    Date,
    Bool,
    Error,
    Null,
    Blob,
}

#[derive(Clone, Hash, Eq, PartialEq)]
struct Value {
    kind: Kind,
    text: Box<str>,
    formula: Option<Box<str>>,
}
impl Value {
    fn new(kind: Kind, text: Box<str>, formula: Option<Box<str>>) -> Self {
        Self {
            kind,
            text,
            formula,
        }
    }
    fn display(&self, formula: bool) -> &str {
        if self.text.is_empty() || formula && self.formula.is_some() {
            self.formula.as_deref().unwrap_or("")
        } else {
            &self.text
        }
    }
}
#[derive(Hash, Eq, PartialEq)]
struct Cell {
    col: u16,
    value: Value,
    change: Option<Change>,
}
#[derive(Hash, Eq, PartialEq, Clone, Copy)]
struct Change {
    kind: bool,
    prefix: u32,
    formula: bool,
}

impl Cell {
    fn display(&self) -> &str {
        self.value.display(self.change.is_some_and(|c| c.formula))
    }
}

struct Row {
    number: u32,
    source: [Box<[(u32, u32)]>; 2],
    cells: Vec<Cell>,
    side: usize,
    changed: bool,
    paired: bool,
    /// What singles this row out in its database.
    id: Box<[Sql]>,
}
impl Row {
    fn new(number: u32) -> Self {
        Self {
            number,
            source: Default::default(),
            cells: vec![],
            side: 1,
            changed: false,
            paired: false,
            id: Default::default(),
        }
    }
    fn push(&mut self, col: usize, value: Value) {
        self.cells.push(Cell {
            col: col as u16,
            value,
            change: None,
        });
    }
    /// The line in a text file, or else the number of the row.
    fn line(&self) -> u32 {
        let start = self.source[self.side].first();
        start.map_or(self.number, |(line, _)| line + 1)
    }
    fn hashed(&self) -> bool {
        let first = self.cells.first();
        first.is_some_and(|c| c.value.text.starts_with('#'))
    }

    /// Colors and issue numbers start like this too, but in rows of the usual width.
    fn comment(&self, usual: Option<usize>) -> bool {
        self.hashed() && usual.is_some_and(|width| self.cells.len() != width)
    }

    // Short, literal identifiers only. Long cell contents and formulas
    // never need to be retained in navigation history.
    fn label(&self, col: u16) -> Option<&str> {
        let v = &self.cell(col)?.value;
        (v.formula.is_none() && !v.text.is_empty() && v.text.len() <= 128).then_some(&v.text)
    }

    fn cell(&self, col: u16) -> Option<&Cell> {
        self.cells
            .binary_search_by_key(&col, |c| c.col)
            .ok()
            .map(|i| &self.cells[i])
    }
}

type SheetData = IndexMap<String, Vec<Row>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    sheet: usize,
    row: usize,
    col: usize,
}

/// A column, by its heading if others come or go before it.
#[derive(PartialEq)]
struct Spot {
    col: u16,
    field: Option<Box<str>>,
}

#[derive(PartialEq)]
pub struct Location {
    sheet: Arc<str>,
    /// The number of the row, and where it is among those shown.
    row: u32,
    place: usize,
    record: Option<Box<str>>,
    id: Box<[Sql]>,
    spot: Spot,
    /// All of the row is selected.
    whole: bool,
    compare: bool,
    side: usize,
    offset: (f32, f64),
    /// The selected row was in view.
    seen: bool,
    filter: Option<Arc<str>>,
    /// A column, and whether the largest value comes first.
    order: Option<(Spot, bool)>,
}

/// What the reader asked for that goes beyond the cells on screen.
pub enum Action {
    Source,
    Sheet(usize),
    /// Open the selected row, or the value of a single cell.
    Entry,
    /// Show the rows that are ready now.
    Arrive,
    Missing(String),
}

/// What a database says about a column.
#[derive(Clone)]
struct Field {
    name: Arc<str>,
    kind: String,
    required: bool,
    /// Position in the primary key, from one.
    key: u32,
    link: Option<Arc<Link>>,
    /// The only version with this column.
    side: Option<usize>,
}

impl Field {
    fn named(name: &str) -> Self {
        Self {
            name: name.into(),
            kind: String::new(),
            required: false,
            key: 0,
            link: None,
            side: None,
        }
    }

    /// The places of the fields that make up the primary key.
    fn primary(fields: &[Self]) -> Vec<usize> {
        let mut key: Vec<_> = (0..fields.len()).filter(|&i| fields[i].key > 0).collect();
        key.sort_by_key(|&i| fields[i].key);
        key
    }
}

/// Width of a character in a cell.
const CHAR: f32 = 7.9;
/// Columns with more characters are cut short if there is no room to spare.
const LONG: usize = 38;

fn pixels(chars: usize) -> f32 {
    chars as f32 * CHAR + 20.
}

#[derive(Clone)]
struct Column {
    index: u16,
    /// Space for the columns left out before this one.
    gap: f32,
    width: f32,
    /// Enough to read every value and all of the heading.
    wanted: f32,
    numeric: bool,
}

struct Sheet {
    name: Arc<str>,
    rows: Rows,
    columns: Vec<Column>,
    /// The rows of the heading, which stay in view.
    pinned: Range<usize>,
    /// How many fields most records of delimited text have.
    usual: Option<usize>,
    headers: Option<Headers>,
    /// The only version with this sheet.
    change: Option<usize>,
    fields: Vec<Field>,
    note: Option<String>,
    /// Where to read the binary data of a comparison, which only shows its start.
    stored: Option<[Arc<Pager>; 2]>,
    /// The whole sheet counts as one change.
    stop: bool,
    /// The condition that these rows meet.
    filter: Option<Arc<str>>,
    order: Option<Order>,
    /// The same table with all rows in their own order.
    whole: Option<Arc<Sheet>>,
}

impl Sheet {
    fn plain(name: String, rows: Rows, fields: Vec<Field>) -> Self {
        let first = rows.pager().map(|pager| pager.first());
        let shown = first.as_deref().unwrap_or(rows.loaded());
        let mut columns = Self::layout(shown, &fields, 0..0, None, true);
        // The values of a slow view are not known yet. They can use spare room.
        if shown.is_empty() && rows.pager().is_some_and(|pager| pager.total().is_none()) {
            for c in &mut columns {
                c.wanted = c.wanted.max(pixels(LONG));
            }
        }
        Self {
            name: name.into(),
            rows,
            columns,
            pinned: 0..0,
            usual: None,
            headers: None,
            change: None,
            fields,
            note: None,
            stored: None,
            stop: false,
            filter: None,
            order: None,
            whole: None,
        }
    }

    /// A delimited file on its own.
    fn delimited(records: Records) -> Result<Self> {
        let sample = records.sample()?;
        let (usual, pinned) = shape(&sample);
        let columns = Self::layout(&sample, &[], pinned.clone(), usual, false);
        Ok(Self {
            columns,
            pinned,
            usual,
            ..Self::plain(String::new(), Rows::Records(records), vec![])
        })
    }

    /// The same table with all rows in their own order.
    fn all(self: &Arc<Self>) -> &Arc<Self> {
        self.whole.as_ref().unwrap_or(self)
    }

    /// Other rows of the same table.
    fn view(self: &Arc<Self>, rows: Rows, filter: Option<&str>, order: Option<Order>) -> Arc<Self> {
        Arc::new(Self {
            name: self.name.clone(),
            rows,
            columns: self.columns.clone(),
            pinned: self.pinned.clone(),
            usual: self.usual,
            headers: None,
            change: self.change,
            fields: self.fields.clone(),
            note: self.note.clone(),
            stored: None,
            stop: self.stop,
            filter: filter.map(Into::into),
            order,
            whole: Some(self.clone()),
        })
    }

    fn key(&self) -> u16 {
        let key = self.fields.iter().position(|f| f.key == 1);
        key.map_or(0, |i| i as u16)
            .max(self.headers.as_ref().map_or(0, |h| h.slots[0]))
    }

    fn spot(&self, side: usize, col: u16) -> Spot {
        let field = self.heading(side, col);
        Spot { col, field }
    }

    fn order_spot(&self, order: Option<Order>) -> Option<(Spot, bool)> {
        order.map(|order| (self.spot(1, order.col), order.descending))
    }

    fn heading(&self, side: usize, col: u16) -> Option<Box<str>> {
        if let Some(field) = self.fields.get(usize::from(col)) {
            return Some((&*field.name).into());
        }
        let mut rows = self.pinned.clone().filter_map(|i| self.rows.get(i));
        let row = rows.find(|r| !r.paired || r.side == side)?;
        row.label(col).map(Into::into)
    }

    /// Where a row is that is known by its number.
    fn position(&self, number: u32) -> Option<usize> {
        if let Rows::Records(records) = &self.rows {
            return records.row_of((number as usize).saturating_sub(1));
        }
        let mut rows = self.rows.loaded().iter();
        rows.position(|r| r.number == number)
    }

    /// The row at the old address, unless its record has moved.
    fn locate(&self, location: &Location, stop: &dyn Fn() -> bool) -> usize {
        let near = location.place.min(self.rows.len().saturating_sub(1));
        if let Rows::Records(records) = &self.rows {
            let row = self.position(location.row).unwrap_or(near);
            let Some(name) = location.record.as_deref() else {
                return row;
            };
            if self.rows.get(row).is_some_and(|r| self.holds(&r, location)) {
                return row;
            }
            let mut found = vec![];
            let _ = records.cells(None, stop, &mut |field| {
                if field.col == 0 && field.text == name.as_bytes() {
                    found.push(field.place.record);
                }
                Ok(())
            });
            let record = unique(found.into_iter());
            return record.and_then(|r| records.row_of(r)).unwrap_or(row);
        }
        let rows = self.rows.loaded();
        let row = rows
            .iter()
            .position(|r| r.number == location.row && (!r.changed || r.side == location.side))
            .unwrap_or(near);
        let known = location.record.is_some() || !location.id.is_empty();
        if !known || rows.get(row).is_some_and(|r| self.holds(r, location)) {
            return row;
        }
        let same = |r: &Row| (!r.paired || r.side == location.side) && self.holds(r, location);
        let rows = rows.iter().enumerate();
        unique(rows.filter_map(|(i, r)| same(r).then_some(i))).unwrap_or(row)
    }

    fn column(&self, spot: &Spot, side: usize) -> Option<usize> {
        let place = self.columns.iter().position(|c| c.index == spot.col);
        let same = |c: &Column| self.heading(side, c.index) == spot.field;
        if spot.field.is_none() || place.is_some_and(|i| same(&self.columns[i])) {
            return place;
        }
        let columns = self.columns.iter().enumerate();
        unique(columns.filter_map(|(i, c)| same(c).then_some(i))).or(place)
    }

    /// Text of a typed sheet is text even if it looks like a number.
    fn layout(
        rows: &[Arc<Row>],
        fields: &[Field],
        pinned: Range<usize>,
        usual: Option<usize>,
        typed: bool,
    ) -> Vec<Column> {
        #[derive(Default)]
        struct Extent {
            width: usize,
            heading: usize,
            numeric: Option<bool>,
        }
        let mut extents = BTreeMap::<u16, Extent>::new();
        for (i, f) in fields.iter().enumerate() {
            let width = f.name.width() + if f.side.is_some() { 2 } else { 0 };
            let link = f.link.as_ref().map_or(0, |link| link.table.width() + 4);
            let extent = Extent {
                width,
                heading: width + f.kind.width() + 2 + link,
                numeric: None,
            };
            extents.insert(i as u16, extent);
        }
        for (i, row) in rows.iter().enumerate() {
            for c in &row.cells {
                let text = c.display();
                let mut width = text[..text.floor_char_boundary(text.len().min(160))].width();
                if c.change.is_some_and(|change| change.kind) {
                    width += 10;
                }
                let extent = extents.entry(c.col).or_default();
                // A comment runs past its column anyway.
                if i < pinned.start || row.comment(usual) {
                    continue;
                }
                extent.width = extent.width.max(width);
                if i >= pinned.end && extent.numeric != Some(false) && !c.value.text.is_empty() {
                    let kind = c.value.kind;
                    let text = || kind == Kind::Text && !typed && order::numeric(&c.value.text);
                    extent.numeric = Some(kind == Kind::Number || text());
                }
            }
        }
        let mut next = 0;
        let columns = extents.into_iter().map(|(index, extent)| {
            let gap = if index > next { 10. } else { 0. };
            next = index + 1;
            Column {
                index,
                gap,
                width: pixels(extent.width.clamp(7, LONG)),
                wanted: pixels(extent.width.max(extent.heading).max(7)),
                numeric: extent.numeric == Some(true),
            }
        });
        columns.collect()
    }

    /// Where each column goes. Spare room is for those that are cut short.
    fn place(&self, room: f32) -> Vec<Rangef> {
        let used: f32 = self.columns.iter().map(|c| c.gap + c.width).sum();
        let lacking: f32 = self.columns.iter().map(|c| c.wanted - c.width).sum();
        let share = ((room - used) / lacking.max(1.)).clamp(0., 1.);
        let mut x = 0.;
        let places = self.columns.iter().map(|c| {
            let start = x + c.gap;
            x = start + c.width + ((c.wanted - c.width) * share).floor();
            Rangef::new(start, x)
        });
        places.collect()
    }
}

/// How many fields most records have, and the rows that name them. A title and
/// comments can come before those. Data on the first line is no heading.
fn shape(rows: &[Arc<Row>]) -> (Option<usize>, Range<usize>) {
    // Rows that can be comments only matter if there are no others.
    let mut counts = BTreeMap::<usize, (usize, usize)>::new();
    for row in rows {
        let (sure, all) = counts.entry(row.cells.len()).or_default();
        *sure += usize::from(!row.hashed());
        *all += 1;
    }
    let usual = counts.iter().max_by_key(|(_, count)| **count);
    let usual = usual.map(|(width, _)| *width);
    let width = |r: &Arc<Row>| Some(r.cells.len());
    let above = |r: &&Arc<Row>| width(r) != usual && (r.cells.len() == 1 || r.comment(usual));
    let above = rows.iter().take_while(above).count();
    let start = if rows.get(above).map(width) == Some(usual) {
        above
    } else {
        0
    };
    let first = rows.get(start).map(|r| r.number);
    let names = rows[start..].iter().take_while(|r| Some(r.number) == first);
    // Years are numbers too, and name columns.
    let data = |c: &Cell| {
        let text = c.value.text.trim();
        order::numeric(text) && !text.bytes().all(|b| b.is_ascii_digit())
    };
    let named = !names.clone().any(|r| r.cells.iter().any(data));
    let end = start + if named { names.count() } else { 0 };
    (usual, start..end)
}

fn unique(mut positions: impl Iterator<Item = usize>) -> Option<usize> {
    let first = positions.next()?;
    positions.next().is_none().then_some(first)
}

/// A condition being typed. Enter applies it, unless SQLite rejects it.
#[derive(Default)]
struct Draft {
    sheet: usize,
    text: String,
    /// Take or give up the keyboard in the next frame.
    focus: Option<bool>,
    typing: bool,
    /// What the field was filled in with.
    suggestion: Option<String>,
    error: Option<String>,
}

pub struct Table {
    pub info: FileInfo,
    pub encoding: &'static str,
    sheets: Arc<[Arc<Sheet>]>,
    edits: Vec<Point>,
    compare: bool,
    pub kind: Input,
    parts: usize,
    macros: bool,
    /// Recent changes in a log beside the database can't be read.
    hidden: bool,
    reader: Option<Reader>,
    selection: Point,
    anchor: Point,
    reveal: bool,
    finder: Finder<Point>,
    draft: Draft,
    next: Option<Next>,
    uses: Option<Uses>,
    updated: bool,
    offset: (f32, f64),
    seen: bool,
    paging: crate::scroll::Paging,
    menu: Option<view::Target>,
}

impl crate::document::Navigation for Table {
    fn has_changes(&self) -> bool {
        !self.edits.is_empty()
    }

    fn step_change(&mut self, back: bool, wrap: bool) -> bool {
        let mut from = self.edit_key();
        if !back && self.whole_row() {
            // All of its changes have been in view.
            from.col = usize::MAX;
        }
        if let Some(next) = crate::diff::next_change(&self.edits, Some(from), back) {
            self.go(next);
            true
        } else {
            wrap && self.edge(back)
        }
    }

    fn has_matches(&self) -> bool {
        self.finder.has_matches()
    }
    fn handles_escape(&self, finding: bool) -> bool {
        self.can_arrange() && (self.draft.typing || !finding)
    }
}
impl Table {
    pub fn load(
        inputs: &mut [Option<Source>; 2],
        info: FileInfo,
        encoding: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let kind = Input::of(info);
        let workbook = kind == Input::Workbook;
        let compare = inputs.iter().all(Option::is_some);
        if kind.delimited() && !compare {
            let side = usize::from(inputs[1].is_some());
            let source = inputs[side].take().context("No versions to show")?;
            let encoding = source.encoding(encoding);
            let tab = kind == Input::Tsv;
            let records = Records::open(source, encoding, tab, side, cancel)?;
            return Ok(Self {
                encoding: encoding.name(),
                ..Self::new(info, kind, compare, vec![Sheet::delimited(records)?])
            });
        }
        let mut encoding_name = "";
        let mut sheets = IndexMap::<String, [Option<Vec<Row>>; 2]>::new();
        let mut parts = read::Parts::default();
        if kind == Input::Database {
            let contents = database::load(inputs, cancel)?;
            return Ok(Self {
                hidden: contents.hidden,
                reader: Some(Reader::new()),
                ..Self::new(info, kind, compare, contents.sheets)
            });
        }
        for side in [1, 0] {
            let Some(s) = &mut inputs[side] else { continue };
            // Differences and formulas need everything.
            ensure!(s.size <= read::SIZE, "Input exceeds 32 MiB");
            let enc = s.encoding(encoding);
            // A stream has no known end. Read one byte past the table
            // budget at most, leaving the rest available to the pager.
            s.buffer_up_to(read::SIZE).context(Side(side))?;
            let bytes = &s.prefix;
            ensure!(bytes.len() as u64 <= read::SIZE, "Input exceeds 32 MiB");
            let data = if workbook {
                if bytes.is_empty() && compare {
                    continue;
                }
                read::workbook(bytes, cancel, &mut parts, side).context(Side(side))?
            } else {
                encoding_name = enc.name();
                let rows = delimited::all(bytes, enc, kind == Input::Tsv, side, cancel);
                IndexMap::from([(String::new(), rows.context(Side(side))?)])
            };
            for (name, rows) in data {
                sheets.entry(name).or_default()[side] = Some(rows);
            }
        }
        ensure!(!sheets.is_empty(), "No worksheets found");
        let sheets = sheets.into_iter();
        let sheets = sheets.map(|(name, data)| Sheet::new(name, data, compare, workbook));
        let sheets = sheets.collect();
        parts.retain(|_, [a, b]| a != b);
        Ok(Self {
            macros: parts.keys().any(|name| {
                name.rsplit('/')
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("vbaProject.bin"))
            }),
            parts: parts.len(),
            encoding: encoding_name,
            ..Self::new(info, kind, compare, sheets)
        })
    }

    fn new(info: FileInfo, kind: Input, compare: bool, sheets: Vec<Sheet>) -> Self {
        let mut edits = Vec::new();
        if compare {
            for (i, s) in sheets.iter().enumerate() {
                s.edits(i, &mut edits);
            }
            edits.dedup();
        }
        let mut table = Self {
            macros: false,
            parts: 0,
            info,
            edits,
            encoding: "",
            sheets: sheets.into_iter().map(Arc::new).collect(),
            compare,
            kind,
            hidden: false,
            reader: None,
            selection: Point::default(),
            anchor: Point::default(),
            reveal: true,
            finder: Finder::default(),
            draft: Draft::default(),
            next: None,
            uses: None,
            updated: true,
            offset: Default::default(),
            seen: true,
            paging: Default::default(),
            menu: None,
        };
        table.edge(false);
        table
    }

    fn sheet_edits(&self, sheet: usize) -> &[Point] {
        let from = self.edits.partition_point(|p| p.sheet < sheet);
        &self.edits[from..self.edits.partition_point(|p| p.sheet <= sheet)]
    }

    fn edit_key(&self) -> Point {
        let mut p = self.selection;
        let s = &self.sheets[p.sheet];
        if s.stop {
            p.row = 0;
            p.col = 0;
        } else if let Some(r) = s.rows.get(p.row)
            && r.changed
        {
            if r.paired {
                p.row -= r.side;
            } else {
                p.col = 0;
            }
        }
        p
    }
    fn go(&mut self, mut p: Point) {
        let s = &self.sheets[p.sheet];
        if let Some(r) = s.rows.get(p.row) {
            if r.changed && !r.paired {
                p.col = s.columns.partition_point(|c| c.index < r.cells[0].col);
            } else if r.paired && r.cell(s.columns[p.col].index).is_none() {
                p.row += 1;
            }
        }
        self.select(p, false);
    }
    /// Whether the rows can be filtered and sorted.
    pub fn can_arrange(&self) -> bool {
        // Both versions of a row stay together.
        let sheet = &self.sheets[self.selection.sheet];
        !self.compare || sheet.rows.pager().is_some()
    }

    /// Whether a row is selected rather than its cells. Those of the schema
    /// stand for something else.
    fn whole_row(&self) -> bool {
        let last = self.sheets[self.selection.sheet].columns.len();
        let last = last.saturating_sub(1);
        let cells = last == 0 || self.schema(self.selection.sheet);
        !cells && between(self.selection.col, self.anchor.col) == (0..=last)
    }

    /// Type a condition, starting from the one that the selected cell meets.
    pub fn edit_filter(&mut self) {
        self.draft.focus = Some(true);
        if self.draft.text.is_empty() {
            self.draft.suggestion = self.condition();
            self.draft.text = self.draft.suggestion.clone().unwrap_or_default();
        }
    }

    /// The table was read again while a condition is being typed.
    pub fn keep_draft(&mut self, old: &mut Self) {
        let sheet = self.selection.sheet;
        let before = &old.sheets[old.selection.sheet];
        // The condition that the old one was still working on has been applied.
        let applied = old.wanted(old.selection.sheet).0 != before.filter.as_deref()
            && old.draft.condition() == self.draft.condition();
        if old.draft.typing && !applied && self.sheets[sheet].name == before.name {
            self.draft = Draft {
                sheet,
                ..std::mem::take(&mut old.draft)
            };
        }
    }

    /// Go where an action of this table leads.
    pub fn open(&mut self, action: &Action) {
        match *action {
            Action::Sheet(sheet) => self.open_sheet(sheet),
            Action::Arrive => self.arrive(),
            Action::Source | Action::Entry | Action::Missing(_) => (),
        }
    }

    fn edge(&mut self, back: bool) -> bool {
        let Some(next) = crate::diff::next_change(&self.edits, None, back) else {
            return false;
        };
        self.go(next);
        true
    }

    fn select(&mut self, p: Point, extend: bool) {
        self.place(p, extend);
        self.redirect();
    }

    fn place(&mut self, p: Point, extend: bool) {
        if self.selection.sheet != p.sheet {
            self.offset = Default::default()
        }
        self.selection = p;
        self.uses = None;
        if !extend || self.anchor.sheet != p.sheet {
            self.anchor = p;
        }
        self.updated = true;
        self.reveal = true;
    }

    pub fn take_location(&mut self) -> Option<Location> {
        let returning = self.next.as_ref().is_some_and(|next| next.returns());
        // A file can be empty while it is written again.
        let empty = self.sheets[self.selection.sheet].columns.is_empty();
        if returning || empty || !std::mem::take(&mut self.updated) {
            return None;
        }
        let mut location = self.location();
        // Rows that are still being arranged count, but not those elsewhere.
        if self.next.as_ref().is_some_and(|next| next.goal.stays()) {
            let sheet = self.selection.sheet;
            let (filter, order) = self.wanted(sheet);
            location.filter = filter.map(Into::into);
            location.order = self.sheets[sheet].order_spot(order);
        }
        Some(location)
    }

    /// The selected place among the rows on screen.
    fn location(&self) -> Location {
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let sought = self.sought();
        let r = self.current();
        let side = r.as_ref().map_or(1, |r| r.side);
        let near = sought.as_ref().map_or(p.row, |seek| seek.near);
        let sought = sought.iter().flat_map(|seek| &seek.tests);
        let sought = || sought.map(|(_, value)| value.clone()).collect();
        Location {
            sheet: s.name.clone(),
            row: r.as_ref().map_or(near as u32 + 1, |r| r.number),
            place: near,
            record: r.as_ref().and_then(|r| r.label(s.key())).map(Into::into),
            id: r.as_ref().map_or_else(sought, |r| r.id.clone()),
            spot: s.spot(side, s.columns.get(p.col).map_or(0, |c| c.index)),
            whole: self.whole_row(),
            side,
            compare: self.compare,
            offset: self.offset,
            seen: self.seen,
            filter: s.filter.clone(),
            order: s.order_spot(s.order),
        }
    }

    pub fn source(&self) -> Option<(usize, usize, usize)> {
        if !self.kind.delimited() {
            return None;
        }
        let row = self.sheets[0].rows.get(self.selection.row)?;
        let at = row
            .cells
            .partition_point(|c| usize::from(c.col) < self.selection.col);
        let &(line, col) = row.source[row.side]
            .get(at)
            .or_else(|| row.source[row.side].last())?;
        Some((row.side, line as usize, col as usize))
    }

    /// Go to a place. Without `stale` this is the window's own thread, so
    /// whatever takes time is left for later.
    pub fn restore(&mut self, jump: Option<Jump>, saved: Option<&Location>, stale: Option<Stop>) {
        match jump {
            Some(Jump::Change { back }) => {
                self.edge(back);
            }
            Some(
                Jump::Line { side, line, column }
                | Jump::Restore {
                    side, line, column, ..
                },
            ) if self.kind.delimited() => {
                let at = (line as u32, column as u32);
                if let Rows::Records(records) = &self.sheets[0].rows {
                    let found = records.at(at, &|| stale.as_ref().is_none_or(|stale| stale()));
                    if let Some((row, col)) = found {
                        let col = col.min(self.sheets[0].columns.len() - 1);
                        self.select(Point { sheet: 0, row, col }, false);
                    }
                } else if let Some((row, r)) = self.sheets[0]
                    .rows
                    .loaded()
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.source[side].first().is_some_and(|start| *start <= at))
                    .max_by_key(|(_, r)| r.source[side][0])
                {
                    let mut col = r.source[side].partition_point(|p| *p <= at) - 1;
                    if let Some(h) = &self.sheets[0].headers
                        && side == h.narrow
                    {
                        col = h.slots[col] as usize;
                    }
                    self.select(Point { sheet: 0, row, col }, false);
                }
            }
            _ => {
                if let Some(location) = saved {
                    self.go_back(location, stale);
                }
            }
        }
    }
}

// Large selections go through the same bounded, cancellable clipboard
// path as source. Sparse worksheets can have many more intersections
// than actual cells, even after omitting unused rows and columns.
#[derive(Clone)]
pub struct Cells {
    sheets: Arc<[Arc<Sheet>]>,
    a: Point,
    b: Point,
}

impl Cells {
    fn sheet(&self) -> &Sheet {
        &self.sheets[self.a.sheet]
    }
    fn value<'a>(&self, row: &'a Row, col: usize) -> &'a str {
        let col = self.sheet().columns[col].index;
        row.cell(col).map_or("", Cell::display)
    }
    /// One cell that is ready to copy. Database rows on screen are cut short.
    pub fn single(&self) -> Option<&str> {
        let row = self.sheet().rows.loaded().get(self.a.row)?;
        (self.a == self.b).then(|| self.value(row, self.a.col))
    }
    pub fn write(&self, out: &mut impl std::io::Write, cancel: impl Fn() -> bool) -> Result<()> {
        let rows = between(self.a.row, self.b.row);
        let cols = between(self.a.col, self.b.col);
        ensure!(
            rows.clone().count().saturating_mul(cols.clone().count()) <= 1_000_000,
            "Select at most a million cells to copy"
        );
        let s = self.sheet();
        let alone = self.a == self.b;
        // Whole rows say what is in them.
        let mut names = vec![];
        if s.columns.len() > 1 && cols.clone().count() == s.columns.len() {
            let below = (s.columns.iter()).filter(|_| *rows.start() >= s.pinned.end);
            names.extend(below.map(|c| s.heading(1, c.index).unwrap_or_default()));
        }
        let mut first = names.iter().all(|name| name.is_empty());
        if !first {
            write_line(out, names.iter().map(|name| &**name), alone)?;
        }
        s.rows.each(rows, Cut::Whole, &cancel, &mut |_, row| {
            if !std::mem::take(&mut first) {
                out.write_all(b"\n")?;
            }
            write_line(out, cols.clone().map(|c| self.value(row, c)), alone)
        })
    }
}

fn write_line<'a>(
    out: &mut impl std::io::Write,
    cells: impl Iterator<Item = &'a str>,
    alone: bool,
) -> Result<()> {
    for (i, v) in cells.enumerate() {
        if i > 0 {
            out.write_all(b"\t")?;
        }
        if !alone && v.contains(['\t', '\n', '\r', '"']) {
            write!(out, "\"{}\"", v.replace('"', "\"\""))?;
        } else {
            out.write_all(v.as_bytes())?;
        }
    }
    Ok(())
}

fn between(a: usize, b: usize) -> std::ops::RangeInclusive<usize> {
    a.min(b)..=a.max(b)
}

// Any more are not worth stepping through.
const HITS: usize = 1_000_000;

fn search(
    ctx: &eframe::egui::Context,
    sheets: Arc<[Arc<Sheet>]>,
    pattern: &Pattern,
    from: Point,
) -> Work<Found<Vec<Point>>> {
    let (mut sheet, mut row, mut index) = (0, 0, 0);
    find::scan::<Vec<_>>(ctx, pattern, move |found, re, slice| {
        while let Some(s) = sheets.get(sheet) {
            while let Some(r) = s.rows.loaded().get(row) {
                while let Some(cell) = r.cells.get(index) {
                    let v = &cell.value;
                    if slice.checkpoint(index, || {
                        v.text.len() > 4096 || v.formula.as_ref().is_some_and(|f| f.len() > 4096)
                    }) {
                        return false;
                    }
                    if re.is_match(&v.text) || v.formula.as_ref().is_some_and(|v| re.is_match(v)) {
                        let col = s.columns.partition_point(|c| c.index < cell.col);
                        found.hits.push(Point { sheet, row, col });
                    }
                    index += 1;
                }
                index = 0;
                row += 1;
            }
            row = 0;
            sheet += 1;
        }
        found.first = found.hits.partition_point(|hit| *hit < from);
        found.ahead = found.hits.get(found.first) != Some(&from);
        true
    })
}

// Rows that aren't in memory are read as they are searched.
fn search_stored(
    ctx: &eframe::egui::Context,
    sheets: Arc<[Arc<Sheet>]>,
    pattern: &Pattern,
    from: Point,
) -> Work<Found<Vec<Point>>> {
    let pattern = pattern.clone();
    Work::thread(ctx, move |cancel| {
        let mut found = Found::<Vec<_>>::default();
        let re = match pattern.compile() {
            Ok(re) => re,
            Err(error) => {
                found.error = Some(error);
                return found;
            }
        };
        let hits = &mut found.hits;
        for (sheet, s) in sheets.iter().enumerate() {
            let mut look = |row: usize, col: usize, text: &str| {
                if re.is_match(text) {
                    ensure!(hits.len() < HITS, "Too many matches");
                    let col = s.columns.partition_point(|c| usize::from(c.index) < col);
                    // Later rows can have more fields than there are columns.
                    let col = col.min(s.columns.len() - 1);
                    hits.push(Point { sheet, row, col });
                }
                Ok(())
            };
            let mut visit = |row: usize, r: &Row| {
                let mut cells = r.cells.iter();
                cells.try_for_each(|c| look(row, c.col.into(), &c.value.text))
            };
            let result = match &s.rows {
                Rows::Paged(pager) => pager.all(Cut::Text, cancel, &mut visit),
                Rows::Loaded(_) => (s.rows).each(0..=usize::MAX, Cut::Text, cancel, &mut visit),
                Rows::Records(records) => {
                    let places = records.places();
                    // Only quotes read differently in the file.
                    let near = !pattern.regex && !pattern.query.contains('"');
                    let near = near.then_some(&re);
                    records.cells(near, cancel, &mut |field| {
                        let record = field.place.record;
                        let row = match places.as_ref().map(|places| places[record]) {
                            None => record,
                            Some(Some(row)) => row.get() as usize - 1,
                            // This one isn't shown.
                            Some(None) => return Ok(()),
                        };
                        look(row, field.col, &String::from_utf8_lossy(field.text))
                    })
                }
            };
            hits.sort_unstable();
            hits.dedup();
            found.more = hits.len() == HITS;
            if found.more || cancel() {
                break;
            }
            // A table that can't be read says so in place.
            if let (Rows::Records(_), Err(error)) = (&s.rows, result) {
                found.more = !hits.is_empty();
                found.error = hits.is_empty().then(|| format!("{error:#}"));
            }
        }
        found.first = hits.partition_point(|hit| *hit < from);
        found.ahead = hits.get(found.first) != Some(&from);
        found
    })
}

#[test]
fn inserted_column_and_cell_edit_keep_their_source_positions() -> Result<()> {
    use crate::document::Navigation;
    // The edit follows a quoted separator, line break and a non-BMP character.
    let mut inputs = [
        "sep=;\r\nId;Name;Units\r\n1;\"Crème;\r\n🦀\";9\r\n2;Tea;5\r\n",
        "sep=;\r\nId;Note;Name;Units\r\n1;A;\"Crème;\r\n🦀\";4\r\n2;B;Tea;5\r\n",
    ]
    .map(|s| Some(Source::bytes(s.as_bytes().to_vec())));
    let info = FileInfo::detect("stock.csv", &inputs, 0);
    let mut grid = Table::load(&mut inputs, info, 0, &|| false)?;
    assert_eq!(grid.edits.len(), 2);
    assert_eq!(grid.source(), Some((1, 1, 3)));
    assert!(grid.step_change(false, false));
    assert_eq!(grid.source(), Some((0, 3, 4)));
    grid.restore(
        Some(Jump::Line {
            side: 1,
            line: 3,
            column: 4,
        }),
        None,
        None,
    );
    assert_eq!(grid.source(), Some((1, 3, 4)));
    assert!(!grid.step_change(false, false));
    assert!(grid.step_change(true, false));
    assert_eq!(grid.source(), Some((1, 1, 3)));
    Ok(())
}
