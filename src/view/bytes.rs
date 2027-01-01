//! What a hex view says about the bytes that the reader chose.
use super::*;
use crate::{
    document::Comparison,
    pages::{Cells, HEX_BYTES},
};
use std::ops::Range;

/// The longest selection that Find takes as it is.
const SOUGHT: usize = 64;

impl View {
    /// This page or one next to it.
    pub(super) fn page<'a>(&'a self, t: &'a Text, page: usize) -> Option<&'a Text> {
        let neighbors = self.paging.neighbors.iter().flatten().map(|t| &**t);
        std::iter::once(t).chain(neighbors).find(|t| t.page == page)
    }

    // The bytes from there on, as far as they are on a page that is loaded.
    fn peek(&self, t: &Text, side: usize, at: u64, len: usize) -> Vec<u8> {
        let byte = |at: u64| {
            let t = self.page(t, (at / HEX_BYTES as u64) as usize)?;
            t.bytes[side].get((at % HEX_BYTES as u64) as usize).copied()
        };
        (at..at + len as u64).map_while(byte).collect()
    }

    /// The version and the offsets of the selected bytes, or of the one that
    /// the caret is on.
    fn chosen(&self, t: &Text) -> Option<(Selection, usize, Range<u64>)> {
        let s = self.selection.filter(|_| t.is_hex())?;
        let (side, bytes) = s.offsets(|page| self.page(t, page))?;
        Some((s, side, bytes))
    }

    /// Where the caret is or else where the page is being read, for Go to byte.
    pub fn byte_here(&self, t: &Text, side: usize) -> u64 {
        let chosen = self.chosen(t).map(|(_, _, bytes)| bytes.start);
        chosen.unwrap_or_else(|| self.line_on(t, side).map_or(0, |(n, _)| n as u64 * 16))
    }

    /// What is selected, for the header.
    pub fn bytes_label(&self, t: &Text) -> Option<String> {
        let (s, _, bytes) = self.chosen(t)?;
        let Range { start, end } = bytes;
        Some(match end - start {
            _ if s.empty() => format!("0x{start:X}"),
            1 => format!("0x{start:X}   ·   1 byte"),
            count => format!("0x{start:X}–0x{:X}   ·   {count} bytes", end - 1),
        })
    }

    /// What Find starts with. Characters stand for themselves unless some of
    /// them only have a dot.
    pub(super) fn sought_bytes(&self, t: &Text) -> Option<String> {
        let (s, side, bytes) = self.chosen(t)?;
        let len = (bytes.end - bytes.start) as usize;
        let cells = s.cells().filter(|_| len <= SOUGHT && !s.empty())?;
        let data = self.peek(t, side, bytes.start, len);
        if data.len() < len {
            return None;
        }
        if cells == Cells::Characters && data.iter().all(|&b| crate::pages::printable(b)) {
            return String::from_utf8(data).ok();
        }
        let digits: Vec<_> = data.iter().map(|b| format!("{b:02X}")).collect();
        Some(digits.join(" "))
    }

    /// Places in the file that the chosen bytes can lead to, and whether the
    /// first of them counts most. Without a selection it is four of them.
    pub(super) fn leads_to(&self, t: &Text) -> [Option<(u64, bool)>; 2] {
        let find = || {
            let (s, side, bytes) = self.chosen(t)?;
            let len = match bytes.end - bytes.start {
                _ if s.empty() => 4,
                len @ 2..=8 => len as usize,
                _ => return None,
            };
            let data = self.peek(t, side, bytes.start, len);
            let size = t.book.as_ref()?.bytes(side)?;
            let place = |big| {
                let at = number(&data, big);
                (data.len() == len && at > 0 && at < size).then_some((at, big))
            };
            let [little, big] = [false, true].map(place);
            let same = little.is_some() && little.map(|p| p.0) == big.map(|p| p.0);
            Some([little.filter(|_| !same), big])
        };
        find().unwrap_or_default()
    }

    /// Explains the chosen bytes when the pointer rests on them.
    pub(super) fn values(&self, response: &Response, t: &Text, side: usize, row: usize, x: usize) {
        let Some((s, chosen, bytes)) = self.chosen(t) else {
            return;
        };
        let over = match s.empty() {
            true => (s.head_page, s.head.0, bytes.start % 16) == (t.page, row, x as u64),
            false => s.bytes_in(t, row, side).is_some_and(|r| r.contains(&x)),
        };
        let len = (bytes.end - bytes.start) as usize;
        if !over || side != chosen || !s.empty() && len > 8 {
            return;
        }
        let sizes: &[usize] = if s.empty() { &[1, 2, 4, 8] } else { &[len] };
        let most = sizes[sizes.len() - 1];
        let compare = self.mode == Mode::Compare && t.comparison != Comparison::Same;
        let data = [0, 1].map(|side| match compare || side == chosen {
            true => self.peek(t, side, bytes.start, most),
            false => vec![],
        });
        response.clone().on_hover_ui_at_pointer(|ui| {
            let mono = |text: String| RichText::new(text).monospace().color(FG);
            ui.label(label(format!("Offset {}", bytes.start), DIM));
            eframe::egui::Grid::new("values")
                .spacing(vec2(18., 4.))
                .show(ui, |ui| {
                    let mut titled = false;
                    for &size in sizes {
                        for (name, values) in values(&data, size) {
                            if size > 1 && !titled {
                                titled = true;
                                ui.label("");
                                ui.label(label("Little endian", DIM));
                                ui.label(label("Big endian", DIM));
                                ui.end_row();
                            }
                            ui.label(label(name, DIM));
                            for value in values {
                                ui.label(mono(value));
                            }
                            ui.end_row();
                        }
                    }
                });
        });
    }

    /// Marks the same bytes in both columns, stronger where they were chosen.
    pub(super) fn selected_bytes(&self, s: &Selection, piece: &paint::Piece, fill: Color32) {
        let &paint::Piece { t, i, side, .. } = piece;
        let row = (t.page * HEX_BYTES) as u64;
        let own = s.cells();
        let y = piece.rect.y_range();
        for cells in [Cells::Digits, Cells::Characters] {
            let weaker = if own == Some(cells) { 1. } else { 0.6 };
            if let Some(bytes) = s.bytes_in(t, i, side)
                && let Some(x) = piece.span(cells.span(row, &bytes))
            {
                let fill = fill.gamma_multiply(weaker);
                piece.code.rect_filled(Rect::from_x_y_ranges(x, y), 0, fill);
            }
        }
    }

    /// The caret is on a byte as a whole, which is there twice.
    pub(super) fn byte_caret(&self, s: &Selection, piece: &paint::Piece) {
        let row = (piece.t.page * HEX_BYTES) as u64;
        let own = s.cells().unwrap_or(Cells::Digits);
        let byte = own.byte(row, s.head.1).min(15);
        for cells in [Cells::Digits, Cells::Characters] {
            let ink = if cells == own { CARET } else { DIM };
            if let Some(x) = piece.span(cells.span(row, &(byte..byte + 1))) {
                let y = piece.rect.bottom() - 3.;
                piece.code.hline(x, y, Stroke::new(1.5, ink));
            }
        }
    }
}

fn number(bytes: &[u8], big: bool) -> u64 {
    let add = |sum: u64, &byte: &u8| sum << 8 | u64::from(byte);
    if big {
        bytes.iter().fold(0, add)
    } else {
        bytes.iter().rev().fold(0, add)
    }
}

// The number in both byte orders, in every way that it can be read. Where the
// versions differ, both are there.
fn values(data: &[Vec<u8>; 2], size: usize) -> Vec<(String, Vec<String>)> {
    let read = |show: &dyn Fn(u64) -> String| {
        let orders = if size == 1 {
            &[false][..]
        } else {
            &[false, true]
        };
        let cell = |&big: &bool| {
            let values = data.each_ref().map(|data| {
                let bytes = data.get(..size)?;
                Some(show(number(bytes, big)))
            });
            match values {
                [Some(old), Some(new)] if old != new => format!("{old} → {new}"),
                [old, new] => new.or(old).unwrap_or_default(),
            }
        };
        orders.iter().map(cell).collect::<Vec<_>>()
    };
    let whole = data.iter().filter(|data| data.len() >= size);
    let mut whole = whole.peekable();
    if whole.peek().is_none() {
        return vec![];
    }
    // The first or last byte can have the sign.
    let negative = whole.any(|data| (data[0] | data[size - 1]) & 0x80 != 0);
    let unused = 64 - 8 * size as u32;
    let mut rows = vec![(format!("{} bit", 8 * size), read(&|n| n.to_string()))];
    if negative {
        let signed = |n: u64| ((n << unused) as i64 >> unused).to_string();
        rows.push(("signed".into(), read(&signed)));
    }
    match size {
        1 => rows.push((
            "binary".into(),
            read(&|n| format!("{:04b} {:04b}", n >> 4, n & 15)),
        )),
        4 => rows.push((
            "float".into(),
            read(&|n| {
                let n = f32::from_bits(n as u32);
                if plain(n.into()) {
                    n.to_string()
                } else {
                    format!("{n:e}")
                }
            }),
        )),
        8 => rows.push((
            "double".into(),
            read(&|n| {
                let n = f64::from_bits(n);
                if plain(n) {
                    n.to_string()
                } else {
                    format!("{n:e}")
                }
            }),
        )),
        _ => {}
    }
    rows
}

// Whether a fraction is readable without an exponent.
fn plain(n: f64) -> bool {
    n == 0. || !n.is_finite() || (1e-5..1e15).contains(&n.abs())
}

#[test]
fn a_number_is_read_in_every_way_that_fits() {
    let shown = |old: &[u8], new: &[u8], size| -> Vec<String> {
        let rows = values(&[old.to_vec(), new.to_vec()], size).into_iter();
        rows.map(|(name, values)| format!("{name}: {}", values.join(" | ")))
            .collect()
    };
    assert_eq!(
        shown(&[], &[0, 0, 0xC0, 0x3F], 4),
        ["32 bit: 1069547520 | 49215", "float: 1.5 | 6.8965e-41"]
    );
    assert_eq!(
        shown(&[0xFF, 0xFE], &[0xFF, 0xFF], 2),
        [
            "16 bit: 65279 → 65535 | 65534 → 65535",
            "signed: -257 → -1 | -2 → -1"
        ]
    );
    assert_eq!(shown(&[], &[5], 1), ["8 bit: 5", "binary: 0000 0101"]);
    assert!(shown(&[], &[5], 2).is_empty());
}
