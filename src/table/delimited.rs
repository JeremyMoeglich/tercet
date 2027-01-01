//! Delimited text of any size. One pass notes where every few hundred records
//! start, and rows are parsed when they come into view. Another one follows to
//! see what all of the columns take.
use super::{
    Row,
    chosen::{Chooser, Chosen},
    database::{Cut, value},
    filter::Filter,
    order::{Key, Order, Reading},
    survey::{Counts, Survey, heading},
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
    ops::{Range, RangeInclusive},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};

/// Rows are read in blocks of about this size.
const BLOCK: (u64, usize) = (64 << 10, 256);
const CHUNK: u64 = 256 << 10;
/// The longest record that is still taken for one.
const RECORD: u64 = 32 << 20;
/// How much is read before anything is shown.
const SAMPLE: u64 = if cfg!(test) { 128 << 10 } else { 2 << 20 };
/// Blocks to keep, and cells in them. A window shows fewer rows than this.
const SHOWN: usize = 128;
const CELLS: usize = 8_000_000;
/// Rows that are next to each other only on the page.
const SORTED: usize = 32;
/// Matches to look up at a time in rows with another order.
const PLACES: usize = 16_000_000;
/// How often to tell about more of the file.
const NEWS: Duration = Duration::from_millis(100);
/// Blocks for each thread at a time.
const SHARE: usize = 16;
const TURN: Duration = Duration::from_millis(2);

/// Where a field or record starts, by byte, record and line with UTF-16 column.
#[derive(Clone, Copy, Default)]
pub struct Place {
    pub offset: u64,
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
    pub last: bool,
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

    fn row(&mut self, side: usize, cut: Cut) -> Option<Row> {
        let mut row = Row::new(0);
        let mut points = vec![];
        self.precise = true;
        while let Some(field) = self.next() {
            points.push(field.place.at);
            row.push(field.col, value(ValueRef::Text(field.text), cut));
            if field.last {
                row.number = field.place.record as u32 + 1;
                row.side = side;
                row.source = points.into();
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

    /// The block that a byte is in.
    fn around(&self, offset: u64) -> Option<(Place, Place)> {
        let i = self.blocks.partition_point(|b| b.offset <= offset);
        self.block(i.checked_sub(1)?)
    }

    /// The end of the last whole block.
    fn known(&self) -> Place {
        self.end.or(self.blocks.last().copied()).unwrap_or_default()
    }
}

struct File {
    store: Store,
    /// It was encrypted.
    secret: bool,
    separator: u8,
    index: Mutex<Index>,
    /// The rows of the heading, by what the first records look like.
    heading: OnceLock<Range<usize>>,
    /// What is known about the columns so far.
    survey: Mutex<Arc<Survey>>,
}

/// Goes through the records as soon as it is known where they are. Parsing all
/// of them takes much longer than finding them, so that is shared.
fn survey(file: &Weak<File>) -> Option<()> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2).min(4));
    let mut survey = Survey::default();
    let mut told = Instant::now();
    let mut i = 0;
    loop {
        let here = file.upgrade()?;
        let (blocks, end) = {
            let index = here.index.lock().unwrap();
            let blocks = (i..i + threads * SHARE).map_while(|i| index.block(i));
            (blocks.collect::<Vec<_>>(), index.end.is_some())
        };
        let Some((_, to)) = blocks.last() else {
            if end {
                survey.complete = true;
                *here.survey.lock().unwrap() = survey.into();
                return None;
            }
            drop(here);
            std::thread::sleep(TURN);
            continue;
        };
        let parts: Vec<_> = std::thread::scope(|scope| {
            let parts = blocks.chunks(SHARE).map(|blocks| {
                let (here, after) = (&here, survey.after());
                scope.spawn(move || caught(|| here.survey(blocks, after)).flatten())
            });
            let parts: Vec<_> = parts.collect();
            let parts = parts.into_iter();
            parts.map(|part| part.join().unwrap()).collect()
        });
        for part in parts {
            match part {
                Ok(part) => survey.merge(part),
                Err(error) => {
                    // A file can be cut short before it is read again.
                    let mut index = here.index.lock().unwrap();
                    index.error.get_or_insert(format!("{error:#}"));
                    survey.complete = true;
                    *here.survey.lock().unwrap() = survey.into();
                    return None;
                }
            }
        }
        let first = blocks[0].0.offset < SAMPLE && to.offset >= SAMPLE;
        if first || told.elapsed() > NEWS {
            *here.survey.lock().unwrap() = Arc::new(survey.clone());
            told = Instant::now();
        }
        i += blocks.len();
    }
}

impl File {
    fn survey(&self, blocks: &[(Place, Place)], mut survey: Survey) -> Result<Survey> {
        let heading = self.heading.get().cloned().unwrap_or_default();
        let mut text = vec![];
        for (from, to) in blocks {
            text.resize((to.offset - from.offset) as usize, 0);
            self.store.read(&mut text, from.offset)?;
            let mut fields = Fields::new(&text, self.separator, *from);
            while let Some(field) = fields.next() {
                survey.add(&heading, &field);
            }
        }
        Ok(survey)
    }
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
        ensure!(
            self.here.at.0 < u32::MAX - CHUNK as u32 && self.here.record < u32::MAX as usize,
            "More than 4 billion lines"
        );
        let mut index = file.index.lock().unwrap();
        index.joined |= self.ends.joined;
        if let Some(start) = self.record {
            // A quote that is never closed takes in all that follows.
            ensure!(
                self.here.offset - start.offset <= RECORD,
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

pub type Page = (usize, Vec<Arc<Row>>);

pub struct Records {
    file: Arc<File>,
    side: usize,
    /// The records to show, unless those are all.
    chosen: Option<Chosen>,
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
        let (output, secret) = (source.spool(), source.secret);
        let (input, store, output): (Box<dyn Read + Send>, _, _) = match source.input {
            Input::File(file, _) if encoding == UTF_8 => {
                if source.prefix.starts_with(b"\xef\xbb\xbf") {
                    here.offset = 3;
                }
                let store = file.try_clone()?.into();
                (Box::new(Input::File(file, here.offset)), store, None)
            }
            input => {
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
            secret,
            index: Default::default(),
            heading: OnceLock::new(),
            survey: Default::default(),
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
        let records = Self::new(file, side, None);
        let rows = records.sample()?;
        let mut counts = Counts::default();
        rows.iter()
            .for_each(|row| counts.add(row.cells.len(), row.hashed()));
        let heading = heading(counts.usual(), |i| rows.get(i).cloned());
        let _ = records.file.heading.set(heading);
        let file = Arc::downgrade(&records.file);
        std::thread::spawn(move || survey(&file));
        records.surveyed(cancel, |survey| survey.records >= rows.len())?;
        Ok(records)
    }

    fn new(file: Arc<File>, side: usize, chosen: Option<Chosen>) -> Self {
        Self {
            file,
            side,
            chosen,
            shown: Default::default(),
        }
    }

    /// The first rows, which decide what is a heading.
    fn sample(&self) -> Result<Vec<Arc<Row>>> {
        let mut rows = vec![];
        for i in 0.. {
            let block = self.file.index.lock().unwrap().block(i);
            let Some((from, to)) = block.filter(|(from, _)| i == 0 || from.offset < SAMPLE) else {
                break;
            };
            rows.extend(self.read(from, to.offset, Cut::Preview)?);
        }
        Ok(rows)
    }

    /// The rows that name the columns.
    pub fn heading(&self) -> Range<usize> {
        self.file.heading.get().cloned().unwrap_or_default()
    }

    /// What is known about the columns so far.
    pub fn survey(&self) -> Arc<Survey> {
        self.file.survey.lock().unwrap().clone()
    }

    /// Waits until enough is known, or everything.
    pub fn surveyed(
        &self,
        cancel: &dyn Fn() -> bool,
        enough: impl Fn(&Survey) -> bool,
    ) -> Result<Arc<Survey>> {
        loop {
            let survey = self.survey();
            if survey.complete || enough(&survey) {
                return Ok(survey);
            }
            ensure!(!cancel(), "Cancelled");
            std::thread::sleep(TURN);
        }
    }

    fn read(&self, from: Place, to: u64, cut: Cut) -> Result<Vec<Arc<Row>>> {
        let mut text = vec![0; (to - from.offset) as usize];
        self.file.store.read(&mut text, from.offset)?;
        let mut fields = Fields::new(&text, self.file.separator, from);
        let rows = std::iter::from_fn(|| fields.row(self.side, cut));
        Ok(rows.map(Arc::new).collect())
    }

    /// Rows around this one, and which is the first of them.
    pub fn page(&self, row: usize, cut: Cut) -> Result<Option<Page>> {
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
        let mut single = Single::new(self, cut);
        let rows = chosen.get(first..first + SORTED)?.into_iter();
        let rows = rows.map(|offset| Ok(single.row(offset)?.into()));
        let rows = rows.collect::<Result<_>>()?;
        Ok((row < chosen.len).then_some((first, rows)))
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
        let cells = |(_, rows): &Page| rows.iter().map(|r| r.cells.len()).sum::<usize>();
        let mut held: usize = shown.iter().map(cells).sum();
        while shown.len() > SHOWN || held > CELLS && shown.len() > 1 {
            held -= shown.pop_front().as_ref().map_or(0, cells);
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
        while row <= *range.end() {
            // There can be more to come.
            self.wait_for(row, cancel);
            let Some((first, rows)) = self.page(row, Cut::Whole)? else {
                break;
            };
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
            std::thread::sleep(TURN);
        }
    }

    pub fn wait_for(&self, row: usize, stop: &dyn Fn() -> bool) {
        self.wait(stop, |index| index.known().record > row);
    }

    pub fn len(&self) -> usize {
        match &self.chosen {
            Some(chosen) => chosen.len,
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

    /// Tell the row and column of each match among the rows on show.
    pub fn find(
        &self,
        re: &regex::Regex,
        near: Option<&regex::Regex>,
        cancel: &dyn Fn() -> bool,
        found: &mut dyn FnMut(usize, usize),
    ) -> Result<()> {
        // Other rows are only known by where their records start.
        let mut places = vec![];
        self.cells(near, cancel, &mut |field| {
            if !re.is_match(&String::from_utf8_lossy(field.text)) {
                return Ok(());
            }
            let Some(chosen) = &self.chosen else {
                found(field.place.record, field.col);
                return Ok(());
            };
            places.push((field.place.offset, field.col as u32));
            if places.len() == PLACES {
                chosen.find(&places, cancel, found)?;
                places.clear();
            }
            Ok(())
        })?;
        let chosen = self.chosen.as_ref();
        chosen.map_or(Ok(()), |chosen| chosen.find(&places, cancel, found))
    }

    /// The records that have this in a column.
    pub fn named(&self, col: u32, name: &str, cancel: &dyn Fn() -> bool) -> Vec<usize> {
        let mut found = vec![];
        let _ = self.cells(None, cancel, &mut |field| {
            if field.col == col as usize && field.text == name.as_bytes() {
                found.push(field.place.record);
            }
            Ok(())
        });
        found
    }

    /// The row of a record, if it is shown.
    pub fn row_of(&self, record: usize) -> Option<usize> {
        let Some(chosen) = &self.chosen else {
            return (record < self.len()).then_some(record);
        };
        let block = {
            let index = self.file.index.lock().unwrap();
            let i = index.blocks.partition_point(|b| b.record <= record);
            index.block(i.checked_sub(1)?)
        };
        let (from, to) = block.filter(|(_, to)| record < to.record)?;
        let mut text = vec![0; (to.offset - from.offset) as usize];
        self.file.store.read(&mut text, from.offset).ok()?;
        let mut place = from;
        place.skip(&text, self.file.separator, |at| at.record == record);
        chosen.position(place.offset).ok()?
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
        let points = |i: usize| &rows[i].source;
        let row = rows.partition_point(|r| r.source[0] <= at);
        let row = row.checked_sub(1)?;
        let col = points(row).partition_point(|p| *p <= at) - 1;
        Some((self.row_of(from.record + row)?, col))
    }

    /// The records that pass, in this order, below those that stay on top.
    pub fn arrange(
        &self,
        mut filter: Option<Filter>,
        order: Option<(Order, Reading)>,
        top: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let descending = order.as_ref().map(|(order, _)| order.descending);
        let mut chooser = Chooser::new(descending, self.file.secret);
        let mut key = Key::Empty;
        self.cells(None, cancel, &mut |field| {
            let below = field.place.record >= top;
            if let Some((order, reading)) = &order
                && order.col as usize == field.col
            {
                key = reading.key(&String::from_utf8_lossy(field.text));
            }
            if let Some(filter) = filter.as_mut().filter(|_| below) {
                filter.set(field.col as u32, field.text);
                if field.last && !filter.passes()? {
                    key = Key::Empty;
                    return Ok(());
                }
            }
            if field.last {
                let key = std::mem::replace(&mut key, Key::Empty);
                chooser.push(field.place.offset, below.then_some(&key))?;
            }
            Ok(())
        })?;
        let chosen = chooser.finish(cancel)?;
        Ok(Self::new(self.file.clone(), self.side, Some(chosen)))
    }
}

impl Place {
    /// Go on to the first record that this is true for, from the start of one.
    fn skip(&mut self, text: &[u8], separator: u8, found: impl Fn(&Self) -> bool) {
        let (mut at, mut ends) = (0, Ends::default());
        while !found(self) {
            let Some(n) = ends.next(&text[at..], separator) else {
                break;
            };
            let end = at + n + blank(&text[at + n..]);
            self.pass(&text[at..end]);
            self.record += 1;
            at = end;
        }
    }
}

/// Reads records by where they start. Those next to each other can be in the
/// same block.
struct Single<'a> {
    records: &'a Records,
    cut: Cut,
    block: (Place, Place),
    text: Vec<u8>,
    /// The last one.
    last: Place,
}

impl<'a> Single<'a> {
    fn new(records: &'a Records, cut: Cut) -> Self {
        Self {
            records,
            cut,
            block: Default::default(),
            text: vec![],
            last: Place::default(),
        }
    }

    fn row(&mut self, offset: u64) -> Result<Row> {
        let file = &self.records.file;
        let (from, to) = self.block;
        if !(from.offset..to.offset).contains(&offset) {
            let block = file.index.lock().unwrap().around(offset);
            let (from, to) = block.context("The file has changed")?;
            self.text.resize((to.offset - from.offset) as usize, 0);
            file.store.read(&mut self.text, from.offset)?;
            (self.block, self.last) = ((from, to), from);
        }
        if offset < self.last.offset {
            self.last = self.block.0;
        }
        let rest = |at: Place| (at.offset - self.block.0.offset) as usize;
        let text = &self.text[rest(self.last)..];
        (self.last).skip(text, file.separator, |at| at.offset >= offset);
        let text = &self.text[rest(self.last)..];
        let row = Fields::new(text, file.separator, self.last).row(self.records.side, self.cut);
        row.context("The file has changed")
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
        let rows = (1..=30_000).map(|i| format!("{i},\"n\n{i}\",\0\n"));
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
    let (side, line, column) = (1, 60_001, 1);
    table.restore(Some(Jump::Line { side, line, column }), None, stale());
    assert_eq!((id(&table).as_str(), table.selection.col), ("30000", 1));
    let place = table.take_location().unwrap();
    // Another row above doesn't lose the place, nor does an order.
    for descending in [None, Some(false), Some(true)] {
        let mut table = load("new,row,\n")?;
        table.restore(None, Some(&place), stale());
        assert_eq!(
            (id(&table).as_str(), table.selection.row),
            ("30000", 30_002)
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
        let row = if descending { 2 } else { 30_001 };
        assert_eq!((id(&table).as_str(), table.selection.row), ("30000", row));
    }
    // What was in view is there too, far from the selected row.
    let mut table = load("")?;
    let mut place = table.take_location().unwrap();
    place.offset.1 = 29_000. * f64::from(super::view::LINE);
    table.restore(None, Some(&place), stale());
    assert!(table.sheets[0].rows.len() > 29_100);
    Ok(())
}

/// A file with wider values, a word among the numbers and more columns, all of
/// them far beyond what is read before it shows.
#[cfg(test)]
fn late(dir: &std::path::Path, old: bool) -> Result<[Option<Source>; 2]> {
    let mut text = String::from("id,n,name\n");
    for i in 0..40_000 {
        text += &format!("{i},{},x\n", i % 10);
    }
    std::fs::write(dir.join("old.csv"), &text)?;
    text += "40000,none,a value that is much wider,more,again\n40001,5,y\n";
    std::fs::write(dir.join("new.csv"), &text)?;
    let old = old.then(|| Source::disk(dir, "old.csv")).transpose()?;
    Ok([old, Some(Source::disk(dir, "new.csv")?)])
}

#[cfg(test)]
fn open_late(old: bool) -> Result<(tempfile::TempDir, crate::table::Table)> {
    let dir = tempfile::tempdir()?;
    let mut inputs = late(dir.path(), old)?;
    let info = crate::format::FileInfo::detect("a.csv", &inputs, 0);
    let table = crate::table::Table::load(&mut inputs, info, 0, &|| false)?;
    Ok((dir, table))
}

#[test]
fn all_of_a_file_decides_about_its_columns() -> Result<()> {
    let (_dir, table) = open_late(false)?;
    let sheet = &table.sheets[0];
    let order = |col| {
        let descending = true;
        Some(Order { col, descending })
    };
    let first = |condition: Option<&str>, order| -> Result<(usize, String)> {
        let sheet = sheet.arranged(condition, order, &|| false)?;
        let names = sheet.columns.iter().map(|c| (c.width, c.numeric));
        let usual = crate::table::pixels(7);
        let wide = crate::table::pixels("a value that is much wider".len());
        let widths = [(usual, true), (usual, true), (wide, false)];
        assert!(names.eq(widths.into_iter().chain([(usual, false); 2])));
        let row = sheet.rows.get(1).unwrap();
        let cells = row.cells.iter().map(|c| c.display());
        Ok((sheet.rows.len() - 1, cells.collect::<Vec<_>>().join("|")))
    };
    let row = "40000|none|a value that is much wider|more|again";
    assert_eq!(first(Some("E = 'again'"), None)?, (1, row.into()));
    assert_eq!(first(Some("n > 8"), None)?, (4_001, "9|9|x".into()));
    assert_eq!(first(Some("n > 8"), order(0))?.1, row);
    assert_eq!(first(None, order(0))?, (40_002, "40001|5|y".into()));
    Ok(())
}

#[test]
fn a_comparison_shows_what_only_comes_late() -> Result<()> {
    let (_dir, mut table) = open_late(true)?;
    let sheet = table.sheets[0].clone();
    assert_eq!((sheet.columns.len(), sheet.rows.len()), (5, 40_003));
    let point = |row, col| crate::table::Point { sheet: 0, row, col };
    assert_eq!(table.edits, [point(40_001, 0), point(40_002, 0)]);
    assert_eq!(table.source(), Some((1, 40_001, 0)));
    let (side, line, column) = (0, 20_000, 7);
    table.restore(
        Some(crate::document::Jump::Line { side, line, column }),
        None,
        None,
    );
    assert_eq!(table.selection, point(20_000, 1));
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
        let source = Source::bytes(text.as_bytes().to_vec());
        let records = Records::open(source, UTF_8, false, 1, &|| false)?;
        let shape = (records.survey().counts.usual(), records.heading());
        assert_eq!(shape, (Some(usual), pinned), "{text}");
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
