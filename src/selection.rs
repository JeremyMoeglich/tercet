use crate::document::{Row, Text};
use eframe::egui::{Key, Modifiers};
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
    pub fn caret(pane: Option<usize>, point: Point) -> Self {
        Self {
            pane,
            head: point,
            anchor: point,
            dragging: false,
        }
    }

    pub fn move_key(
        &mut self,
        t: &Text,
        rows: &[Row],
        key: Key,
        mods: Modifiers,
        height: usize,
        preferred: &mut Option<usize>,
    ) -> i8 {
        let line = |row: usize| {
            let r = rows.get(row)?;
            let side = self.pane.unwrap_or(usize::from(r.b.is_some()));
            Some(t.lines[side][[r.a, r.b][side]?].raw.as_str())
        };
        let (row, col) = self.head;
        let raw = line(row).unwrap_or_default();
        let col = col.min(columns(raw));
        let byte = byte_at(raw, col);
        let mut next = (row, col);
        let mut turn = 0;
        let vertical = matches!(
            key,
            Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
        );
        if !vertical {
            *preferred = None;
        }
        let back = matches!(key, Key::Home | Key::PageUp | Key::ArrowUp | Key::ArrowLeft);
        let mut advance = |from: usize, count: usize| {
            let mut at = from;
            for _ in 0..count {
                let found = if back {
                    (0..at).rev().find(|&i| line(i).is_some())
                } else {
                    (at + 1..rows.len()).find(|&i| line(i).is_some())
                };
                if let Some(i) = found {
                    at = i;
                } else {
                    if at == from {
                        turn = if back { -1 } else { 1 };
                    }
                    break;
                }
            }
            at
        };
        match key {
            Key::Home | Key::End => {
                if mods.command {
                    next.0 = if back {
                        (0..rows.len()).find(|&i| line(i).is_some())
                    } else {
                        (0..rows.len()).rev().find(|&i| line(i).is_some())
                    }
                    .unwrap_or(row);
                }
                next.1 = if back {
                    0
                } else {
                    columns(line(next.0).unwrap_or_default())
                };
            }
            Key::ArrowLeft | Key::ArrowRight
                if self.anchor != self.head && !mods.shift && !mods.command =>
            {
                next = if back {
                    self.anchor.min(self.head)
                } else {
                    self.anchor.max(self.head)
                };
            }
            Key::ArrowLeft | Key::ArrowRight => {
                let word = |c: char| c.is_alphanumeric() || c == '_';
                if back && byte > 0 {
                    let before = &raw[..byte];
                    let prefix = if mods.command {
                        before.trim_end_matches(|c| !word(c)).trim_end_matches(word)
                    } else {
                        &before[..before.char_indices().next_back().unwrap().0]
                    };
                    next.1 = columns(prefix);
                } else if !back && byte < raw.len() {
                    let after = &raw[byte..];
                    let rest = if mods.command {
                        after
                            .trim_start_matches(word)
                            .trim_start_matches(|c| !word(c))
                    } else {
                        &after[after.chars().next().unwrap().len_utf8()..]
                    };
                    next.1 = columns(&raw[..raw.len() - rest.len()]);
                } else {
                    next.0 = advance(row, 1);
                    if next.0 != row {
                        next.1 = if back {
                            columns(line(next.0).unwrap())
                        } else {
                            0
                        };
                    }
                }
            }
            _ if vertical => {
                let distance = if matches!(key, Key::PageUp | Key::PageDown) {
                    height.max(1)
                } else {
                    1
                };
                next.0 = advance(row, distance);
                let goal = *preferred.get_or_insert(col);
                let raw = line(next.0).unwrap_or_default();
                next.1 = columns(&raw[..byte_at(raw, goal)]);
            }
            _ => {}
        }
        self.head = next;
        if !mods.shift {
            self.anchor = next;
        }
        turn
    }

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

#[test]
fn keyboard_skips_split_gaps_and_keeps_visual_column() {
    let t = Text::new("one\n\tβeta\nend", "one\n\tβeta\nadded\nend", "rs");
    let mut s = Selection::caret(Some(0), (1, 0));
    let mut col = None;
    s.move_key(&t, &t.split, Key::ArrowRight, Modifiers::NONE, 10, &mut col);
    assert_eq!(s.head, (1, 4));
    s.move_key(
        &t,
        &t.split,
        Key::ArrowRight,
        Modifiers::SHIFT,
        10,
        &mut col,
    );
    assert_eq!(s.text(&t, &t.split), "β");
    s.move_key(&t, &t.split, Key::ArrowDown, Modifiers::NONE, 10, &mut col);
    assert_eq!(s.head, (3, 3));
    s.move_key(&t, &t.split, Key::ArrowUp, Modifiers::NONE, 10, &mut col);
    assert_eq!(s.head, (1, 5));
}
