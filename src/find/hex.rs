//! Find in a hex view reads the bytes of the file. The dump on screen puts
//! gaps and line breaks into them, and only matters for where to draw a match.
use super::{
    Pattern,
    text::{Index, Matches, Resume, Shown},
};
use crate::{
    document::{Row, Text},
    pages::{Book, HEX_BYTES, hex_columns},
};
use regex::bytes::{Regex, RegexBuilder};
use std::{ops::Range, sync::Arc};

// Enough of the preceding bytes to tell whether a word starts here.
const CONTEXT: usize = 4;

// Complete pairs of digits, with any spacing. They can also be meant as text.
fn digits(query: &str) -> Option<String> {
    let mut bytes = String::new();
    for part in query.split_whitespace() {
        if part.len() % 2 != 0 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        for pair in part.as_bytes().chunks(2) {
            bytes.extend(["\\x", std::str::from_utf8(pair).unwrap()]);
        }
    }
    (!bytes.is_empty()).then_some(bytes)
}

fn expression(pattern: &Pattern) -> anyhow::Result<Regex> {
    let mut text = pattern.expression();
    if !pattern.regex
        && let Some(bytes) = digits(&pattern.query)
    {
        text = format!("(?:{text})|(?-iu:{bytes})");
    }
    // In an expression, `.` and \xff each stand for one byte.
    RegexBuilder::new(&text)
        .case_insensitive(!pattern.case)
        .unicode(!pattern.regex)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| anyhow::anyhow!(super::fault(&e)))
}

type Found = [Vec<Range<u64>>; 2];

// One block, the next one that a match may reach into, and some context.
#[derive(Default)]
struct Window {
    data: Vec<u8>,
    start: u64,
    next: usize,
}

impl Window {
    fn advance(&mut self, book: &Book, side: usize, page: usize) -> anyhow::Result<()> {
        if self.data.is_empty() {
            self.next = page.saturating_sub(1);
            self.start = (self.next * HEX_BYTES) as u64;
        }
        while self.next < page + 2 {
            book.append_bytes(side, self.next, &mut self.data)?;
            self.next += 1;
        }
        let start = (page * HEX_BYTES).saturating_sub(CONTEXT) as u64;
        let passed = (start - self.start) as usize;
        self.data.drain(..passed.min(self.data.len()));
        self.start = start;
        Ok(())
    }

    // The matches that start in this block. The last one can already cover
    // the beginning of the next.
    fn find(&self, expression: &Regex, page: usize, skip: &mut usize) -> Vec<Range<u64>> {
        let start = page * HEX_BYTES - self.start as usize;
        let end = start + HEX_BYTES;
        let mut at = start + *skip;
        let mut found = vec![];
        while at < end.min(self.data.len())
            && let Some(hit) = expression.find_at(&self.data, at)
            && hit.start() < end
        {
            if hit.is_empty() {
                at = hit.end() + 1;
            } else {
                at = hit.end();
                found.push(self.start + hit.start() as u64..self.start + hit.end() as u64);
            }
        }
        *skip = at.saturating_sub(end);
        found
    }

    fn row(&self, offset: u64) -> Option<&[u8]> {
        let start = (offset / 16 * 16).checked_sub(self.start)? as usize;
        self.data.get(start..(start + 16).min(self.data.len()))
    }
}

struct Scanner<'a> {
    book: &'a Book,
    expression: Regex,
    windows: [Window; 2],
}

impl Scanner<'_> {
    fn page(&mut self, page: usize, resume: &mut [Resume; 2]) -> anyhow::Result<Found> {
        let mut found = Found::default();
        for side in 0..2 {
            let window = &mut self.windows[side];
            window.advance(self.book, side, page)?;
            found[side] = window.find(&self.expression, page, &mut resume[side].skip);
        }
        Ok(found)
    }

    // The same match in both versions, on a row that is shown once.
    fn twin(&self, found: &Found, side: usize, hit: &Range<u64>) -> bool {
        let [a, b] = &self.windows;
        let other = &found[1 - side];
        other
            .binary_search_by_key(&hit.start, |h| h.start)
            .is_ok_and(|i| other[i].end == hit.end && a.row(hit.start) == b.row(hit.start))
    }

    // Matches are too many to keep in a large file. Count them, and remember
    // where one reaches across a block.
    fn index(&mut self, cancel: &impl Fn() -> bool) -> anyhow::Result<Index> {
        let mut index = Index::default();
        let mut total = 0;
        let mut resume = [Resume::default(); 2];
        for page in 0.. {
            if page > self.book.available_page(page + 1, cancel)? {
                break;
            }
            anyhow::ensure!(!cancel(), "Cancelled");
            index.starts.push(total);
            if resume.iter().any(|r| r.skip != 0) {
                index.continued.insert(page, resume);
            }
            let found = self.page(page, &mut resume)?;
            let twins = found[0].iter().filter(|h| self.twin(&found, 0, h)).count();
            total += found[0].len() + found[1].len() - twins;
        }
        index.starts.push(total);
        Ok(index)
    }
}

struct Hit {
    range: Range<u64>,
    // Its place among all matches, unless it starts on a neighboring block.
    id: Option<usize>,
}

struct Stop {
    row: usize,
    side: usize,
    range: Range<u64>,
}

// The matches on one block and its neighbors, which can be visible as well.
pub(super) struct Hits {
    // In the order of the rows, which can show each version of a change in turn.
    stops: Vec<Stop>,
    first: usize,
    sides: [Vec<Hit>; 2],
    split: bool,
}

pub(super) fn scan(
    pattern: &Pattern,
    t: &Text,
    book: &Book,
    split: bool,
    index: Option<Arc<Index>>,
    cancel: &impl Fn() -> bool,
) -> anyhow::Result<Matches> {
    let mut scanner = Scanner {
        book,
        expression: expression(pattern)?,
        windows: Default::default(),
    };
    let index = match index {
        Some(index) => index,
        None => Arc::new(scanner.index(cancel)?),
    };
    scanner.windows = Default::default();
    let mut hits = Hits {
        stops: vec![],
        first: index.starts.get(t.page).copied().unwrap_or(0),
        sides: Default::default(),
        split,
    };
    for page in t.page.saturating_sub(1)..=t.page + 1 {
        book.available_page(page + 1, cancel)?;
        let mut resume = index.continued.get(&page).copied().unwrap_or_default();
        let found = scanner.page(page, &mut resume)?;
        if page == t.page {
            hits.number(t, &scanner, &found);
        } else {
            for (hits, found) in hits.sides.iter_mut().zip(found) {
                hits.extend(found.into_iter().map(|range| Hit { range, id: None }));
            }
        }
    }
    Ok(Matches {
        shown: Shown::Bytes(hits),
        index,
        page: t.page,
    })
}

impl Hits {
    fn number(&mut self, t: &Text, scanner: &Scanner, found: &Found) {
        let rows = if self.split { &t.split } else { &t.unified };
        let mut places = t.lines.each_ref().map(|lines| vec![0; lines.len()]);
        for (i, row) in rows.iter().enumerate() {
            for (side, places) in places.iter_mut().enumerate() {
                if let Some(n) = row.line(side) {
                    places[n] = i;
                }
            }
        }
        let base = (t.page * HEX_BYTES) as u64;
        for side in 0..2 {
            for range in &found[side] {
                if side == 1 || !scanner.twin(found, side, range) {
                    let n = ((range.start - base) / 16) as usize;
                    self.stops.push(Stop {
                        row: places[side].get(n).copied().unwrap_or(0),
                        side,
                        range: range.clone(),
                    });
                }
            }
        }
        self.stops.sort_by_key(|s| (s.row, s.range.start, s.side));
        for (i, stop) in self.stops.iter().enumerate() {
            let twin = scanner.twin(found, stop.side, &stop.range);
            for side in 0..2 {
                if side == stop.side || twin {
                    self.sides[side].push(Hit {
                        range: stop.range.clone(),
                        id: Some(self.first + i),
                    });
                }
            }
        }
    }

    pub(super) fn first_from(&self, t: &Text, rows: &[Row], at: (usize, usize)) -> Option<usize> {
        let (row, column) = at;
        let start = rows.get(row).map_or(0, |r| {
            let row = r.line(r.side()).map_or(0, |n| offset(t, r.side(), n));
            row + byte_at(row, column) as u64
        });
        let i = self
            .stops
            .iter()
            .position(|s| s.row > row || s.row == row && s.range.end > start)?;
        Some(self.first + i)
    }

    pub(super) fn active(&self, current: usize) -> Option<(usize, usize, usize)> {
        let stop = self.stops.get(current.checked_sub(self.first)?)?;
        Some((stop.row, stop.side, hex_columns(stop.range.start)[0]))
    }

    // Mark both the digits and the characters.
    pub(super) fn ranges(
        &self,
        t: &Text,
        row: usize,
        side: usize,
        n: usize,
        current: Option<usize>,
        spans: &mut Vec<(usize, usize, bool)>,
    ) {
        let start = offset(t, side, n);
        let bytes = start..start + 16;
        // A row that didn't change stands for both versions, but a match
        // that starts there can go on differently in each.
        let both = !self.split && !t.unified[row].changed;
        let mut shown = vec![];
        for (i, hits) in self.sides.iter().enumerate() {
            if both || i == side {
                let first = hits.partition_point(|h| h.range.end <= bytes.start);
                let after = |h: &&Hit| h.range.start < bytes.end;
                shown.extend(hits[first..].iter().take_while(after));
            }
        }
        shown.sort_by_key(|h| (h.range.start, h.range.end));
        shown.dedup_by_key(|h| &h.range);
        for column in 0..2 {
            for hit in &shown {
                let first = hex_columns(hit.range.start.max(bytes.start))[column];
                let last = hex_columns(hit.range.end.min(bytes.end) - 1)[column];
                let active = hit.id.is_some() && hit.id == current;
                spans.push((first, last + 2 - column, active));
            }
        }
    }
}

fn offset(t: &Text, side: usize, n: usize) -> u64 {
    t.number(side, n) as u64 * 16
}

// The byte at or after a column of the row that starts at this offset.
pub(super) fn byte_at(row: u64, column: usize) -> usize {
    let [_, characters] = hex_columns(row);
    if column >= characters {
        return column - characters;
    }
    (0..16)
        .find(|&i| column < hex_columns(row + i)[0] + 2)
        .unwrap_or(16) as usize
}

/// What to look for when part of a row is selected. Characters stand for
/// themselves unless some of them only have a dot. Digits complete their byte.
pub fn seed(t: &Text, side: usize, n: usize, columns: Range<usize>) -> Option<String> {
    let row = offset(t, side, n);
    let raw = &t.lines[side][n].raw;
    let [_, characters] = hex_columns(row);
    let first = byte_at(row, columns.start);
    let last = (first..raw.len() - characters)
        .take_while(|&i| {
            let [digit, character] = hex_columns(row + i as u64);
            columns.end
                > if columns.start < characters {
                    digit
                } else {
                    character
                }
        })
        .last()?;
    let cells = |i| hex_columns(row + i as u64);
    let hidden = |i: usize| {
        let [digit, character] = cells(i);
        raw.as_bytes()[character] == b'.' && &raw[digit..digit + 2] != "2E"
    };
    Some(
        if columns.start < characters || (first..=last).any(hidden) {
            raw[cells(first)[0]..cells(last)[0] + 2].replace("  ", " ")
        } else {
            raw[cells(first)[1]..=cells(last)[1]].to_owned()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Mode,
        pages::{ROWS, Source},
    };

    fn open(before: Option<&[u8]>, after: &[u8]) -> anyhow::Result<Arc<Book>> {
        let dir = tempfile::tempdir()?;
        let source = |name: &str, data: &[u8]| {
            std::fs::write(dir.path().join(name), data)?;
            Source::disk(dir.path(), name)
        };
        let mode = if before.is_some() {
            Mode::Compare
        } else {
            Mode::Current
        };
        Book::new(
            [
                before.map(|b| source("old", b)).transpose()?,
                Some(source("new", after)?),
            ],
            mode,
            Default::default(),
            true,
            0,
            Default::default(),
        )
    }

    fn query(text: &str) -> Pattern {
        Pattern {
            query: text.into(),
            ..Default::default()
        }
    }

    fn list(pattern: &Pattern, t: &Text, index: Option<Arc<Index>>) -> Matches {
        Matches::list(pattern, t, t.book.as_ref().unwrap(), false, index, &|| {
            false
        })
        .unwrap()
    }

    // The marked parts of a row, as they read on screen.
    fn marked(m: &Matches, t: &Text, side: usize, n: usize, current: usize) -> Vec<(String, bool)> {
        let Shown::Bytes(hits) = &m.shown else {
            unreachable!()
        };
        let mut spans = vec![];
        let row = t.unified.iter().position(|r| r.line(side) == Some(n));
        hits.ranges(t, row.unwrap(), side, n, Some(current), &mut spans);
        let raw = &t.lines[side][n].raw;
        spans
            .into_iter()
            .map(|(a, b, active)| (raw[a..b].to_owned(), active))
            .collect()
    }

    #[test]
    fn matches_cross_gaps_rows_and_blocks() -> anyhow::Result<()> {
        let mut data = vec![0; HEX_BYTES * 2 + 5];
        data[6..10].copy_from_slice(b"\x7fELF");
        data[30..34].copy_from_slice(b"\x7felf");
        data[HEX_BYTES - 2..HEX_BYTES + 2].copy_from_slice(b"\x7fELF");
        data[HEX_BYTES * 2 + 1..].copy_from_slice(b"\x7fELF");
        let book = open(None, &data)?;
        let t = book.page(0, || false)?;
        let count = |p: &Pattern| list(p, &t, None).index.count();
        for (text, expected) in [
            ("elf", 4),
            ("7f 45 4C46", 3),
            ("7f454c46 00", 2),
            ("7f45", 3),
            ("7f4", 0),
            ("00000000  00", 6550),
        ] {
            assert_eq!(count(&query(text)), expected, "{text}");
        }
        for (text, expected) in [(r"\x7f[A-Z]{3}", 3), (r"\x7fE..\x00", 2), (r"^\x00+", 1)] {
            let pattern = Pattern {
                regex: true,
                case: true,
                ..query(text)
            };
            assert_eq!(count(&pattern), expected, "{text}");
        }

        let pattern = query("elf");
        let m = list(&pattern, &t, None);
        let both =
            |hex: &str, text: &str, active| vec![(hex.into(), active), (text.into(), active)];
        assert_eq!(marked(&m, &t, 1, 0, 0), both("45  4C 46", "ELF", true));
        assert_eq!(marked(&m, &t, 1, 1, 0), both("65", "e", false));
        assert_eq!(marked(&m, &t, 1, 2, 1), both("6C 66", "lf", true));
        assert_eq!(marked(&m, &t, 1, ROWS - 1, 2), both("45", "E", true));
        let next = book.page(1, || false)?;
        assert_eq!(marked(&m, &next, 1, 0, 2), both("4C 46", "LF", true));
        // The same match, after the next block has been turned to.
        let m = list(&pattern, &next, Some(m.index));
        assert_eq!(marked(&m, &next, 1, 0, 3), both("4C 46", "LF", false));
        assert_eq!(
            (m.index.count(), m.index.page_for(2), m.index.page_for(3)),
            (4, 0, 2)
        );
        Ok(())
    }

    #[test]
    fn a_match_that_both_versions_share_counts_once() -> anyhow::Result<()> {
        let mut data = [[0; 14].as_slice(), b"abcd", &[0; 30], b"abcd", &[0; 12]].concat();
        let old = data.clone();
        data[17] = b'x';
        let book = open(Some(&old), &data)?;
        let t = book.page(0, || false)?;
        let m = list(&query("abc"), &t, None);
        assert_eq!(m.index.count(), 2);
        // It starts on a row that is shown once, and only the old one matches.
        let m = list(&query("abcd"), &t, None);
        assert_eq!(m.index.count(), 2);
        let text = |side, n| marked(&m, &t, side, n, 0).pop();
        assert_eq!(text(1, 0), Some(("ab".into(), true)));
        assert_eq!(text(0, 1), Some(("cd".into(), true)));
        assert_eq!(text(1, 1), None);
        assert_eq!(text(1, 3), Some(("abcd".into(), false)));
        Ok(())
    }

    #[test]
    fn a_selection_is_looked_up_as_the_bytes_it_shows() -> anyhow::Result<()> {
        let book = open(None, b"\x7fELF v1.0 loader")?;
        let t = book.page(0, || false)?;
        let raw = &t.lines[1][0].raw;
        let select = |text: &str| {
            let start = raw.rfind(text).unwrap();
            seed(&t, 1, 0, start..start + text.len())
        };
        assert_eq!(select("v1.0").as_deref(), Some("v1.0"));
        assert_eq!(select(".ELF").as_deref(), Some("7F 45 4C 46"));
        assert_eq!(select("6 20 76 31 2").as_deref(), Some("46 20 76 31 2E"));
        assert_eq!(select("00000000"), None);
        Ok(())
    }
}
