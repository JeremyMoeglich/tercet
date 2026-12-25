//! Delimited text. A comparison holds all of its records. A file on its own
//! can be of any size: one pass notes where every few hundred records start,
//! and rows are parsed when they come into view.
use super::{
    Row,
    database::{Cut, value},
    filter::Filter,
    order::{Order, Reading, places},
    read::{Budget, MAX_COLS, SIZE},
};
use crate::{
    pages::{Input, Source, Spool, Store, tail_column},
    work::caught,
};
use anyhow::{Context as _, Result, bail, ensure};
use encoding_rs::{Decoder, Encoding, UTF_8};
use rusqlite::types::ValueRef;
use std::{
    collections::VecDeque,
    io::{self, Cursor, Read, Write},
    num::NonZeroU32,
    ops::RangeInclusive,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Rows are read in blocks of about this size.
const BLOCK: (u64, usize) = (64 << 10, 256);
const CHUNK: u64 = 256 << 10;
/// How much decides about the columns.
const SAMPLE: u64 = 2 << 20;
/// Blocks to keep. A window shows fewer rows than this.
const SHOWN: usize = 128;
/// Rows that are next to each other only on the page.
const SORTED: usize = 32;
/// An order needs all values of its column at once, and a filter the place of
/// every row it leaves.
const COLUMN: usize = 512 << 20;

/// Where a field or record starts, by byte, record and line with UTF-16 column.
#[derive(Clone, Copy, Default)]
pub struct Place {
    offset: u64,
    pub record: usize,
    at: (u32, u32),
}

impl Place {
    fn pass(&mut self, bytes: &[u8]) {
        let lines = bytes.iter().filter(|b| **b == b'\n').count();
        self.offset += bytes.len() as u64;
        self.at.0 += lines as u32;
        self.at.1 = tail_column(self.at.1 as usize, bytes) as u32;
    }
}

/// The parser skips empty lines and can leave the LF of a CRLF for the next
/// record. Neither belongs to it.
fn blank(text: &[u8]) -> usize {
    let blank = text.iter().take_while(|b| matches!(b, b'\r' | b'\n'));
    blank.count()
}

pub struct Field<'a> {
    /// Where it starts, or its record.
    pub place: Place,
    pub col: usize,
    pub text: &'a [u8],
    last: bool,
}

struct Fields<'a> {
    parser: csv_core::Reader,
    rest: &'a [u8],
    /// The text from `place` on.
    passed: &'a [u8],
    place: Place,
    /// Whether to say where each field starts.
    precise: bool,
    col: usize,
    buffer: Vec<u8>,
}

impl<'a> Fields<'a> {
    fn new(text: &'a [u8], separator: u8, place: Place) -> Self {
        Self {
            parser: csv_core::ReaderBuilder::new().delimiter(separator).build(),
            rest: text,
            passed: text,
            place,
            precise: false,
            col: 0,
            buffer: vec![0; 1024],
        }
    }

    fn next(&mut self) -> Option<Field<'_>> {
        use csv_core::ReadFieldResult;
        if self.col == 0 {
            self.rest = &self.rest[blank(self.rest)..];
        }
        if self.col == 0 || self.precise {
            let (before, rest) = (self.passed).split_at(self.passed.len() - self.rest.len());
            self.place.pass(before);
            self.passed = rest;
        }
        let mut written = 0;
        loop {
            let (state, n, m) = (self.parser).read_field(self.rest, &mut self.buffer[written..]);
            self.rest = &self.rest[n..];
            written += m;
            match state {
                ReadFieldResult::InputEmpty => continue,
                ReadFieldResult::OutputFull => self.buffer.resize(self.buffer.len() * 2, 0),
                ReadFieldResult::End => return None,
                ReadFieldResult::Field { record_end } => {
                    let field = Field {
                        place: self.place,
                        col: self.col,
                        text: &self.buffer[..written],
                        last: record_end,
                    };
                    self.col += 1;
                    if record_end {
                        self.col = 0;
                        self.place.record += 1;
                    }
                    return Some(field);
                }
            }
        }
    }

    /// One more cell than allowed shows that there are too many.
    fn row(&mut self, side: usize, cut: Cut) -> Option<Row> {
        let mut row = Row::new(0);
        let mut points = vec![];
        self.precise = true;
        while let Some(field) = self.next() {
            if field.col <= MAX_COLS {
                points.push(field.place.at);
                row.push(field.col, value(ValueRef::Text(field.text), cut));
            }
            if field.last {
                row.number = field.place.record as u32 + 1;
                row.side = side;
                row.source[side] = points.into();
                return Some(row);
            }
        }
        None
    }
}

// Count logical records so quoted line breaks and commas stay in the field.
fn guess(text: &[u8]) -> u8 {
    // Text inside of fields can look regular too. Go by the share of records
    // that agree on a width, as a wrong separator can find more of them.
    let mut best = (0., 0);
    let mut selected = (b',', 0);
    let mut heading = (0, b',');
    for separator in *b",;\t|" {
        let mut widths = Vec::new();
        let mut fields = Fields::new(text, separator, Place::default());
        while let Some(field) = fields.next()
            && widths.len() < 24
        {
            // A comment has no columns.
            if field.last && !(field.col == 0 && field.text.starts_with(b"#")) {
                widths.push(field.col + 1);
            }
        }
        let (count, width) = widths
            .iter()
            .filter(|&&w| w > 1)
            .map(|w| (widths.iter().filter(|v| *v == w).count(), *w))
            .max()
            .unwrap_or_default();
        let score = (count as f32 / widths.len().max(1) as f32, width);
        let first = widths.first().map_or(0, |w| *w);
        if score > best {
            best = score;
            selected = (separator, first);
        }
        if first > heading.0 {
            heading = (first, separator);
        }
    }
    // The first record names the columns. If only another separator splits
    // it, and into more of them, trust that over the rest of the text. A
    // title above the table hardly has as many parts.
    if selected.1 < 2 && heading.0 > best.1 {
        heading.1
    } else {
        selected.0
    }
}

/// What to skip at the start, and the separator.
fn separator(text: &[u8], tab: bool) -> (usize, u8) {
    let head = text.split(|b| matches!(b, b'\r' | b'\n')).next();
    match head.unwrap_or_default() {
        _ if tab => (0, b'\t'),
        [name @ .., separator @ (b',' | b';' | b'\t' | b'|')]
            if name.eq_ignore_ascii_case(b"sep=") =>
        {
            (name.len() + 1, *separator)
        }
        _ => {
            let sample = &text[..text.len().min(BLOCK.0 as usize)];
            (0, guess(sample))
        }
    }
}

/// All records, for comparing them.
pub(super) fn all(
    bytes: &[u8],
    encoding: &'static Encoding,
    tab: bool,
    side: usize,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<Row>> {
    let mut decoder = encoding.new_decoder_with_bom_removal();
    let size = decoder.max_utf8_buffer_length(bytes.len());
    let mut text = String::with_capacity(size.context("Input too large")?);
    let _ = decoder.decode_to_string(bytes, &mut text, true);
    let text = text.as_bytes();
    let (skip, separator) = separator(text, tab);
    let mut place = Place::default();
    place.pass(&text[..skip]);
    let mut fields = Fields::new(&text[skip..], separator, place);
    let mut budget = Budget::default();
    let mut rows = vec![];
    while let Some(row) = fields.row(side, Cut::Whole) {
        ensure!(!cancel(), "Cancelled");
        narrow(&row)?;
        for cell in &row.cells {
            budget.add(cell.value.text.len())?;
        }
        rows.push(row);
    }
    Ok(rows)
}

fn narrow(row: &Row) -> Result<()> {
    let line = row.line();
    ensure!(
        row.cells.len() <= MAX_COLS,
        "More than {MAX_COLS} columns in line {line}"
    );
    Ok(())
}

/// Where the blocks of a file start.
#[derive(Default)]
struct Index {
    blocks: Vec<Place>,
    /// Known once everything has been read, or as much of it as possible.
    end: Option<Place>,
    /// A field goes on after its closing quote, so its value isn't in the file.
    joined: bool,
    error: Option<String>,
}

impl Index {
    fn block(&self, i: usize) -> Option<(Place, Place)> {
        let next = self.blocks.get(i + 1).copied();
        Some((*self.blocks.get(i)?, next.or(self.end)?))
    }

    /// The end of the last whole block.
    fn known(&self) -> Place {
        self.end.or(self.blocks.last().copied()).unwrap_or_default()
    }
}

struct File {
    store: Store,
    separator: u8,
    index: Mutex<Index>,
}

/// What the next byte belongs to.
#[derive(Default)]
enum Inside {
    /// The start of a field, where a quote counts.
    #[default]
    Edge,
    Text,
    Quotes,
    /// This quote ends the quoted text, unless another one follows.
    Quote,
}

/// Finds where records end like `csv_core`, but without looking at each byte.
#[derive(Default)]
struct Ends {
    inside: Inside,
    /// A field goes on after its closing quote.
    joined: bool,
}

impl Ends {
    /// How far the current record goes, unless that is past this text.
    fn next(&mut self, text: &[u8], separator: u8) -> Option<usize> {
        let mut at = 0;
        while let Some(&byte) = text.get(at) {
            let rest = &text[at..];
            match self.inside {
                Inside::Quotes => {
                    at += memchr::memchr(b'"', rest)? + 1;
                    self.inside = Inside::Quote;
                }
                Inside::Edge | Inside::Quote if byte == b'"' => {
                    at += 1;
                    self.inside = Inside::Quotes;
                }
                _ => {
                    self.joined |= matches!(self.inside, Inside::Quote)
                        && ![separator, b'\r', b'\n'].contains(&byte);
                    let edge = |i: usize| i > 0 && rest[i - 1] == separator;
                    let Some(i) = memchr::memchr3(b'\n', b'\r', b'"', rest) else {
                        let edge = edge(rest.len());
                        self.inside = if edge { Inside::Edge } else { Inside::Text };
                        return None;
                    };
                    at += i + 1;
                    self.inside = match rest[i] {
                        b'"' if edge(i) => Inside::Quotes,
                        b'"' => Inside::Text,
                        _ => Inside::Edge,
                    };
                    if rest[i] != b'"' {
                        return Some(at);
                    }
                }
            }
        }
        None
    }
}

struct Indexer {
    input: Box<dyn Read + Send>,
    /// Anything but a UTF-8 file is decoded only once.
    output: Option<(Decoder, Spool)>,
    ends: Ends,
    /// Read but not looked at.
    chunk: Option<(Vec<u8>, bool)>,
    here: Place,
    /// The last block.
    block: Option<Place>,
    /// The start of the record that goes on here.
    record: Option<Place>,
}

impl Indexer {
    fn read(&mut self) -> Result<(Vec<u8>, bool)> {
        let mut raw = vec![];
        let read = self.input.by_ref().take(CHUNK).read_to_end(&mut raw);
        let end = raw.is_empty();
        if end {
            // After anything that was read, the error comes again.
            read?;
        }
        let Some((decoder, output)) = &mut self.output else {
            return Ok((raw, end));
        };
        let size = decoder.max_utf8_buffer_length(raw.len());
        let mut text = String::with_capacity(size.context("Input too large")?);
        let _ = decoder.decode_to_string(&raw, &mut text, end);
        output.write_all(text.as_bytes())?;
        Ok((text.into(), end))
    }

    /// Go on by one chunk. Returns whether that was the last one.
    fn step(&mut self, file: &File) -> Result<bool> {
        let (chunk, end) = self.chunk.take().map_or_else(|| self.read(), Ok)?;
        // How far `here` is, where the last record starts and how far that goes.
        let (mut passed, mut start, mut at) = (0, 0, 0);
        let mut open = self.record.is_some();
        loop {
            if !open {
                at += blank(&chunk[at..]);
                start = at;
                if at == chunk.len() {
                    break;
                }
                open = true;
                let offset = self.here.offset + (at - passed) as u64;
                if self.block.is_none_or(|last| {
                    offset - last.offset >= BLOCK.0 || self.here.record - last.record >= BLOCK.1
                }) {
                    self.here.pass(&chunk[passed..at]);
                    passed = at;
                    self.block = Some(self.here);
                    let mut index = file.index.lock().unwrap();
                    index.blocks.push(self.here);
                    index.joined |= self.ends.joined;
                }
            }
            let Some(n) = self.ends.next(&chunk[at..], file.separator) else {
                break;
            };
            at += n;
            open = false;
            self.record = None;
            self.here.record += 1;
        }
        if open && self.record.is_none() {
            self.here.pass(&chunk[passed..start]);
            passed = start;
            self.record = Some(self.here);
        }
        self.here.pass(&chunk[passed..]);
        let mut index = file.index.lock().unwrap();
        index.joined |= self.ends.joined;
        if let Some(start) = self.record {
            // A quote that is never closed takes in all that follows.
            ensure!(
                self.here.offset - start.offset <= SIZE,
                "The record in line {} exceeds 32 MiB",
                start.at.0 + 1
            );
        }
        if end {
            self.here.record += usize::from(self.record.take().is_some());
            index.end = Some(self.here);
        }
        Ok(end)
    }

    fn stop(&self, file: &File, error: anyhow::Error) {
        let mut index = file.index.lock().unwrap();
        index.end = Some(self.record.unwrap_or(self.here));
        index.error = Some(format!("{error:#}"));
    }
}

type Page = (usize, Vec<Arc<Row>>);

pub struct Records {
    file: Arc<File>,
    side: usize,
    /// The start and end of the records to show, unless those are all.
    chosen: Option<Vec<(Place, u64)>>,
    shown: Mutex<VecDeque<Page>>,
}

impl Records {
    pub fn open(
        source: Source,
        encoding: &'static Encoding,
        tab: bool,
        side: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let mut here = Place::default();
        let (input, store, output): (Box<dyn Read + Send>, _, _) = match source.input {
            Input::File(file, _) if encoding == UTF_8 => {
                if source.prefix.starts_with(b"\xef\xbb\xbf") {
                    here.offset = 3;
                }
                let store = file.try_clone()?.into();
                (Box::new(Input::File(file, here.offset)), store, None)
            }
            input => {
                let output = match input {
                    // What came from memory stays there.
                    Input::Empty => Spool::holding(u64::MAX),
                    _ => Spool::default(),
                };
                let store = output.reader();
                let decoder = encoding.new_decoder_with_bom_removal();
                let input = Cursor::new(source.prefix).chain(input);
                (Box::new(input), store, Some((decoder, output)))
            }
        };
        let mut indexer = Indexer {
            input,
            output,
            ends: Ends::default(),
            chunk: None,
            here,
            block: None,
            record: None,
        };
        let (mut chunk, end) = indexer.read()?;
        let (skip, separator) = separator(&chunk, tab);
        indexer.here.pass(&chunk[..skip]);
        chunk.drain(..skip);
        indexer.chunk = Some((chunk, end));
        let file = Arc::new(File {
            store,
            separator,
            index: Default::default(),
        });
        let mut done = false;
        let enough = || {
            let index = file.index.lock().unwrap();
            // Any number of empty lines can come before the first block.
            index.block(0).is_some() && index.known().offset >= SAMPLE
        };
        while !done && !enough() {
            ensure!(!cancel(), "Cancelled");
            done = match indexer.step(&file) {
                // The rows before it can still be shown.
                Err(error) if error.is::<io::Error>() => {
                    indexer.stop(&file, error);
                    true
                }
                done => done?,
            };
        }
        if !done {
            let file = Arc::downgrade(&file);
            std::thread::spawn(move || {
                while let Some(file) = file.upgrade() {
                    match caught(|| indexer.step(&file)).flatten() {
                        Ok(false) => (),
                        Ok(true) => break,
                        Err(error) => {
                            indexer.stop(&file, error);
                            break;
                        }
                    }
                }
            });
        }
        Ok(Self::new(file, side, None))
    }

    fn new(file: Arc<File>, side: usize, chosen: Option<Vec<(Place, u64)>>) -> Self {
        Self {
            file,
            side,
            chosen,
            shown: Default::default(),
        }
    }

    /// The first rows, which decide about the columns.
    pub fn sample(&self) -> Result<Vec<Arc<Row>>> {
        let mut rows = vec![];
        for i in 0.. {
            let block = self.file.index.lock().unwrap().block(i);
            let Some((from, to)) = block.filter(|(from, _)| i == 0 || from.offset < SAMPLE) else {
                break;
            };
            rows.extend(self.read(from, to.offset, Cut::Preview)?);
        }
        rows.iter().try_for_each(|row| narrow(row))?;
        Ok(rows)
    }

    fn read(&self, from: Place, to: u64, cut: Cut) -> Result<Vec<Arc<Row>>> {
        let mut text = vec![0; (to - from.offset) as usize];
        self.file.store.read(&mut text, from.offset)?;
        let mut fields = Fields::new(&text, self.file.separator, from);
        let rows = std::iter::from_fn(|| fields.row(self.side, cut));
        Ok(rows.map(Arc::new).collect())
    }

    /// Rows around this one, and which is the first of them.
    fn page(&self, row: usize, cut: Cut) -> Result<Option<Page>> {
        let Some(chosen) = &self.chosen else {
            let block = {
                let index = self.file.index.lock().unwrap();
                let i = index.blocks.partition_point(|b| b.record <= row);
                i.checked_sub(1).and_then(|i| index.block(i))
            };
            let Some((from, to)) = block.filter(|(_, to)| row < to.record) else {
                return Ok(None);
            };
            return Ok(Some((from.record, self.read(from, to.offset, cut)?)));
        };
        let first = row / SORTED * SORTED;
        let mut rows = vec![];
        for &(from, to) in chosen.iter().skip(first).take(SORTED) {
            rows.extend(self.read(from, to, cut)?);
        }
        Ok((row < chosen.len()).then_some((first, rows)))
    }

    /// Parsing a block takes less than drawing its rows.
    pub fn get(&self, row: usize) -> Option<Arc<Row>> {
        let get = |(first, rows): &Page| rows.get(row.checked_sub(*first)?).cloned();
        let mut shown = self.shown.lock().unwrap();
        if let Some(row) = shown.iter().find_map(get) {
            return Some(row);
        }
        // A file can be cut short before it is read again.
        let page = self.page(row, Cut::Preview).ok()??;
        let row = get(&page);
        shown.push_back(page);
        if shown.len() > SHOWN {
            shown.pop_front();
        }
        row
    }

    pub fn each(
        &self,
        range: RangeInclusive<usize>,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(usize, &Row) -> Result<()>,
    ) -> Result<()> {
        let mut row = *range.start();
        while row <= *range.end()
            && let Some((first, rows)) = self.page(row, Cut::Whole)?
        {
            ensure!(!cancel(), "Cancelled");
            ensure!(first + rows.len() > row, "The file has changed");
            let rows = (first..).zip(&rows);
            for (i, r) in rows.filter(|(i, _)| range.contains(i)) {
                visit(i, r)?;
                row = i + 1;
            }
        }
        Ok(())
    }

    /// Visit the cells of all records in the order of the file, or only those
    /// near a match. Waits for what is still being read.
    pub fn cells(
        &self,
        near: Option<&regex::Regex>,
        cancel: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(Field) -> Result<()>,
    ) -> Result<()> {
        let mut text = vec![];
        for i in 0.. {
            self.wait(cancel, |index| index.block(i).is_some());
            ensure!(!cancel(), "Cancelled");
            let index = self.file.index.lock().unwrap();
            let Some((from, to)) = index.block(i) else {
                break;
            };
            let near = near.filter(|_| !index.joined);
            drop(index);
            text.resize((to.offset - from.offset) as usize, 0);
            self.file.store.read(&mut text, from.offset)?;
            if near.is_some_and(|re| !re.is_match(&String::from_utf8_lossy(&text))) {
                continue;
            }
            let mut fields = Fields::new(&text, self.file.separator, from);
            while let Some(field) = fields.next() {
                visit(field)?;
            }
        }
        if let Some(error) = self.error() {
            bail!(error);
        }
        Ok(())
    }

    /// Returns once this much has been read, or everything.
    fn wait(&self, stop: &dyn Fn() -> bool, enough: impl Fn(&Index) -> bool) {
        let waits = || {
            let index = self.file.index.lock().unwrap();
            index.end.is_none() && !enough(&index)
        };
        while waits() && !stop() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn wait_for(&self, row: usize, stop: &dyn Fn() -> bool) {
        self.wait(stop, |index| index.known().record > row);
    }

    pub fn len(&self) -> usize {
        match &self.chosen {
            Some(chosen) => chosen.len(),
            None => self.file.index.lock().unwrap().known().record,
        }
    }

    /// Whether this row is there, or won't be.
    pub fn reaches(&self, row: usize) -> bool {
        self.complete() || self.len() > row
    }

    pub fn complete(&self) -> bool {
        self.file.index.lock().unwrap().end.is_some()
    }

    /// Why the rest of the file is missing.
    pub fn error(&self) -> Option<String> {
        self.file.index.lock().unwrap().error.clone()
    }

    /// The row of each record that is shown, unless those are the same.
    pub fn places(&self) -> Option<Vec<Option<NonZeroU32>>> {
        let chosen = self.chosen.as_ref()?;
        let mut rows = vec![None; self.file.index.lock().unwrap().known().record];
        for (next, (place, _)) in (1..).zip(chosen) {
            rows[place.record] = NonZeroU32::new(next);
        }
        Some(rows)
    }

    /// The row of a record, if it is shown.
    pub fn row_of(&self, record: usize) -> Option<usize> {
        match &self.chosen {
            Some(chosen) => chosen.iter().position(|(place, _)| place.record == record),
            None => (record < self.len()).then_some(record),
        }
    }

    /// The row and field at a line and column, once they have been read.
    pub fn at(&self, at: (u32, u32), stop: &dyn Fn() -> bool) -> Option<(usize, usize)> {
        self.wait(stop, |index| index.known().at > at);
        let index = self.file.index.lock().unwrap();
        let i = index
            .blocks
            .partition_point(|b| b.at <= at)
            .checked_sub(1)?;
        let (from, to) = index.block(i)?;
        drop(index);
        let rows = self.read(from, to.offset, Cut::Preview).ok()?;
        let points = |i: usize| &rows[i].source[self.side];
        let row = rows.partition_point(|r| r.source[self.side][0] <= at);
        let row = row.checked_sub(1)?;
        let col = points(row).partition_point(|p| *p <= at) - 1;
        Some((self.row_of(from.record + row)?, col))
    }

    /// The records that pass, in this order, below those that stay on top.
    pub fn arrange(
        &self,
        mut filter: Option<Filter>,
        order: Option<Order>,
        top: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let (mut chosen, mut texts) = (Vec::<(Place, u64)>::new(), Vec::<Box<str>>::new());
        let (mut size, mut text) = (0, Box::<str>::default());
        self.cells(None, cancel, &mut |field| {
            let Place { offset, record, .. } = field.place;
            if field.col == 0 {
                text = Box::default();
                let last = chosen.last_mut();
                if let Some((_, end)) = last.filter(|(last, _)| last.record + 1 == record) {
                    *end = offset;
                }
            }
            if order.is_some_and(|order| usize::from(order.col) == field.col) {
                text = String::from_utf8_lossy(field.text).into();
            }
            if let Some(filter) = filter.as_mut().filter(|_| record >= top) {
                if field.col < MAX_COLS {
                    filter.set(field.col as u16, &String::from_utf8_lossy(field.text));
                }
                if field.last && !filter.passes()? {
                    return Ok(());
                }
            }
            if field.last {
                size += 64 + text.len();
                ensure!(size <= COLUMN, "Too large to sort or filter");
                chosen.push((field.place, 0));
                texts.push(std::mem::take(&mut text));
            }
            Ok(())
        })?;
        let end = self.file.index.lock().unwrap().known();
        if let Some((_, last)) = chosen.last_mut().filter(|(_, end)| *end == 0) {
            *last = end.offset;
        }
        if let Some(order) = order {
            let top = top.min(chosen.len());
            let reading = Reading::of(&texts[top..]);
            let keys = texts[top..].iter().map(|text| reading.key(text)).collect();
            let below = places(keys, order.descending).into_iter();
            let below: Vec<_> = below.map(|i| chosen[top + i as usize]).collect();
            chosen.truncate(top);
            chosen.extend(below);
        }
        Ok(Self::new(self.file.clone(), self.side, Some(chosen)))
    }
}

#[test]
fn records_are_found_wherever_the_parser_ends_them() -> Result<()> {
    // Every short text of what makes a difference, in chunks of any size.
    let alphabet = b"a,\"\r\n";
    for n in 0..alphabet.len().pow(6) {
        let digits = std::iter::successors(Some(n), |n| Some(n / alphabet.len()));
        let text: Vec<u8> = digits
            .take(6)
            .map(|n| alphabet[n % alphabet.len()])
            .collect();
        let mut fields = Fields::new(&text, b',', Place::default());
        let mut starts = vec![];
        while let Some(field) = fields.next() {
            if field.col == 0 {
                starts.push(field.place.offset as usize);
            }
        }
        for size in 1..=text.len() {
            let (mut ends, mut found, mut open) = (Ends::default(), vec![], false);
            for (i, chunk) in text.chunks(size).enumerate() {
                let mut at = 0;
                while at < chunk.len() {
                    if !open {
                        at += blank(&chunk[at..]);
                        if at == chunk.len() {
                            break;
                        }
                        found.push(i * size + at);
                    }
                    let n = ends.next(&chunk[at..], b',');
                    open = n.is_none();
                    at += n.unwrap_or(chunk.len());
                }
            }
            assert_eq!(
                found,
                starts,
                "{:?} by {size}",
                String::from_utf8_lossy(&text)
            );
        }
    }
    Ok(())
}

#[test]
fn a_large_file_is_read_to_its_end() -> Result<()> {
    use crate::{document::Jump, format::FileInfo, table::Table};
    let dir = tempfile::tempdir()?;
    let load = |above: &str| -> Result<Table> {
        let rows = (1..=300_000).map(|i| format!("{i},\"n\n{i}\",\0\n"));
        let text = format!("# note\nid,name,rest\n{above}{}", rows.collect::<String>());
        std::fs::write(dir.path().join("a.csv"), text)?;
        let mut inputs = [None, Some(Source::disk(dir.path(), "a.csv")?)];
        let info = FileInfo::detect("a.csv", &inputs, 0);
        Table::load(&mut inputs, info, 0, &|| false)
    };
    let id = |table: &Table| table.current().unwrap().label(0).unwrap().to_owned();
    let stale = || Some(Arc::new(|| false) as crate::table::Stop);
    let mut table = load("")?;
    assert_eq!(
        (table.sheets[0].pinned.clone(), table.sheets[0].usual),
        (1..2, Some(3))
    );
    let (side, line, column) = (1, 600_001, 1);
    table.restore(Some(Jump::Line { side, line, column }), None, stale());
    assert_eq!((id(&table).as_str(), table.selection.col), ("300000", 1));
    let place = table.take_location().unwrap();
    // Another row above doesn't lose the place, nor does an order.
    for descending in [None, Some(false), Some(true)] {
        let mut table = load("new,row,\n")?;
        table.restore(None, Some(&place), stale());
        assert_eq!(
            (id(&table).as_str(), table.selection.row),
            ("300000", 300_002)
        );
        let Some(descending) = descending else {
            continue;
        };
        let order = Order { col: 0, descending };
        let mut place = table.take_location().unwrap();
        place.order = Some((
            super::Spot {
                col: 0,
                field: Some("id".into()),
            },
            descending,
        ));
        table.restore(None, Some(&place), stale());
        assert!(table.sheets[0].order == Some(order));
        let row = if descending { 2 } else { 300_001 };
        assert_eq!((id(&table).as_str(), table.selection.row), ("300000", row));
    }
    // What was in view is there too, far from the selected row.
    let mut table = load("")?;
    let mut place = table.take_location().unwrap();
    place.offset.1 = 290_000. * f64::from(super::view::LINE);
    table.restore(None, Some(&place), stale());
    assert!(table.sheets[0].rows.len() > 290_100);
    Ok(())
}

#[test]
fn a_heading_follows_comments_and_is_no_data() -> Result<()> {
    for (text, usual, pinned) in [
        ("a,b\n1,2\n", 2, 0..1),
        ("# from, who\n#\na,b,c\n1,2,3\n4,5,6\n", 3, 2..3),
        ("# from\nTokyo,35.6\nDelhi,28.6\n", 2, 1..1),
        ("city,2019,2020\nTokyo,1,2\n", 3, 0..1),
        ("#,name\n1,a\n", 2, 0..1),
        ("#fff,1.5\n#000,2\n", 2, 0..0),
        // One name is missing.
        ("a,b\n1,2,3\n4,5,6\n", 3, 0..1),
    ] {
        let rows = all(text.as_bytes(), UTF_8, false, 1, &|| false)?;
        let rows: Vec<_> = rows.into_iter().map(Arc::new).collect();
        assert_eq!(super::shape(&rows), (Some(usual), pinned), "{text}");
    }
    Ok(())
}

#[test]
fn separator_is_the_one_of_the_records_and_not_of_their_text() {
    let lines = "line &amp; more\n".repeat(12);
    let rows = |heading: &str, row: &str| format!("{heading}\n{}", row.repeat(8));
    for (text, separator) in [
        (rows("a|b|c", &format!("1|\"{lines}\"|2\n")), b'|'),
        // Line breaks without quotes leave only the heading intact.
        (rows("a|b|c|d", &format!("1|{lines}|2|3\n")), b'|'),
        (rows("Sales, 2024", "May;5\n"), b';'),
        (rows("id;vector", "1;0.1,0.2,0.3\n"), b';'),
        (rows("id;price", "1;2,50\n"), b';'),
        ("a single column\n".into(), b','),
    ] {
        let found = guess(text.as_bytes());
        assert_eq!(char::from(found), char::from(separator), "{text}");
    }
}
