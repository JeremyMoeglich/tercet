//! A read-only view over records. Keep original row and column coordinates,
//! even across embedded newlines or large gaps in a sparse worksheet.
mod chosen;
mod compare;
mod database;
mod delimited;
mod entry;
mod filter;
mod links;
mod next;
mod order;
mod pager;
mod pairs;
mod read;
mod survey;
mod view;

use crate::work::Work;
use crate::{
    document::{Jump, Side},
    find::{Finder, Found, Pattern},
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
use pairs::Pairs;
use rusqlite::types::Value as Sql;
use std::{ops::Range, sync::Arc};
use survey::{Extents, Survey};
use unicode_width::UnicodeWidthStr;

pub use database::{MAGIC, Stop};
pub use entry::{Entry, Values};
pub use read::NotWorkbook;
pub use view::grouped;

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
#[derive(Clone, Hash, Eq, PartialEq)]
struct Cell {
    col: u32,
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

#[derive(Clone)]
struct Row {
    number: u32,
    /// Where the fields of delimited text start.
    source: Box<[(u32, u32)]>,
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
            col: col as u32,
            value,
            change: None,
        });
    }
    /// The line in a text file, or else the number of the row.
    fn line(&self) -> u32 {
        let start = self.source.first();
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
    fn label(&self, col: u32) -> Option<&str> {
        let v = &self.cell(col)?.value;
        (v.formula.is_none() && !v.text.is_empty() && v.text.len() <= 128).then_some(&v.text)
    }

    fn cell(&self, col: u32) -> Option<&Cell> {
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
    col: u32,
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
    index: u32,
    /// Space for the columns left out before this one.
    gap: f32,
    width: f32,
    /// Enough to read every value and all of the heading.
    wanted: f32,
    numeric: bool,
    /// Came after the others were on screen, which don't make room for it.
    late: bool,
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
        let mut columns = Self::layout(shown, &fields, 0..0);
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
    fn delimited(records: Records) -> Self {
        let sheet = Self {
            pinned: records.heading(),
            ..Self::plain(String::new(), Rows::Records(records.into()), vec![])
        };
        sheet.surveyed()
    }

    /// The same rows with what is known about the columns by now.
    fn surveyed(&self) -> Self {
        let Rows::Records(records) = &self.rows else {
            unreachable!("only a file is surveyed while it is read");
        };
        let survey = records.survey();
        self.with(survey.extents().layout(), survey.counts.usual())
    }

    /// The same rows in other columns.
    fn with(&self, columns: Vec<Column>, usual: Option<usize>) -> Self {
        let Rows::Records(records) = &self.rows else {
            unreachable!("only a file is surveyed while it is read");
        };
        Self {
            columns,
            usual,
            pinned: self.pinned.clone(),
            filter: self.filter.clone(),
            order: self.order,
            whole: self.whole.clone(),
            ..Self::plain(String::new(), Rows::Records(records.clone()), vec![])
        }
    }

    /// Two versions of a delimited file, and the changed cells.
    fn pairs(
        sides: [Records; 2],
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<(Self, Vec<Point>)> {
        let (pairs, edits) = Pairs::new(sides, cancel)?;
        let (usual, pinned, extents) = pairs.survey();
        let mut columns = extents.layout();
        let headers = pairs.headers.clone();
        // The name of an added or removed column has a sign.
        if let Some(h) = &headers {
            for c in columns.iter_mut().filter(|c| h.extra(c.index)) {
                c.width += 2. * CHAR;
                c.wanted += 2. * CHAR;
            }
        }
        let sheet = Self {
            columns,
            pinned,
            usual: usual.filter(|_| headers.is_none()),
            headers,
            ..Self::plain(String::new(), Rows::Pairs(pairs.into()), vec![])
        };
        Ok((sheet, edits))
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

    fn key(&self) -> u32 {
        let key = self.fields.iter().position(|f| f.key == 1);
        key.map_or(0, |i| i as u32)
            .max(self.headers.as_ref().map_or(0, |h| h.slots[0]))
    }

    fn spot(&self, side: usize, col: u32) -> Spot {
        let field = self.heading(side, col);
        Spot { col, field }
    }

    fn order_spot(&self, order: Option<Order>) -> Option<(Spot, bool)> {
        order.map(|order| (self.spot(1, order.col), order.descending))
    }

    fn heading(&self, side: usize, col: u32) -> Option<Box<str>> {
        if let Some(field) = self.fields.get(col as usize) {
            return Some((&*field.name).into());
        }
        let mut rows = self.pinned.clone().filter_map(|i| self.rows.get(i));
        let row = rows.find(|r| !r.paired || r.side == side)?;
        row.label(col).map(Into::into)
    }

    /// Where a row is that is known by its number.
    fn position(&self, number: u32) -> Option<usize> {
        let record = (number as usize).saturating_sub(1);
        match &self.rows {
            Rows::Records(records) => return records.row_of(record),
            Rows::Pairs(pairs) => return pairs.position(1, record),
            _ => (),
        }
        let mut rows = self.rows.loaded().iter();
        rows.position(|r| r.number == number)
    }

    /// The row at the old address, unless its record has moved.
    fn locate(&self, location: &Location, stop: &dyn Fn() -> bool) -> usize {
        let near = location.place.min(self.rows.len().saturating_sub(1));
        let record = (location.row as usize).saturating_sub(1);
        let row = match &self.rows {
            Rows::Records(records) => Some(records.row_of(record)),
            Rows::Pairs(pairs) => Some(pairs.position(location.side, record)),
            _ => None,
        };
        if let Some(row) = row {
            let row = row.unwrap_or(near);
            let Some(name) = location.record.as_deref() else {
                return row;
            };
            if self.rows.get(row).is_some_and(|r| self.holds(&r, location)) {
                return row;
            }
            let found = match &self.rows {
                Rows::Pairs(pairs) => {
                    let found = unique(pairs.named(location.side, name, stop).into_iter());
                    found.and_then(|record| pairs.position(location.side, record))
                }
                Rows::Records(records) => {
                    let found = unique(records.named(0, name, stop).into_iter());
                    found.and_then(|record| records.row_of(record))
                }
                _ => None,
            };
            return found.unwrap_or(row);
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

    fn layout(rows: &[Arc<Row>], fields: &[Field], pinned: Range<usize>) -> Vec<Column> {
        let mut extents = Extents::default();
        for (i, f) in fields.iter().enumerate() {
            let width = f.name.width() + if f.side.is_some() { 2 } else { 0 };
            let link = f.link.as_ref().map_or(0, |link| link.table.width() + 4);
            let extent = extents.column(i as u32);
            extent.width = width;
            extent.heading = width + f.kind.width() + 2 + link;
        }
        for (i, row) in rows.iter().enumerate() {
            for c in &row.cells {
                let changed = c.change.is_some_and(|change| change.kind);
                let width = survey::width(c.display()) + if changed { 10 } else { 0 };
                let extent = extents.column(c.col);
                extent.width = extent.width.max(width);
                if i >= pinned.end && !c.value.text.is_empty() {
                    let number = c.value.kind == Kind::Number;
                    extent.numeric = Some(number && extent.numeric != Some(false));
                }
            }
        }
        extents.layout()
    }

    /// Where each column goes. Spare room is for those that are cut short.
    fn place(&self, room: f32) -> Vec<Rangef> {
        let settled = || self.columns.iter().filter(|c| !c.late);
        let used: f32 = settled().map(|c| c.gap + c.width).sum();
        let lacking: f32 = settled().map(|c| c.wanted - c.width).sum();
        let share = ((room - used) / lacking.max(1.)).clamp(0., 1.);
        let mut x = 0.;
        let places = self.columns.iter().map(|c| {
            let start = x + c.gap;
            let share = if c.late { 0. } else { share };
            x = start + c.width + ((c.wanted - c.width) * share).floor();
            Rangef::new(start, x)
        });
        places.collect()
    }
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

/// What the columns on screen were laid out for.
struct Laid {
    /// The rows that were in view.
    rows: Range<usize>,
    survey: Arc<Survey>,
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
    /// All cells are selected, also those that are still being read.
    all: bool,
    laid: Option<Laid>,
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

/// The changes in all sheets, in order.
fn changes(compare: bool, sheets: &[Sheet]) -> Vec<Point> {
    let mut edits = vec![];
    for (i, s) in sheets.iter().enumerate().filter(|_| compare) {
        s.edits(i, &mut edits);
    }
    edits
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
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Self> {
        let kind = Input::of(info);
        let compare = inputs.iter().all(Option::is_some);
        if kind.delimited() {
            let mut name = "";
            let mut open = |side: usize| -> Result<Option<Records>> {
                let Some(source) = inputs[side].take() else {
                    return Ok(None);
                };
                let encoding = source.encoding(encoding);
                name = encoding.name();
                let tab = kind == Input::Tsv;
                let records = Records::open(source, encoding, tab, side, cancel);
                Ok(Some(records.context(Side(side))?))
            };
            let (sheet, edits) = match [open(0)?, open(1)?] {
                [Some(old), Some(new)] => Sheet::pairs([old, new], cancel)?,
                [old, new] => {
                    let records = new.or(old).context("No versions to show")?;
                    (Sheet::delimited(records), vec![])
                }
            };
            return Ok(Self {
                encoding: name,
                ..Self::new(info, kind, compare, vec![sheet], edits)
            });
        }
        let mut sheets = IndexMap::<String, [Option<Vec<Row>>; 2]>::new();
        let mut parts = read::Parts::default();
        if kind == Input::Database {
            let contents = database::load(inputs, cancel)?;
            let edits = changes(compare, &contents.sheets);
            return Ok(Self {
                hidden: contents.hidden,
                reader: Some(Reader::new()),
                ..Self::new(info, kind, compare, contents.sheets, edits)
            });
        }
        for side in [1, 0] {
            let Some(s) = &mut inputs[side] else { continue };
            // Differences and formulas need everything.
            ensure!(s.size <= read::SIZE, "Workbook exceeds 256 MiB");
            // A stream has no known end. Read one byte past the table
            // budget at most, leaving the rest available to the pager.
            s.buffer_up_to(read::SIZE).context(Side(side))?;
            let bytes = &s.prefix;
            ensure!(bytes.len() as u64 <= read::SIZE, "Workbook exceeds 256 MiB");
            if bytes.is_empty() && compare {
                continue;
            }
            let data = read::workbook(bytes, cancel, &mut parts, side).context(Side(side))?;
            for (name, rows) in data {
                sheets.entry(name).or_default()[side] = Some(rows);
            }
        }
        ensure!(!sheets.is_empty(), "No worksheets found");
        let sheets = sheets.into_iter();
        let sheets = sheets.map(|(name, data)| Sheet::new(name, data, compare));
        let sheets: Vec<_> = sheets.collect();
        let edits = changes(compare, &sheets);
        parts.retain(|_, [a, b]| a != b);
        Ok(Self {
            macros: parts.keys().any(|name| {
                name.rsplit('/')
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("vbaProject.bin"))
            }),
            parts: parts.len(),
            ..Self::new(info, kind, compare, sheets, edits)
        })
    }

    fn new(
        info: FileInfo,
        kind: Input,
        compare: bool,
        sheets: Vec<Sheet>,
        mut edits: Vec<Point>,
    ) -> Self {
        edits.dedup();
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
            all: false,
            laid: None,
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

    /// The table was read again. Columns stay as they are until more is known
    /// about the new ones, and so does a condition that is being typed.
    pub fn keep(&mut self, old: &mut Self) {
        let (s, before) = (&self.sheets[0], &old.sheets[0]);
        if let (Rows::Records(records), Some(laid)) = (&s.rows, old.laid.take())
            && let survey = records.survey()
            && !survey.complete
            && s.columns.len() <= before.columns.len()
            && s.spot(1, 0) == before.spot(1, 0)
        {
            let kept = s.with(before.columns.clone(), survey.counts.usual());
            self.sheets = [Arc::new(kept)].into();
            let rows = laid.rows;
            self.laid = Some(Laid { rows, survey });
        }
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
        self.all = false;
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
            .partition_point(|c| (c.col as usize) < self.selection.col);
        let &(line, col) = row.source.get(at).or_else(|| row.source.last())?;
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
                let stop = || stale.as_ref().is_none_or(|stale| stale());
                let found = match &self.sheets[0].rows {
                    Rows::Records(records) => records.at(at, &stop),
                    Rows::Pairs(pairs) => pairs.at(side, at, &stop),
                    _ => None,
                };
                if let Some((row, col)) = found {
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
    /// Up to the last of them, also if it is still being read.
    all: bool,
}

impl Cells {
    fn sheet(&self) -> &Sheet {
        &self.sheets[self.a.sheet]
    }
    /// One cell that is ready to copy. Database rows on screen are cut short.
    pub fn single(&self) -> Option<&str> {
        let row = self.sheet().rows.loaded().get(self.a.row)?;
        let col = self.sheet().columns[self.a.col].index;
        (self.a == self.b).then(|| row.cell(col).map_or("", Cell::display))
    }
    pub fn write(&self, out: &mut impl std::io::Write, cancel: impl Fn() -> bool) -> Result<()> {
        let mut rows = between(self.a.row, self.b.row);
        let mut cols = between(self.a.col, self.b.col);
        let mut s = self.sheet();
        let mut whole = s.columns.len() > 1 && cols.clone().count() == s.columns.len();
        let surveyed;
        if self.all || whole {
            // A view that isn't shown to its end isn't copied to its end.
            if self.all && !s.rows.pager().is_some_and(|pager| pager.capped()) {
                rows = *rows.start()..=usize::MAX;
            }
            if let Rows::Records(records) = &s.rows {
                // These rows can have columns that nobody has seen yet.
                let last = if self.all { usize::MAX } else { *rows.end() };
                records.surveyed(&cancel, |survey| survey.records > last)?;
                surveyed = s.surveyed();
                s = &surveyed;
            }
            cols = 0..=s.columns.len() - 1;
            whole = s.columns.len() > 1;
        }
        let alone = self.a == self.b && !self.all;
        // Whole rows say what is in them.
        let mut names = vec![];
        if whole {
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
            let cells = s.columns[cols.clone()].iter().map(|c| row.cell(c.index));
            write_line(out, cells.map(|c| c.map_or("", Cell::display)), alone)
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

/// The matches to step through and mark. Others are only counted.
const HITS: usize = 1_000_000;

/// Look through the cells that aren't in memory, and those of a comparison
/// like them.
fn search(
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
        // Only quotes read differently in a file.
        let near = !pattern.regex && !pattern.query.contains('"');
        let near = near.then_some(&re);
        for (sheet, s) in sheets.iter().enumerate() {
            let result = s.search(sheet, &re, near, cancel, &mut found);
            if cancel() {
                return found;
            }
            if let Err(error) = result {
                let name = [&*s.name, " · "].concat();
                let name = if s.name.is_empty() { "" } else { &name };
                let text = format!("Not all rows were searched · {name}{error:#}");
                found.partly.get_or_insert(text);
            }
        }
        found.hits.sort_unstable();
        found.hits.dedup();
        found.first = found.hits.partition_point(|hit| *hit < from);
        found.ahead = found.hits.get(found.first) != Some(&from);
        found
    })
}

impl Found<Vec<Point>> {
    fn add(&mut self, hit: Point, re: &regex::Regex) {
        if self.hits.len() < HITS {
            self.hits.push(hit);
        } else {
            self.rest.get_or_insert_with(|| (0, re.clone())).0 += 1;
        }
    }
}

impl Sheet {
    fn search(
        &self,
        sheet: usize,
        re: &regex::Regex,
        near: Option<&regex::Regex>,
        cancel: &dyn Fn() -> bool,
        found: &mut Found<Vec<Point>>,
    ) -> Result<()> {
        // In a file, the place of a column is its index.
        let place = |col: u32| match &self.rows {
            Rows::Records(_) | Rows::Pairs(_) => col as usize,
            _ => self.columns.partition_point(|c| c.index < col),
        };
        let mut look = |row: usize, r: &Row| {
            for cell in &r.cells {
                let formula = cell.value.formula.as_ref();
                if re.is_match(&cell.value.text) || formula.is_some_and(|f| re.is_match(f)) {
                    let col = place(cell.col);
                    found.add(Point { sheet, row, col }, re);
                }
            }
            Ok(())
        };
        match &self.rows {
            Rows::Paged(pager) => pager.all(Cut::Text, cancel, &mut look),
            Rows::Loaded(_) => (self.rows).each(0..=usize::MAX, Cut::Text, cancel, &mut look),
            Rows::Pairs(pairs) => pairs.find(re, near, cancel, &mut |row, col| {
                found.add(Point { sheet, row, col }, re);
            }),
            Rows::Records(records) => records.find(re, near, cancel, &mut |row, col| {
                found.add(Point { sheet, row, col }, re);
            }),
        }
    }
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
