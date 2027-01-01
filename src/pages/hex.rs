//! How the bytes of a hex view are laid out in rows, compared and colored.
use super::{Book, HEX_BYTES};
use crate::{
    document::{Comparison, Line, Mode, Row, Spans, Text},
    theme::{CODE, GUTTER},
};
use anyhow::Result;
use std::{fmt::Write as _, ops::Range, sync::Arc};

pub fn hex_dump(data: &[u8], offset: u64) -> String {
    let mut text = String::with_capacity(data.len() * 5);
    for (i, row) in data.chunks(16).enumerate() {
        dump_row(&mut text, row, offset + (16 * i) as u64);
        text.push('\n');
    }
    text
}

fn dump_row(text: &mut String, row: &[u8], offset: u64) {
    let _ = write!(text, "{offset:08X}  ");
    for j in 0..16 {
        if j == 8 {
            text.push(' ');
        }
        if let Some(b) = row.get(j) {
            let _ = write!(text, "{b:02X} ");
        } else {
            text.push_str("   ");
        }
    }
    text.push(' ');
    text.extend(
        row.iter()
            .map(|&b| if printable(b) { b as char } else { '.' }),
    );
}

pub fn printable(byte: u8) -> bool {
    byte.is_ascii_graphic() || byte == b' '
}

// Where a row has the digits and the character of a byte.
pub fn hex_columns(offset: u64) -> [usize; 2] {
    let start = (offset.checked_ilog(16).unwrap_or(0) as usize + 1).max(8) + 2;
    let byte = (offset % 16) as usize;
    [start + byte * 3 + usize::from(byte >= 8), start + 50 + byte]
}

/// A row shows its bytes twice. What is selected in one of these leaves out the
/// other and the offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cells {
    Digits,
    Characters,
}

impl Cells {
    /// None at the very start and end, which stand for the row as a whole.
    /// The row can be any on the same page.
    pub fn of(row: u64, column: usize) -> Option<Self> {
        let [_, characters] = hex_columns(row / 16 * 16);
        match column {
            0 | usize::MAX => None,
            _ if column < characters => Some(Self::Digits),
            _ => Some(Self::Characters),
        }
    }

    /// The columns of these bytes of a row, with the gaps between them.
    pub fn span(self, row: u64, bytes: &Range<usize>) -> Range<usize> {
        self.column(row, bytes.start)..self.column(row, bytes.end - 1) + self.width()
    }

    fn width(self) -> usize {
        [2, 1][self as usize]
    }

    /// Where a byte starts, or where the one before it ends if that is the
    /// last one of a row.
    pub fn column(self, row: u64, byte: usize) -> usize {
        let at = |byte: usize| hex_columns(row + byte as u64)[self as usize];
        match byte {
            0..16 => at(byte),
            _ => at(15) + self.width(),
        }
    }

    /// The byte at or after a column, up to 16 for the end of the row.
    pub fn byte(self, row: u64, column: usize) -> usize {
        (0..16)
            .find(|&i| column < self.column(row, i) + self.width())
            .unwrap_or(16)
    }

    /// The byte that is nearest to a place, in halves of a letter. Without
    /// either of both, take the one that the place is in.
    pub fn nearest(cells: Option<Self>, row: u64, half: usize) -> (Self, usize) {
        let [_, characters] = hex_columns(row);
        let cells = cells.unwrap_or(match half / 2 + 1 < characters {
            true => Self::Digits,
            false => Self::Characters,
        });
        let middle = |i| 4 * cells.column(row, i) + 2 * cells.width();
        let byte = (0..16).min_by_key(|&i| middle(i).abs_diff(2 * half + 1));
        (cells, byte.unwrap())
    }
}

/// The byte at or after a column of the row that starts at this offset.
pub fn byte_at(row: u64, column: usize) -> usize {
    (Cells::of(row, column).unwrap_or(Cells::Digits)).byte(row, column)
}

/// Bytes at the same offset belong together, so nothing has to be aligned.
pub fn page(book: &Arc<Book>, page: usize) -> Result<Text> {
    let mut bytes = [vec![], vec![]];
    let hidden = match book.mode {
        Mode::Compare => None,
        Mode::Previous => Some(1),
        Mode::Current => Some(0),
    };
    for (side, bytes) in bytes.iter_mut().enumerate() {
        if hidden != Some(side) {
            book.append_bytes(side, page, bytes)?;
        }
    }
    let start = (page * HEX_BYTES) as u64;
    let compare = book.mode == Mode::Compare && book.comparison != Comparison::Same;
    let mut inks = [vec![], vec![]];
    let lines = [0, 1].map(|side| {
        let other = &bytes[1 - side];
        let rows = bytes[side].chunks(16).enumerate();
        let lines = rows.map(|(n, row)| {
            let offset = start + 16 * n as u64;
            let twin = compare.then(|| other.get(16 * n..)).flatten();
            let twin = twin.filter(|twin| !twin.is_empty());
            let changed = twin.map_or(vec![], |twin| changes(row, twin));
            inks[side].push(colors(row, offset, &changed));
            let mut raw = String::with_capacity(80);
            dump_row(&mut raw, row, offset);
            let marks = [Cells::Digits, Cells::Characters].map(|cells| {
                let marks = changed.iter().map(|bytes| cells.span(offset, bytes));
                marks.collect::<Vec<_>>()
            });
            Line {
                raw,
                ending: "\n",
                highlights: marks.concat().into(),
            }
        });
        lines.collect::<Vec<_>>()
    });
    let row = |side: usize, n: usize| bytes[side].chunks(16).nth(n);
    let mut split = vec![];
    for n in 0..lines[0].len().max(lines[1].len()) {
        let [a, b] = [0, 1].map(|side| (n < lines[side].len()).then_some(n));
        split.push(Row {
            a,
            b,
            changed: compare && row(0, n) != row(1, n),
        });
    }
    // What is removed comes before what is added instead of it.
    let mut unified = vec![];
    for run in split.chunk_by(|a, b| a.changed == b.changed) {
        if run[0].changed {
            unified.extend(
                run.iter()
                    .filter(|r| r.a.is_some())
                    .map(|r| Row { b: None, ..*r }),
            );
            unified.extend(
                run.iter()
                    .filter(|r| r.b.is_some())
                    .map(|r| Row { a: None, ..*r }),
            );
        } else {
            unified.extend_from_slice(run);
        }
    }
    if book.mode != Mode::Compare {
        split.clear();
    }
    let widths = lines.iter().flatten().map(|line| line.raw.len());
    let nothing = Default::default();
    let mut text = Text::from_sides(&nothing, book.mode, book.comparison, book.file_info);
    text.max_width = widths.max().unwrap_or(0);
    text.encoding = book.encoding;
    text.book = Some(book.clone());
    text.page = page;
    (text.lines, text.bytes) = (lines, bytes);
    (text.unified, text.split) = (unified, split);
    text.ink(inks);
    Ok(text)
}

// Which bytes of a row are different in the other version, or not there.
fn changes(row: &[u8], twin: &[u8]) -> Vec<Range<usize>> {
    let mut changes: Vec<Range<usize>> = vec![];
    for i in (0..row.len()).filter(|&i| twin.get(i) != Some(&row[i])) {
        match changes.last_mut() {
            Some(last) if last.end == i => last.end += 1,
            _ => changes.push(i..i + 1),
        }
    }
    changes
}

// Offsets, zeros and the dots that stand for a byte without a character recede,
// unless they changed.
fn colors(row: &[u8], offset: u64, changed: &[Range<usize>]) -> Spans {
    let mut spans: Spans = vec![(hex_columns(offset)[0], GUTTER)];
    for cells in [Cells::Digits, Cells::Characters] {
        for (i, &byte) in row.iter().enumerate() {
            let calm = match cells {
                Cells::Digits => byte == 0,
                Cells::Characters => !printable(byte),
            };
            let calm = calm && !changed.iter().any(|bytes| bytes.contains(&i));
            let ink = if calm { GUTTER } else { CODE };
            let end = cells.span(offset, &(i..i + 1)).end;
            match spans.last_mut() {
                Some(last) if last.1 == ink => last.0 = end,
                _ => spans.push((end, ink)),
            }
        }
    }
    spans
}

/// A row for the minimap.
pub fn sample(row: &[u8], offset: u64) -> (String, Spans) {
    let mut text = String::new();
    dump_row(&mut text, row, offset);
    (text, colors(row, offset, &[]))
}

impl Book {
    /// Which versions have something in these rows that the other doesn't have
    /// there. Only for a hex view whose versions have arrived.
    pub fn differs(&self, rows: Range<usize>, cancel: &impl Fn() -> bool) -> Result<[bool; 2]> {
        let mut buffers = [vec![], vec![]];
        let end = rows.end as u64 * 16;
        let mut at = rows.start as u64 * 16;
        while at < end && !cancel() {
            for (side, buf) in buffers.iter_mut().enumerate() {
                let size = self.bytes(side).unwrap_or(0);
                buf.resize((size.min(end).saturating_sub(at)).min(1 << 20) as usize, 0);
                if let Some(side) = self.input(side) {
                    side.store.read(buf, at)?;
                }
            }
            let [old, new] = &buffers;
            let common = old.len().min(new.len());
            if old[..common] != new[..common] {
                return Ok([true; 2]);
            }
            if old.len() != new.len() {
                return Ok([old.len() > common, new.len() > common]);
            }
            if common == 0 {
                break;
            }
            at += common as u64;
        }
        Ok([false; 2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::{ROWS, Source};

    fn compare(old: &[u8], new: &[u8]) -> Result<Arc<Book>> {
        let sources = [old, new].map(|data| Some(Source::bytes(data.into())));
        let info = Default::default();
        let book = Book::new(sources, Mode::Compare, Comparison::Exact, true, 0, info)?;
        book.available_page(usize::MAX, || false)?;
        Ok(book)
    }

    #[test]
    fn exactly_the_bytes_that_changed_are_marked() -> Result<()> {
        // A text comparison would take the zeros for the same ones moved.
        let old = [&[0; 16][..], b"\x04\xB0\x3F\xC0 Link 0000000", b"end"].concat();
        let mut new = old.clone();
        (new[17], new[19], new[24]) = (0xB1, 0xE0, b'd');
        new.extend(b"ing");
        let t = compare(&old, &new)?.page(0, || false)?;
        let marked = |side: usize, n: usize| -> Vec<&str> {
            let line = &t.lines[side][n];
            let marks = line.highlights.iter();
            marks.map(|mark| &line.raw[mark.clone()]).collect()
        };
        assert_eq!(marked(0, 1), ["B0", "C0", "6B", ".", ".", "k"]);
        assert_eq!(marked(1, 1), ["B1", "E0", "64", ".", ".", "d"]);
        assert!(marked(0, 2).is_empty());
        assert_eq!(marked(1, 2), ["69 6E 67", "ing"]);
        let shown = |rows: &[Row]| -> Vec<_> { rows.iter().map(|r| (r.a, r.b)).collect() };
        assert_eq!(shown(&t.split), [0, 1, 2].map(|n| (Some(n), Some(n))));
        assert_eq!(
            shown(&t.unified),
            [
                (Some(0), Some(0)),
                (Some(1), None),
                (Some(2), None),
                (None, Some(1)),
                (None, Some(2)),
            ]
        );
        Ok(())
    }

    #[test]
    fn changes_are_found_in_any_rows() -> Result<()> {
        let old = vec![7; 3 << 20];
        let mut new = old.clone();
        new[2 << 20] = 8;
        new.extend([7; 40]);
        let book = compare(&old, &new)?;
        let end = (3 << 20) / 16;
        let at = (2 << 20) / 16;
        for (rows, expected) in [
            (0..at, [false; 2]),
            (at..at + 1, [true; 2]),
            (at + 1..end, [false; 2]),
            (end - 1..end + ROWS, [false, true]),
            (end + ROWS..end + 2 * ROWS, [false; 2]),
        ] {
            assert_eq!(book.differs(rows, &|| false)?, expected);
        }
        Ok(())
    }

    #[test]
    fn columns_lead_back_to_their_byte() {
        for row in [0, 0x1230, 1 << 32] {
            let mut raw = String::new();
            dump_row(&mut raw, &[b'x'; 16], row);
            for cells in [Cells::Digits, Cells::Characters] {
                for byte in 0..=16 {
                    let column = cells.column(row, byte);
                    assert_eq!(cells.byte(row, column), byte);
                    assert_eq!(Cells::of(row, column), Some(cells));
                }
                let all = cells.span(row, &(0..16));
                assert_eq!(raw[all.clone()].trim(), &raw[all]);
            }
            assert_eq!(Cells::Characters.column(row, 16), raw.len());
        }
    }
}
