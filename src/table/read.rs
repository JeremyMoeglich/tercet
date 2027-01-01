//! Bound memory by the data present, never by the coordinates of the last cell.
use super::{Kind, Row, SheetData, Value};
use anyhow::{Context, Result, ensure};
use calamine::{Data, DataRef, Reader, SheetType, Xlsx};
use std::io::{Cursor, Read};

pub(super) const SIZE: u64 = 32 << 20;
pub(super) const MAX_COLS: usize = 16_384;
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
    let mut zip = crate::pages::archive::unzip(Cursor::new(data))?;
    // As an archive, it asks for the password of an encrypted part.
    let sheets = zip.index_for_name("xl/workbook.xml");
    if sheets.is_none_or(|i| zip.by_index_data(i).is_ok_and(|part| part.encrypted())) {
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
