use crate::document::{Row, Text};
use std::ops::Range;

// Columns use the galley's character indices, including four spaces per tab.
// Keep the original text for the clipboard and for language server positions.
pub fn columns(s: &str) -> usize {
    s.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

fn byte_at(s: &str, column: usize) -> usize {
    let mut x = 0;
    for (byte, c) in s.char_indices() {
        let w = if c == '\t' { 4 } else { 1 };
        if column < x + w {
            return if w == 4 && column >= x + 2 {
                byte + 1
            } else {
                byte
            };
        }
        x += w;
    }
    s.len()
}

type Point = (usize, usize);

pub struct Selection {
    // Unified view follows the displayed rows. Split view stays in one pane.
    pub pane: Option<usize>,
    pub anchor: Point,
    pub head: Point,
    pub dragging: bool,
}
impl Selection {
    pub fn start(pane: Option<usize>, point: Point) -> Self {
        Self {
            pane,
            anchor: point,
            head: point,
            dragging: true,
        }
    }
    pub fn word(&mut self, raw: &str) {
        let byte = byte_at(raw, self.head.1);
        let ident = |c: char| c.is_alphanumeric() || c == '_';
        let Some(ch) = raw[byte..].chars().next() else {
            return;
        };
        let (a, b) = if ident(ch) {
            (
                raw[..byte].trim_end_matches(ident).len(),
                raw.len() - raw[byte..].trim_start_matches(ident).len(),
            )
        } else {
            (byte, byte + ch.len_utf8())
        };
        self.anchor.1 = columns(&raw[..a]);
        self.head.1 = columns(&raw[..b]);
    }
    pub fn range(&self, row: usize, side: usize) -> Option<Range<usize>> {
        let (a, b) = (self.anchor.min(self.head), self.anchor.max(self.head));
        if self.pane.is_some_and(|s| s != side) || row < a.0 || row > b.0 || a == b {
            return None;
        }
        let start = if row == a.0 { a.1 } else { 0 };
        let end = if row == b.0 { b.1 } else { usize::MAX };
        Some(start..end)
    }
    pub fn text(&self, t: &Text, rows: &[Row]) -> String {
        let mut text = String::new();
        let mut first = true;
        let start = self.anchor.0.min(self.head.0);
        let end = self.anchor.0.max(self.head.0);
        for (i, row) in rows.iter().enumerate().take(end + 1).skip(start) {
            let side = self.pane.unwrap_or(usize::from(row.b.is_some()));
            let Some(n) = [row.a, row.b][side] else {
                continue;
            };
            let Some(range) = self.range(i, side) else {
                continue;
            };
            let s = &t.lines[side][n].raw;
            if !first {
                text.push('\n');
            }
            first = false;
            let a = if range.start == 0 {
                0
            } else {
                byte_at(s, range.start)
            };
            let b = if range.end == usize::MAX {
                s.len()
            } else {
                byte_at(s, range.end)
            };
            text.push_str(&s[a..b]);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backwards_drag_skips_alignment_gaps_and_preserves_tabs() {
        let t = Text::new("one\n\tβeta\nend", "one\n\tβeta\nadded\nend", "rs");
        let s = Selection {
            pane: Some(0),
            anchor: (3, 2),
            head: (0, 1),
            dragging: false,
        };
        assert_eq!(s.text(&t, &t.split), "ne\n\tβeta\nen");
        let mut s = Selection::start(None, (1, 5));
        s.word("\tβeta");
        assert_eq!(s.text(&t, &t.unified), "βeta");
        assert_eq!(s.range(1, 1), Some(4..8));
    }
}
