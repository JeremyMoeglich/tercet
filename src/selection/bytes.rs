//! In a hex view the caret stands on a byte, and a selection is made of bytes
//! rather than of the digits, gaps and characters that show them.
use super::{PageMove, Point, Selection};
use crate::{
    document::{Row, Text},
    pages::{Cells, HEX_BYTES, printable},
};
use eframe::egui::{Key, Modifiers};
use std::{io, ops::Range};

// A short one reads as one number, also if it goes on in the next row.
const NUMBER: usize = 16;

fn start(page: usize) -> u64 {
    page as u64 * HEX_BYTES as u64
}

impl Selection {
    /// Where the reader began to select. None if it takes whole rows.
    pub fn cells(&self) -> Option<Cells> {
        Cells::of(start(self.anchor_page), self.anchor.1)
    }

    // Arrow keys go from byte to byte, whatever was selected before.
    pub(super) fn enter_bytes(&mut self) -> Cells {
        self.cells().unwrap_or_else(|| {
            let ends = [
                (self.anchor_page, &mut self.anchor),
                (self.head_page, &mut self.head),
            ];
            for (page, point) in ends {
                let byte = Cells::Digits.byte(start(page), point.1);
                point.1 = Cells::Digits.column(start(page), byte);
            }
            Cells::Digits
        })
    }

    /// The bytes of a row that are selected.
    pub fn bytes_in(&self, t: &Text, row: usize, side: usize) -> Option<Range<usize>> {
        let columns = self.range(t, row, side)?;
        let n = self.rows(t).get(row)?.line(side)?;
        let len = (t.bytes[side].len() - 16 * n).min(16);
        let Some(cells) = self.cells().filter(|_| self.whole.is_none()) else {
            return Some(0..len);
        };
        let byte = |column| cells.byte(start(t.page), column).min(len);
        let bytes = byte(columns.start)..byte(columns.end);
        (!bytes.is_empty()).then_some(bytes)
    }

    // One side of a row, with its length.
    fn row_bytes(&self, rows: &[Row], t: &Text, row: usize) -> Option<(usize, usize, usize)> {
        let row = rows.get(row)?;
        let side = self.pane.unwrap_or(row.side());
        let n = row.line(side)?;
        Some((side, n, (t.bytes[side].len() - 16 * n).min(16)))
    }

    /// Where the caret can be: on a byte, or after the last one of a row while
    /// selecting.
    pub(super) fn snap(&mut self, t: &Text, cells: Cells, selecting: bool) {
        let Some((.., len)) = self.row_bytes(self.rows(t), t, self.head.0) else {
            return;
        };
        let row = start(t.page);
        let last = if selecting { len } else { len - 1 };
        self.head.1 = cells.column(row, cells.byte(row, self.head.1).min(last));
    }

    pub(super) fn move_byte(&mut self, t: &Text, key: Key, mods: Modifiers) -> Option<PageMove> {
        let cells = self.enter_bytes();
        let row = start(t.page);
        let single = self.anchor_page == self.head_page;
        let rows = self.rows(t);
        let len = |i| self.row_bytes(rows, t, i).map(|(.., len)| len);
        let (i, column) = self.head;
        let back = matches!(key, Key::Home | Key::ArrowLeft);
        let mut next = self.head;
        let mut turn = None;
        // Groups of eight are set apart on screen.
        let step = if mods.command { 8 } else { 1 };
        let at = cells.byte(row, column);
        let end = len(i).unwrap_or(0);
        let last = |len: usize| if mods.shift { len } else { len - 1 };
        match key {
            Key::Home | Key::End => {
                let mut found = (0..rows.len()).filter(|&i| len(i).is_some());
                let edge = if back {
                    found.next()
                } else {
                    found.next_back()
                };
                next.0 = edge.filter(|_| mods.command).unwrap_or(i);
                let byte = if back { 0 } else { last(len(next.0)?) };
                next.1 = cells.column(row, byte);
            }
            _ if single && self.anchor != self.head && !mods.shift && !mods.command => {
                next = if back {
                    self.anchor.min(self.head)
                } else {
                    self.anchor.max(self.head)
                };
                let byte = cells.byte(row, next.1).min(last(len(next.0)?));
                next.1 = cells.column(row, byte);
            }
            _ if back => {
                if at > 0 {
                    next.1 = cells.column(row, (at - 1) / step * step);
                } else if let Some(i) = (0..i).rev().find(|&i| len(i).is_some()) {
                    next = (i, cells.column(row, (len(i)? - 1) / step * step));
                } else {
                    turn = Some(cells.column(start(t.page.saturating_sub(1)), 15 / step * step));
                }
            }
            _ => {
                let to = (at / step + 1) * step;
                if to < end || at < end && mods.shift {
                    next.1 = cells.column(row, to.min(end));
                } else {
                    // The end of a row is the start of the next.
                    let to = if at == end { step } else { 0 };
                    if let Some(i) = (i + 1..rows.len()).find(|&i| len(i).is_some()) {
                        next = (i, cells.column(row, to.min(last(len(i)?))));
                    } else {
                        turn = Some(cells.column(start(t.page + 1), to));
                    }
                }
            }
        }
        self.head = next;
        if !mods.shift {
            self.anchor = next;
            self.anchor_page = self.head_page;
        }
        turn.map(|column| PageMove {
            bottom: back,
            extend: mods.shift,
            column,
            extra: 0,
        })
    }

    /// A single byte as a selection of its own, or all of the text it is in.
    pub(super) fn byte(&self, t: &Text, at: Point, cells: Cells, text: bool) -> Self {
        let row = start(self.head_page);
        // Only the last page has a row that is shorter.
        let here = (self.head_page == t.page).then(|| self.row_bytes(self.rows(t), t, at.0));
        let len = here.flatten().map_or(16, |(.., len)| len);
        let byte = cells.byte(row, at.1).min(len - 1);
        let point = |(i, byte)| (i, cells.column(row, byte));
        let (mut from, mut to) = ((at.0, byte), (at.0, byte + 1));
        if text && cells == Cells::Characters && self.head_page == t.page {
            let rows = self.rows(t);
            let char_at = |(i, byte): (usize, usize)| {
                let (side, n, len) = self.row_bytes(rows, t, i)?;
                (byte < len && printable(t.bytes[side][16 * n + byte])).then_some((side, n))
            };
            // The next row on screen can be of the other version.
            let joined = |a: Point, b: Point| {
                let (Some((side, n)), Some((other, m))) = (char_at(a), char_at(b)) else {
                    return false;
                };
                side == other && (a.0 == b.0 || n + 1 == m)
            };
            loop {
                let before = match from {
                    (i, 0) if i > 0 => (i - 1, 15),
                    (_, 0) => break,
                    (i, byte) => (i, byte - 1),
                };
                if !joined(before, from) {
                    break;
                }
                from = before;
            }
            loop {
                let (next, last) = (to, (to.0, to.1 - 1));
                let next = if next.1 == 16 { (next.0 + 1, 0) } else { next };
                if !joined(last, next) {
                    break;
                }
                to = (next.0, next.1 + 1);
            }
        }
        Self {
            anchor: point(from),
            head: point(to),
            ..Self::caret(self.head_page, self.pane, at)
        }
    }

    /// The first byte that Shift+click goes on from.
    pub(super) fn first_byte(&self, t: &Text) -> Self {
        let mut s = *self;
        let cells = s.enter_bytes();
        let row = start(s.anchor_page);
        let backwards = (s.head_page, s.head) < (s.anchor_page, s.anchor);
        let byte = cells.byte(row, s.anchor.1);
        let byte = byte.saturating_sub(usize::from(backwards));
        let at = (s.anchor.0, cells.column(row, byte));
        s.head_page = s.anchor_page;
        s.byte(t, at, cells, false)
    }

    /// The version and the offsets of what is selected, or of the byte that the
    /// caret is on. Rows of both versions have none, as they don't follow each
    /// other.
    pub fn offsets<'a>(
        &self,
        page: impl Fn(usize) -> Option<&'a Text>,
    ) -> Option<(usize, Range<u64>)> {
        let point = |number: usize, (i, column): Point, last: bool| {
            let t = page(number)?;
            let (side, n, len) = self.row_bytes(self.rows(t), t, i)?;
            let cells = Cells::of(start(number), column);
            let byte = cells.map_or(if last { len } else { 0 }, |cells| {
                cells.byte(start(number), column).min(len)
            });
            Some((side, start(number) + (16 * n + byte) as u64))
        };
        if let Some(side) = self.whole {
            let book = page(self.head_page)?.book.as_ref()?;
            return Some((side, 0..book.bytes(side)?));
        }
        let ends = [(self.anchor_page, self.anchor), (self.head_page, self.head)];
        let [first, last] = [ends[0].min(ends[1]), ends[0].max(ends[1])];
        let (side, from) = point(first.0, first.1, false)?;
        if self.empty() {
            return Some((side, from..from + 1));
        }
        let (other, to) = point(last.0, last.1, true)?;
        // In between are only rows that this version has.
        let between = |number: usize| {
            let Some(t) = page(number) else {
                return true;
            };
            let from = if number == first.0 { first.1.0 } else { 0 };
            let rows = self.rows(t);
            let to = if number == last.0 {
                last.1.0 + 1
            } else {
                rows.len()
            };
            rows[from..to].iter().all(|row| row.line(side).is_some())
        };
        let one = side == other && from < to && between(first.0) && between(last.0);
        one.then_some((side, from..to))
    }

    /// What is selected on one page, as digits or as text.
    pub(super) fn write_bytes(
        &self,
        t: &Text,
        cells: Cells,
        out: &mut impl io::Write,
    ) -> io::Result<()> {
        let [a, b] = [self.anchor, self.head].map(|(i, column)| {
            let byte = cells.byte(start(t.page), column);
            16 * i + byte
        });
        let short = self.anchor_page == self.head_page && a.abs_diff(b) <= NUMBER;
        let first = (self.anchor_page, self.anchor).min((self.head_page, self.head));
        let rows = self.rows(t);
        for i in 0..rows.len() {
            let Some((side, n, _)) = self.row_bytes(rows, t, i) else {
                continue;
            };
            let Some(bytes) = self.bytes_in(t, i, side) else {
                continue;
            };
            let raw = &t.lines[side][n].raw;
            let text = &raw[cells.span(start(t.page), &bytes)];
            if cells == Cells::Characters {
                out.write_all(text.as_bytes())?;
                continue;
            }
            if (t.page, i) > (first.0, first.1.0) {
                out.write_all(if short { b" " } else { b"\n" })?;
            }
            out.write_all(text.replace("  ", " ").as_bytes())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{Comparison, Mode},
        pages::{Book, Source},
        wrap::Flow,
    };

    fn open(old: Option<&[u8]>, new: &[u8]) -> anyhow::Result<Text> {
        let mode = if old.is_some() {
            Mode::Compare
        } else {
            Mode::Current
        };
        let sources = [old, Some(new)].map(|data| Some(Source::bytes(data?.into())));
        let book = Book::new(
            sources,
            mode,
            Comparison::Exact,
            true,
            0,
            Default::default(),
        )?;
        book.page(0, || false)
    }

    fn caret(cells: Cells, row: usize, byte: usize) -> Selection {
        Selection::caret(0, None, (row, cells.column(0, byte)))
    }

    #[test]
    fn keys_move_from_byte_to_byte() -> anyhow::Result<()> {
        let t = open(None, &[7; 40])?;
        for cells in [Cells::Digits, Cells::Characters] {
            let mut s = caret(cells, 0, 14);
            let mut press = |key, mods| {
                s.move_key(&t, key, mods, (1, &Flow::default()), &mut None);
                let bytes = s.offsets(|_| Some(&t)).unwrap().1;
                (
                    bytes.start,
                    if s.empty() {
                        0
                    } else {
                        bytes.end - bytes.start
                    },
                )
            };
            let (none, shift, ctrl) = (Modifiers::NONE, Modifiers::SHIFT, Modifiers::COMMAND);
            for (key, mods, expected) in [
                (Key::ArrowRight, none, (15, 0)),
                (Key::ArrowRight, none, (16, 0)),
                (Key::ArrowLeft, none, (15, 0)),
                (Key::ArrowRight, shift, (15, 1)),
                (Key::ArrowRight, shift, (15, 2)),
                (Key::ArrowDown, shift, (15, 18)),
                (Key::ArrowLeft, none, (15, 0)),
                (Key::ArrowLeft, ctrl, (8, 0)),
                (Key::ArrowLeft, ctrl, (0, 0)),
                (Key::ArrowDown, none, (16, 0)),
                (Key::End, none, (31, 0)),
                // The last row is shorter.
                (Key::ArrowDown, none, (39, 0)),
                (Key::ArrowRight, none, (39, 0)),
                (Key::Home, shift, (32, 7)),
                (Key::Home, ctrl, (0, 0)),
                (Key::End, ctrl | shift, (0, 40)),
            ] {
                assert_eq!(press(key, mods), expected, "{cells:?} {key:?} {mods:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_copy_has_only_what_was_selected() -> anyhow::Result<()> {
        let data: Vec<_> = (b'A'..).take(40).collect();
        let t = open(None, &data)?;
        let between = |cells, from: (usize, usize), to: (usize, usize)| {
            let mut s = caret(cells, from.0, from.1);
            s.head = (to.0, cells.column(0, to.1));
            s.text(&t)
        };
        let digits = |from, to| between(Cells::Digits, from, to);
        assert_eq!(digits((0, 6), (0, 9)), "47 48 49");
        // Short enough to be one number.
        assert_eq!(digits((1, 2), (0, 14)), "4F 50 51 52");
        assert_eq!(digits((0, 14), (2, 1)).lines().count(), 3);
        let text = |from, to| between(Cells::Characters, from, to);
        assert_eq!(text((0, 14), (2, 1)), "OPQRSTUVWXYZ[\\]^_`a");
        let row = Selection::caret(0, None, (1, 12)).line();
        assert!(row.text(&t).starts_with("00000010  51 52"));
        Ok(())
    }

    #[test]
    fn a_double_click_takes_the_text_around_it() -> anyhow::Result<()> {
        let data = [&[0; 12][..], b"reads on\0more"].concat();
        let t = open(None, &data)?;
        let at = |cells: Cells, row, byte| {
            let s = caret(cells, row, byte);
            s.byte(&t, s.head, cells, true).text(&t)
        };
        assert_eq!(at(Cells::Characters, 1, 1), "reads on");
        assert_eq!(at(Cells::Characters, 1, 8), "more");
        assert_eq!(at(Cells::Characters, 0, 3), ".");
        assert_eq!(at(Cells::Digits, 1, 0), "73");
        Ok(())
    }

    #[test]
    fn rows_of_both_versions_have_no_offsets() -> anyhow::Result<()> {
        let old = [0; 48];
        let mut new = old;
        new[20] = 1;
        let t = open(Some(&old), &new)?;
        // The rows are 0, the old and the new 1, and 2.
        let offsets = |from, to| {
            let mut s = caret(Cells::Digits, from, 2);
            s.head = caret(Cells::Digits, to, 4).head;
            s.offsets(|_| Some(&t))
        };
        assert_eq!(offsets(1, 1), Some((0, 18..20)));
        assert_eq!(offsets(2, 3), Some((1, 18..36)));
        assert_eq!(offsets(0, 2), None);
        Ok(())
    }
}
