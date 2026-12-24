//! A read-only view over records. Keep original row and column coordinates,
//! even across embedded newlines or large gaps in a sparse worksheet.
mod compare;
mod database;
mod pager;
mod read;
mod view;

use crate::work::Work;
use crate::{
    document::{Jump, Side},
    pages::{FileInfo, Format, Source},
};
use anyhow::{Context, Result, ensure};
use compare::Headers;
use database::Cut;
use eframe::egui::Rangef;
use indexmap::IndexMap;
use pager::{Reader, Rows};
use std::{collections::BTreeMap, sync::Arc, time::Instant};
use unicode_width::UnicodeWidthStr;

pub use database::MAGIC;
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

#[derive(Debug)]
pub struct Problem(pub Input);
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Cannot show table")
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

#[derive(PartialEq)]
pub struct Location {
    sheet: Arc<str>,
    row: u32,
    col: u16,
    record: Option<Box<str>>,
    field: Option<Box<str>>,
    compare: bool,
    side: usize,
    offset: (f32, f64),
    filter: Option<Box<str>>,
}

/// What the reader asked for that goes beyond the cells on screen.
pub enum Action {
    Source,
    Sheet(usize),
    Row(Point),
    Missing(String),
}

/// The values that single out a row, by the place of each field.
type Wanted = Vec<(usize, Value)>;

/// A foreign key, with the columns it refers to unless that's the primary key.
#[derive(Default)]
struct Link {
    table: String,
    columns: Vec<(String, Option<String>)>,
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.table)?;
        let columns: Vec<_> = self.columns.iter().filter_map(|c| c.1.as_deref()).collect();
        match &columns[..] {
            [] => Ok(()),
            [column] => write!(f, ".{column}"),
            _ => write!(f, " ({})", columns.join(", ")),
        }
    }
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
    frozen: usize,
    headers: Option<Headers>,
    /// The only version with this sheet.
    change: Option<usize>,
    fields: Vec<Field>,
    note: Option<String>,
    /// The whole sheet counts as one change.
    stop: bool,
    /// The same table without its filter.
    whole: Option<Arc<Sheet>>,
}

impl Sheet {
    fn plain(name: String, rows: Rows, fields: Vec<Field>) -> Self {
        let first = rows.pager().map(|pager| pager.first());
        let shown = first.as_deref().unwrap_or(rows.loaded());
        let (mut columns, frozen) = Self::layout(shown, &fields, true);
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
            frozen,
            headers: None,
            change: None,
            fields,
            note: None,
            stop: false,
            whole: None,
        }
    }

    fn filtered(self: Arc<Self>, condition: Option<&str>) -> Arc<Self> {
        let whole = self.whole.clone().unwrap_or(self);
        let (Some(condition), Some(pager)) = (condition, whole.rows.pager()) else {
            return whole;
        };
        Arc::new(Self {
            name: whole.name.clone(),
            rows: Rows::Paged(pager.filtered(condition).into()),
            columns: whole.columns.clone(),
            frozen: 0,
            headers: None,
            change: whole.change,
            fields: whole.fields.clone(),
            note: whole.note.clone(),
            stop: whole.stop,
            whole: Some(whole),
        })
    }

    /// The first row with these values.
    fn find(
        &self,
        wanted: &[(usize, Value)],
        side: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<usize>> {
        let values = wanted.iter().map(|(_, value)| database::sql(value));
        let values = values.collect::<Option<Vec<_>>>();
        let values = values.context("This value is too long to look up")?;
        if let Some(pager) = self.rows.pager() {
            let names: Vec<_> = wanted.iter().map(|(i, _)| &*self.fields[*i].name).collect();
            return pager.find(&names, &values, cancel);
        }
        let same = |(col, value): &(usize, Value), sql: &_, row: &Row| {
            row.cell(*col as u16).is_some_and(|c| {
                c.value.text == value.text || database::sql(&c.value).as_ref() == Some(sql)
            })
        };
        Ok(self.rows.loaded().iter().position(|r| {
            (!r.changed || r.side == side)
                && (wanted.iter().zip(&values)).all(|(wanted, sql)| same(wanted, sql, r))
        }))
    }

    fn key(&self) -> u16 {
        let key = self.fields.iter().position(|f| f.key == 1);
        key.map_or(0, |i| i as u16)
            .max(self.headers.as_ref().map_or(0, |h| h.slots[0]))
    }

    fn heading(&self, side: usize, col: u16) -> Option<&str> {
        if let Some(field) = self.fields.get(usize::from(col)) {
            return Some(&field.name);
        }
        let mut rows = self.rows.loaded()[..self.frozen].iter();
        rows.find(|r| !r.paired || r.side == side)?.label(col)
    }

    // Prefer the old address, then an unambiguous record or heading.
    fn locate(&self, location: &Location) -> (usize, usize) {
        let rows = self.rows.loaded();
        let mut row = rows
            .iter()
            .position(|r| r.number == location.row && (!r.changed || r.side == location.side))
            .unwrap_or_default();
        let mut col = self
            .columns
            .iter()
            .position(|c| c.index == location.col)
            .unwrap_or_default();
        let key = self.key();
        if let Some(record) = location.record.as_deref()
            && rows.get(row).and_then(|r| r.label(key)) != Some(record)
            && let Some(i) = unique(rows.iter().enumerate().filter_map(|(i, r)| {
                ((!r.paired || r.side == location.side) && r.label(key) == Some(record))
                    .then_some(i)
            }))
        {
            row = i;
        }
        if let Some(pager) = self.rows.pager() {
            row = (location.row as usize).saturating_sub(1);
            pager.prepare(row);
            row = row.min(self.rows.len().saturating_sub(1));
        }
        let heading = |c: &Column| self.heading(location.side, c.index);
        if let Some(field) = location.field.as_deref()
            && self.columns.get(col).and_then(heading) != Some(field)
            && let Some(i) = unique(
                self.columns
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| (heading(c) == Some(field)).then_some(i)),
            )
        {
            col = i;
        }
        (row, col)
    }

    /// Text of a typed sheet is text even if it looks like a number.
    fn layout(rows: &[Row], fields: &[Field], typed: bool) -> (Vec<Column>, usize) {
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
        let frozen = if fields.is_empty() {
            rows.iter().take_while(|r| r.number == 1).count()
        } else {
            0
        };
        for (i, row) in rows.iter().enumerate() {
            for c in &row.cells {
                let text = c.display();
                let mut width = text[..text.floor_char_boundary(text.len().min(160))].width();
                if c.change.is_some_and(|change| change.kind) {
                    width += 10;
                }
                let extent = extents.entry(c.col).or_default();
                extent.width = extent.width.max(width);
                if i >= frozen && extent.numeric != Some(false) && !c.value.text.is_empty() {
                    let kind = c.value.kind;
                    let text = || kind == Kind::Text && !typed && read::numeric(&c.value.text);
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
        (columns.collect(), frozen)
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

fn unique(mut positions: impl Iterator<Item = usize>) -> Option<usize> {
    let first = positions.next()?;
    positions.next().is_none().then_some(first)
}

#[derive(Default)]
struct Find {
    open: bool,
    focus: bool,
    case: bool,
    /// Where the reader was. The first match follows it.
    from: Point,
    lookup: crate::find::Lookup<Point>,
}

/// A condition being typed. Enter applies it, unless SQLite rejects it.
#[derive(Default)]
struct Draft {
    sheet: usize,
    text: String,
    focus: bool,
    check: Work<Result<String, String>>,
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
    find: Find,
    draft: Draft,
    follow: Option<(Instant, Work<Result<Point, String>>)>,
    updated: bool,
    offset: (f32, f64),
    paging: crate::scroll::Paging,
}

impl crate::document::Navigation for Table {
    fn has_changes(&self) -> bool {
        !self.edits.is_empty()
    }

    fn step_change(&mut self, back: bool, wrap: bool) -> bool {
        if let Some(next) = crate::diff::next_change(&self.edits, Some(self.edit_key()), back) {
            self.go(next);
            true
        } else {
            wrap && self.edge(back)
        }
    }

    fn handles_escape(&self) -> bool {
        self.find.open || self.can_filter()
    }
    fn find(&mut self) {
        if !self.find.open {
            self.find.from = self.selection;
        }
        self.find.open = true;
        self.find.focus = true;
    }
    fn has_matches(&self) -> bool {
        !self.find.lookup.hits().is_empty()
    }
    fn step_match(&mut self, back: bool) {
        self.find.open = true;
        if !self.find.lookup.step(back) {
            self.find();
        }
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
        let mut encoding_name = "";
        let mut sheets = IndexMap::<String, [Option<Vec<Row>>; 2]>::new();
        let mut whole = true;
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
            // Differences and formulas need everything. Records can be cut off.
            let part = !compare && !workbook;
            ensure!(part || s.size <= read::SIZE, "Input exceeds 32 MiB");
            let enc = s.encoding(encoding);
            // A stream has no known end. Read one byte past the table
            // budget at most, leaving the rest available to the pager.
            s.buffer_up_to(read::SIZE)?;
            let bytes = &s.prefix[..s.prefix.len().min(read::SIZE as usize)];
            let cut = bytes.len() < s.prefix.len();
            ensure!(part || !cut, "Input exceeds 32 MiB");
            let data = if workbook {
                if bytes.is_empty() && compare {
                    continue;
                }
                read::workbook(bytes, cancel, &mut parts, side).context(Side(side))?
            } else {
                encoding_name = enc.name();
                let text = read::decode(enc, bytes, !cut)
                    .with_context(|| format!("Not delimited text in {encoding_name}"))?;
                let mut limit = read::Limit { part, cut };
                let rows = read::delimited(&text, kind == Input::Tsv, side, &mut limit, cancel);
                whole &= !limit.cut;
                IndexMap::from([(String::new(), rows.context(Side(side))?)])
            };
            for (name, rows) in data {
                sheets.entry(name).or_default()[side] = Some(rows);
            }
        }
        ensure!(!sheets.is_empty(), "No worksheets found");
        let sheets = sheets.into_iter().map(|(name, data)| {
            let mut sheet = Sheet::new(name, data, compare, workbook);
            sheet.note =
                (!whole).then(|| format!("First {} rows", view::grouped(sheet.rows.len())));
            sheet
        });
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
            find: Find::default(),
            draft: Draft::default(),
            follow: None,
            updated: true,
            offset: Default::default(),
            paging: Default::default(),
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
    /// Show every row of this table again, or only those that meet a condition.
    fn filter(&mut self, sheet: usize, condition: Option<&str>) {
        self.draft = Draft {
            sheet,
            text: condition.unwrap_or("").to_owned(),
            ..Default::default()
        };
        if self.sheets[sheet].rows.filter() == condition {
            return;
        }
        let sheets = self.sheets.iter().cloned().enumerate();
        let sheets = sheets.map(|(i, s)| if i == sheet { s.filtered(condition) } else { s });
        self.sheets = sheets.collect();
        self.find.lookup.restart();
        if self.selection.sheet == sheet {
            self.offset.1 = 0.;
            let col = self.selection.col;
            self.select(Point { sheet, row: 0, col }, false);
        }
    }

    pub fn can_filter(&self) -> bool {
        let sheet = &self.sheets[self.selection.sheet];
        sheet.rows.pager().is_some()
    }

    pub fn edit_filter(&mut self) {
        self.draft.focus = true;
    }

    fn link(&self, p: Point) -> Option<&Arc<Link>> {
        let s = &self.sheets[p.sheet];
        let col = s.columns.get(p.col)?.index;
        let link = s.fields.get(usize::from(col))?.link.as_ref()?;
        let row = s.rows.get(p.row)?;
        (row.cell(col)?.value.kind != Kind::Null).then_some(link)
    }

    /// Look for the row that the selected cell refers to.
    fn follow(&mut self, ctx: &eframe::egui::Context) {
        let Some(link) = self.link(self.selection) else {
            return;
        };
        let work = match self.target(link) {
            Ok((sheet, side, wanted)) => {
                let s = self.sheets[sheet].clone().filtered(None);
                Work::thread(ctx, move |cancel| {
                    let row = s
                        .find(&wanted, side, cancel)
                        .map_err(|e| format!("{e:#}"))?;
                    let col = wanted[0].0 as u16;
                    let col = s.columns.partition_point(|c| c.index < col);
                    row.map(|row| Point { sheet, row, col }).ok_or_else(|| {
                        let tests = wanted.iter().map(|(i, value)| {
                            let value = view::limited(&value.text, 40);
                            format!("{} = {value}", s.fields[*i].name)
                        });
                        let tests = tests.collect::<Vec<_>>().join(" and ");
                        // Only a comparison leaves out rows that exist.
                        let what = if s.rows.pager().is_none() && s.note.is_some() {
                            "shows no changed row"
                        } else {
                            "has no row"
                        };
                        format!("{} {what} where {tests}", s.name)
                    })
                })
            }
            Err(error) => Work::Ready(Err(format!("{error:#}"))),
        };
        self.follow = Some((Instant::now(), work));
    }

    fn target(&self, link: &Link) -> Result<(usize, usize, Wanted)> {
        let s = &self.sheets[self.selection.sheet];
        let row = s.rows.get(self.selection.row).context("Still reading")?;
        let place = |s: &Sheet, name: &str| {
            let mut fields = s.fields.iter();
            fields.position(|f| f.name.eq_ignore_ascii_case(name))
        };
        // The first sheet lists the others.
        let mut sheets = self.sheets.iter().enumerate().skip(1);
        let (sheet, target) = sheets
            .find(|(_, s)| s.name.eq_ignore_ascii_case(&link.table))
            .with_context(|| format!("There is no table named {}", link.table))?;
        let mut key: Vec<_> = (0..target.fields.len())
            .filter(|&i| target.fields[i].key > 0)
            .collect();
        key.sort_by_key(|&i| target.fields[i].key);
        let mut wanted = vec![];
        for (i, (from, to)) in link.columns.iter().enumerate() {
            let to = match to {
                Some(to) => place(target, to)
                    .with_context(|| format!("{} has no column {to}", target.name))?,
                None => *(key.get(i))
                    .with_context(|| format!("{} has no matching primary key", target.name))?,
            };
            let cell = place(s, from).and_then(|col| row.cell(col as u16));
            let value = cell.filter(|c| c.value.kind != Kind::Null);
            let value =
                value.with_context(|| format!("{from} is NULL, so this refers to no row"))?;
            wanted.push((to, value.value.clone()));
        }
        Ok((sheet, s.change.unwrap_or(row.side), wanted))
    }

    /// Go where an action of this table leads.
    pub fn open(&mut self, action: &Action) {
        match *action {
            Action::Sheet(sheet) => self.open_sheet(sheet),
            Action::Row(p) => {
                self.filter(p.sheet, None);
                self.select(p, false);
            }
            Action::Source | Action::Missing(_) => (),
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
        if self.selection.sheet != p.sheet {
            self.offset = Default::default()
        }
        self.selection = p;
        self.follow = None;
        if !extend || self.anchor.sheet != p.sheet {
            self.anchor = p;
        }
        self.updated = true;
        self.reveal = true;
    }

    pub fn take_location(&mut self) -> Option<Location> {
        if !std::mem::take(&mut self.updated) {
            return None;
        }
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let r = s.rows.get(p.row);
        let side = r.as_ref().map_or(1, |r| r.side);
        let col = s.columns.get(p.col).map_or(0, |c| c.index);
        Some(Location {
            sheet: s.name.clone(),
            row: r.as_ref().map_or(p.row as u32 + 1, |r| r.number),
            side,
            col,
            record: r.as_ref().and_then(|r| r.label(s.key())).map(Into::into),
            field: s.heading(side, col).map(Into::into),
            compare: self.compare,
            offset: self.offset,
            filter: s.rows.filter().map(Into::into),
        })
    }

    pub fn source(&self) -> Option<(usize, usize, usize)> {
        if !self.kind.delimited() {
            return None;
        }
        let row = self.sheets[0].rows.loaded().get(self.selection.row)?;
        let at = row
            .cells
            .partition_point(|c| usize::from(c.col) < self.selection.col);
        let &(line, col) = row.source[row.side]
            .get(at)
            .or_else(|| row.source[row.side].last())?;
        Some((row.side, line as usize, col as usize))
    }

    pub fn restore(&mut self, jump: Option<Jump>, saved: Option<&Location>) {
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
                if let Some((row, r)) = self.sheets[0]
                    .rows
                    .loaded()
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, r)| r.source[side].first().is_some_and(|start| *start <= at))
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
                if let Some(location) = saved
                    && let Some(sheet) = self.sheets.iter().position(|s| s.name == location.sheet)
                {
                    self.filter(sheet, location.filter.as_deref());
                    let s = &self.sheets[sheet];
                    let (row, col) = s.locate(location);
                    let moved = self.compare != location.compare
                        || s.rows
                            .get(row)
                            .is_some_and(|r| r.number != location.row || r.side != location.side)
                        || s.columns.get(col).is_some_and(|c| c.index != location.col);
                    self.select(Point { sheet, row, col }, false);
                    self.offset = location.offset;
                    self.reveal = moved;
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
        let first = *rows.start();
        let mut write = |i: usize, row: &Row| {
            if i != first {
                out.write_all(b"\n")?
            }
            for c in cols.clone() {
                if c != *cols.start() {
                    out.write_all(b"\t")?
                }
                let v = self.value(row, c);
                if self.a != self.b && v.contains(['\t', '\n', '\r', '"']) {
                    write!(out, "\"{}\"", v.replace('"', "\"\""))?;
                } else {
                    out.write_all(v.as_bytes())?;
                }
            }
            Ok(())
        };
        self.sheet()
            .rows
            .each(rows, Cut::Whole, &cancel, &mut write)
    }
}

fn between(a: usize, b: usize) -> std::ops::RangeInclusive<usize> {
    a.min(b)..=a.max(b)
}

// Any more are not worth stepping through.
const HITS: usize = 100_000;

// A database is read from disk as it is searched.
fn search_database(
    ctx: &eframe::egui::Context,
    sheets: Arc<[Arc<Sheet>]>,
    query: &str,
    case: bool,
) -> Work<Vec<Point>> {
    let Some(re) = crate::find::pattern(query, case) else {
        return Work::Ready(vec![]);
    };
    Work::thread(ctx, move |cancel| {
        let mut found = vec![];
        for (sheet, s) in sheets.iter().enumerate() {
            let mut visit = |row: usize, r: &Row| {
                for cell in r.cells.iter().filter(|c| re.is_match(&c.value.text)) {
                    let col = s.columns.partition_point(|c| c.index < cell.col);
                    ensure!(found.len() < HITS, "Too many matches");
                    found.push(Point { sheet, row, col });
                }
                Ok(())
            };
            // A table that can't be read says so in place.
            let _ = s.rows.each(0..=usize::MAX, Cut::Text, cancel, &mut visit);
            if found.len() == HITS || cancel() {
                break;
            }
        }
        found
    })
}

fn search(
    ctx: &eframe::egui::Context,
    sheets: Arc<[Arc<Sheet>]>,
    query: &str,
    case: bool,
) -> Work<Vec<Point>> {
    let (mut sheet, mut row, mut index) = (0, 0, 0);
    crate::find::Lookup::scan(ctx, query, case, move |found, re, slice| {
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
                        found.push(Point { sheet, row, col });
                    }
                    index += 1;
                }
                index = 0;
                row += 1;
            }
            row = 0;
            sheet += 1;
        }
        true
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
    );
    assert_eq!(grid.source(), Some((1, 3, 4)));
    assert!(!grid.step_change(false, false));
    assert!(grid.step_change(true, false));
    assert_eq!(grid.source(), Some((1, 1, 3)));
    Ok(())
}

#[test]
fn large_file_shows_the_records_that_fit_but_compares_only_as_a_whole() -> Result<()> {
    let load = |old: Option<&str>, new: &str| {
        let source = |s: &str| Source::bytes(s.as_bytes().to_vec());
        let mut inputs = [old.map(source), Some(source(new))];
        let info = FileInfo::detect("data.csv", &inputs, 0);
        Table::load(&mut inputs, info, 0, &|| false)
    };
    let large = "a,b,c\n".repeat(200_000);
    let table = load(None, &large)?;
    let sheet = &table.sheets[0];
    assert_eq!(sheet.rows.len(), 166_666);
    assert_eq!(sheet.note.as_deref(), Some("First 166,666 rows"));
    assert!(sheet.rows.loaded().iter().all(|r| r.cells.len() == 3));
    assert!(load(Some("a,b,c\n"), &large).is_err());
    Ok(())
}
