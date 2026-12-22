//! Background syntax coloring. Each published line is ready to paint.
use super::Text;
use crate::language::{Highlighter, Language};
use eframe::egui::Color32;
use std::sync::{Arc, OnceLock};

pub(crate) type Spans = Vec<(usize, Color32)>;
pub struct Styles {
    language: Language,
    pub lines: [Vec<OnceLock<Spans>>; 2],
}

impl Text {
    pub fn styles(&self, language: Language) -> Option<Arc<Styles>> {
        self.styles
            .read()
            .unwrap()
            .as_ref()
            .filter(|s| s.language == language)
            .cloned()
    }

    // Only the syntax worker writes spans. Readers can finish a frame with
    // the old set while a new language starts on the same diff and lines.
    pub fn colorize(&self, language: Language, cancel: impl Fn() -> bool, repaint: impl Fn()) {
        if language == Language::PLAIN || self.book.as_ref().is_some_and(|b| b.hex) || cancel() {
            return;
        }
        let styles = self.styles(language).unwrap_or_else(|| {
            let styles = Arc::new(Styles {
                language,
                lines: self
                    .lines
                    .each_ref()
                    .map(|side| (0..side.len()).map(|_| OnceLock::new()).collect()),
            });
            *self.styles.write().unwrap() = Some(styles.clone());
            styles
        });
        if styles
            .lines
            .iter()
            .all(|lines| lines.last().is_none_or(|l| l.get().is_some()))
        {
            return;
        }
        if language == Language::JSON {
            for side in [1, 0] {
                let mut lexer = crate::json::format::Lexer::default();
                let mut start = 0;
                for rows in self.lines[side].split_inclusive(|l| !l.ending.is_empty()) {
                    if cancel() {
                        return;
                    }
                    let end = start + rows.len();
                    lexer.highlight(rows, &styles.lines[side][start..end]);
                    if start / 256 != end / 256 {
                        repaint();
                    }
                    start = end;
                }
            }
        } else {
            styles.highlight(self, cancel, &repaint);
        }
        repaint();
    }
}

impl Styles {
    fn highlight(&self, text: &Text, cancel: impl Fn() -> bool, repaint: impl Fn()) {
        // Use the unified diff as a merge of both token streams. They only
        // fork when the text differs. An opening quote or comment can keep
        // them apart for many lines, even where the source is identical.
        let mut current = Highlighter::new(self.language);
        let mut previous = None;
        let mut buf = String::new();
        let [left, right] = &text.lines;
        for (i, row) in text.unified.iter().enumerate() {
            if cancel() {
                return;
            }
            if let (Some(a), Some(b)) = (row.a, row.b)
                && left[a].raw == right[b].raw
                && previous.as_ref().is_none_or(|old| *old == current)
            {
                previous = None;
                let spans = current.spans(&right[b].raw, &mut buf);
                let _ = self.lines[0][a].set(spans.clone());
                let _ = self.lines[1][b].set(spans);
            } else {
                if !left.is_empty() {
                    let old = previous.get_or_insert_with(|| current.clone());
                    if let Some(a) = row.a {
                        let _ = self.lines[0][a].set(old.spans(&left[a].raw, &mut buf));
                    }
                }
                if let Some(b) = row.b {
                    let _ = self.lines[1][b].set(current.spans(&right[b].raw, &mut buf));
                }
            }
            if i % 256 == 63 {
                repaint();
            }
        }
    }
}

impl Highlighter {
    fn spans(&mut self, raw: &str, buf: &mut String) -> Spans {
        buf.clear();
        // Keep regex work bounded on generated lines. Let delimiters at
        // either end update multiline state without guessing middle colors.
        if raw.len() >= 3000 {
            buf.push_str(&raw[..raw.floor_char_boundary(128)]);
            buf.push(' ');
            buf.push_str(&raw[raw.ceil_char_boundary(raw.len() - 128)..]);
            buf.push('\n');
            self.line(buf, |_, _| {});
            return vec![];
        }
        buf.push_str(raw);
        buf.push('\n');
        let mut spans = vec![];
        let mut len = 0;
        self.line(buf, |part, color| {
            len += part.len();
            if let Some((end, previous)) = spans.last_mut()
                && (*previous == color || part.trim().is_empty())
            {
                *end = len;
            } else {
                spans.push((len, color));
            }
        });
        spans
    }
}
