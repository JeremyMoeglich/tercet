//! Bound memory by the data present, never by the coordinates of the last cell.
use super::{Kind, Row, SheetData, Value};
use anyhow::{Context, Result, ensure};
use calamine::{Data, DataRef, Reader, SheetType, Xlsx};
use encoding_rs::{DecoderResult, Encoding};
use std::io::{Cursor, Read};

pub(super) const SIZE: u64 = 32 << 20;
const MAX_COLS: usize = 16_384;
const MAX_CELLS: usize = 500_000;

#[derive(Default)]
pub(super) struct Budget {
    cells: usize,
    text: usize,
}
impl Budget {
    pub(super) fn add(&mut self, bytes: usize) -> Result<()> {
        self.cells += 1;
        self.text += bytes;
        ensure!(
            self.cells <= MAX_CELLS && self.text <= SIZE as usize,
            "Table exceeds 500,000 cells or 32 MiB of text"
        );
        Ok(())
    }
}

// Read one field at a time so the same parser provides exact source byte
// offsets, including escaped quotes and embedded newlines.
fn fields(text: &str, delimiter: u8) -> impl Iterator<Item = (usize, Box<str>, bool)> + '_ {
    use csv_core::ReadFieldResult;
    let mut reader = csv_core::ReaderBuilder::new().delimiter(delimiter).build();
    let mut input = text.as_bytes();
    let mut buffer = vec![0u8; 1024];
    std::iter::from_fn(move || {
        let at = text.len() - input.len();
        let mut written = 0;
        loop {
            let (state, n, m) = reader.read_field(input, &mut buffer[written..]);
            input = &input[n..];
            written += m;
            match state {
                ReadFieldResult::InputEmpty => continue,
                ReadFieldResult::OutputFull => buffer.resize(buffer.len() * 2, 0),
                ReadFieldResult::End => return None,
                ReadFieldResult::Field { record_end } => {
                    // Only ASCII separators and quoting can be removed.
                    let value = std::str::from_utf8(&buffer[..written]).unwrap();
                    return Some((at, value.into(), record_end));
                }
            }
        }
    })
}

/// Whether this reads as a number, in English or German notation. A date
/// with dots is none, as only thousands come in groups of three.
pub(super) fn numeric(text: &str) -> bool {
    let text = text.trim();
    let text = text.strip_suffix('%').unwrap_or(text).trim_end();
    if text.parse::<f64>().is_ok() {
        return true;
    }
    let digits = text.strip_prefix(['+', '-', '−']).unwrap_or(text);
    let groups: Vec<_> = digits.split(['.', ',']).collect();
    let plain = |s: &&str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let [_, thousands @ .., _] = &groups[..] else {
        return groups.iter().all(plain);
    };
    groups.iter().all(plain) && thousands.iter().all(|s| s.len() == 3)
}

/// The text up to a character that `end` leaves incomplete.
pub(super) fn decode(encoding: &'static Encoding, bytes: &[u8], end: bool) -> Option<String> {
    let mut decoder = encoding.new_decoder_with_bom_removal();
    let size = decoder.max_utf8_buffer_length_without_replacement(bytes.len())?;
    let mut text = String::with_capacity(size);
    let (result, _) = decoder.decode_to_string_without_replacement(bytes, &mut text, end);
    (result == DecoderResult::InputEmpty && !text.contains('\0')).then_some(text)
}

// Count logical records so quoted line breaks and commas stay in the field.
fn delimiter(text: &str) -> u8 {
    let sample = &text[..text.floor_char_boundary(text.len().min(64 << 10))];
    // Text inside of fields can look regular too. Go by the share of records
    // that agree on a width, as a wrong separator can find more of them.
    let mut best = (0., 0);
    let mut selected = (b',', 0);
    let mut heading = (0, b',');
    for sep in *b",;\t|" {
        let mut widths = Vec::new();
        let mut n = 0;
        for (_, _, end) in fields(sample, sep) {
            n += 1;
            if end {
                widths.push(n);
                if widths.len() == 24 {
                    break;
                }
                n = 0;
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
            selected = (sep, first);
        }
        if first > heading.0 {
            heading = (first, sep);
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

#[derive(Default)]
pub(super) struct Limit {
    /// The first rows will do if there are too many.
    pub part: bool,
    /// Some rows are missing, or the last one is incomplete.
    pub cut: bool,
}

pub(super) fn delimited(
    text: &str,
    tab: bool,
    side: usize,
    limit: &mut Limit,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<Row>> {
    let header = text.lines().next().unwrap_or_default();
    let (skip, sep) = if tab {
        (0, b'\t')
    } else if header.len() == 5
        && header.as_bytes()[..4].eq_ignore_ascii_case(b"sep=")
        && b",;\t|".contains(&header.as_bytes()[4])
    {
        (header.len(), header.as_bytes()[4])
    } else {
        (0, delimiter(text))
    };
    let mut rows = Vec::new();
    let mut budget = Budget::default();
    let mut row = Row::new(1);
    let mut points = vec![];
    let (mut line, mut col, mut prev) = (0u32, 0u32, 0);
    for (at, value, end) in fields(&text[skip..], sep) {
        ensure!(!cancel(), "Cancelled");
        ensure!(row.cells.len() < MAX_COLS, "More than {MAX_COLS} columns");
        if let Err(error) = budget.add(value.len()) {
            ensure!(limit.part, error);
            limit.cut = true;
            rows.push(row);
            break;
        }
        let start = skip + at;
        // The CSV parser skips empty lines and can leave the LF of a
        // CRLF for the next field. Count UTF-16 columns like the source.
        let start = if row.cells.is_empty() {
            text.len() - text[start..].trim_start_matches(['\r', '\n']).len()
        } else {
            start
        };
        for c in text[prev..start].encode_utf16() {
            if c == 10 {
                line += 1;
                col = 0
            } else {
                col += 1
            }
        }
        prev = start;
        points.push((line, col));
        row.push(row.cells.len(), Value::new(Kind::Text, value, None));
        if end {
            row.source[side] = std::mem::take(&mut points).into_boxed_slice();
            rows.push(row);
            row = Row::new(rows.len() as u32 + 1);
        }
    }
    if limit.cut {
        rows.pop();
        ensure!(!rows.is_empty(), "The first record exceeds 32 MiB");
    }
    Ok(rows)
}

#[derive(Debug)]
pub struct NotWorkbook;
impl std::fmt::Display for NotWorkbook {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Not an Excel workbook")
    }
}
impl std::error::Error for NotWorkbook {}

// Validate the actual expanded sizes before handing the same immutable
// bytes to the library. Workbook parts can reference any ZIP member.
pub(super) type Parts = std::collections::BTreeMap<Box<str>, [Option<(u64, u32)>; 2]>;
fn verify(data: &[u8], cancel: &dyn Fn() -> bool, parts: &mut Parts, side: usize) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
    if zip.index_for_name("xl/workbook.xml").is_none() {
        return Err(NotWorkbook.into());
    }
    ensure!(
        zip.len() <= 4096 && !zip.has_duplicate_names(),
        "Too many or duplicate workbook parts"
    );
    let mut remaining = 64 << 20;
    let mut buf = vec![0u8; 65536];
    for i in 0..zip.len() {
        let mut part = zip.by_index(i)?;
        ensure!(part.size() <= remaining, "Workbook expands beyond 64 MiB");
        if !part.is_dir() {
            parts.entry(part.name()?.into()).or_default()[side] = Some((part.size(), part.crc32()));
        }
        let mut size = 0u64;
        loop {
            ensure!(!cancel(), "Cancelled");
            let n = part.read(&mut buf)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            ensure!(size <= part.size(), "Unexpected workbook part size");
        }
        ensure!(size == part.size(), "Truncated workbook part");
        remaining -= size;
    }
    Ok(())
}

fn excel(value: DataRef<'_>, formula: Option<String>) -> Value {
    let (kind, text) = match value {
        DataRef::SharedString(s) => (Kind::Text, s.to_owned()),
        DataRef::String(s) => (Kind::Text, s),
        DataRef::DateTime(t) if t.is_datetime() && (0.0..2_958_466.).contains(&t.as_f64()) => {
            let (y, m, d, h, min, s, ms) = t.to_ymd_hms_milli();
            let mut out = String::new();
            if t.as_f64() >= 1. {
                out = format!("{y:04}-{m:02}-{d:02}");
            }
            if out.is_empty() || (h, min, s, ms) != (0, 0, 0, 0) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&format!("{h:02}:{min:02}:{s:02}"));
                if ms != 0 {
                    out.push_str(&format!(".{ms:03}"));
                }
            }
            (Kind::Date, out)
        }
        DataRef::Bool(b) => (Kind::Bool, if b { "TRUE" } else { "FALSE" }.into()),
        DataRef::Int(_) | DataRef::Float(_) => (Kind::Number, Data::from(value).to_string()),
        DataRef::Error(e) => (Kind::Error, e.to_string()),
        DataRef::Empty => (Kind::Text, String::new()),
        _ => (Kind::Date, Data::from(value).to_string()),
    };
    Value::new(kind, text.into(), formula.map(|s| format!("={s}").into()))
}

pub(super) fn workbook(
    data: &[u8],
    cancel: &dyn Fn() -> bool,
    parts: &mut Parts,
    side: usize,
) -> Result<SheetData> {
    verify(data, cancel, parts, side)?;
    let mut book = Xlsx::new(Cursor::new(data))?;
    let sheets = book
        .sheets_metadata()
        .iter()
        .filter(|s| s.typ == SheetType::WorkSheet)
        .map(|s| s.name.clone())
        .collect::<Vec<_>>();
    ensure!(
        !sheets.is_empty() && sheets.len() <= 256,
        "Expected 1 to 256 worksheets"
    );
    let mut result = SheetData::new();
    let mut budget = Budget::default();
    for name in sheets {
        let mut reader = book
            .worksheet_cells_reader(&name)
            .with_context(|| format!("Cannot read {name}"))?;
        let mut rows: Vec<Row> = vec![];
        while let Some(c) = reader.next_cell_with_formula()? {
            ensure!(!cancel(), "Cancelled");
            if matches!(c.value, DataRef::Empty) && c.formula.is_none() {
                continue;
            }
            let (r, col) = c.pos;
            ensure!(
                r < 1_048_576 && (col as usize) < MAX_COLS,
                "Invalid cell coordinates"
            );
            let v = excel(c.value, c.formula);
            budget.add(v.text.len() + v.formula.as_ref().map_or(0, |f| f.len()))?;
            if rows.last().is_none_or(|last| last.number != r + 1) {
                ensure!(
                    rows.last().is_none_or(|prev| prev.number < r + 1),
                    "Rows out of order in {name}"
                );
                rows.push(Row::new(r + 1))
            }
            let row = rows.last_mut().unwrap();
            ensure!(
                row.cells
                    .last()
                    .is_none_or(|last| u32::from(last.col) < col),
                "Cells out of order in {name}"
            );
            row.push(col as usize, v);
        }
        ensure!(
            result.insert(name, rows).is_none(),
            "Duplicate worksheet name"
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(
                char::from(delimiter(&text)),
                char::from(separator),
                "{text}"
            );
        }
    }

    #[test]
    fn numbers_are_told_from_dates_and_versions() {
        for text in [
            "0",
            "-1.5",
            "1e-07",
            "+2,17%",
            "1.234,50",
            "1,234,567",
            "12 %",
        ] {
            assert!(numeric(text), "{text}");
        }
        for text in [
            "",
            "-",
            "%",
            "28.03.2024",
            "2024-03-28",
            "1.2.3",
            "12ms",
            "1,,5",
        ] {
            assert!(!numeric(text), "{text}");
        }
    }

    #[test]
    fn text_cut_inside_a_record_ends_with_the_one_before() {
        let bytes = "a,b\n1,2\n3,ü".as_bytes();
        let text = decode(encoding_rs::UTF_8, &bytes[..bytes.len() - 1], false).unwrap();
        let mut limit = Limit {
            part: true,
            cut: true,
        };
        let rows = delimited(&text, false, 1, &mut limit, &|| false).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(decode(encoding_rs::UTF_8, &bytes[..bytes.len() - 1], true).is_none());
    }
}
