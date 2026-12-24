//! Background syntax coloring. Each published line is ready to paint.
use super::{Text, split_ending};
use crate::language::{Highlighter, Language};
use eframe::egui::Color32;
use std::sync::{Arc, OnceLock};

pub(crate) type Spans = Vec<(usize, Color32)>;

// Share a block at a time rather than allocating and counting references
// for every token or line. Only editable sources need lexer checkpoints.
const STEP: usize = 32;

#[derive(Default)]
struct Block {
    spans: [OnceLock<Spans>; STEP],
    after: OnceLock<Arc<Highlighter>>,
}
type Blocks = Arc<[OnceLock<Arc<Block>>]>;

pub struct Styles {
    language: Language,
    sides: [Blocks; 2],
    // Only the last set of blocks, never a chain of documents.
    resume: Option<Resume>,
}

struct Resume {
    start: usize,
    changed: std::ops::Range<usize>,
    shift: isize,
    pending: Spans,
    old: Blocks,
}

fn blocks(rows: usize) -> Blocks {
    (0..rows.div_ceil(STEP)).map(|_| OnceLock::new()).collect()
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

    // Autosave doesn't change the base. Share whole, already published blocks
    // of the current file up to the edit, even if a reader still has it open.
    pub(super) fn edited_styles(&self, data: &str) -> Option<Arc<Styles>> {
        let styles = self.styles.read().unwrap().clone()?;
        let old = &styles.sides[1];
        let lines = &self.lines[1];
        // Include the empty insertion row at EOF, just like allow_input.
        let len = data.bytes().filter(|&b| b == b'\n').count() + 1;
        let rows = data
            .split_inclusive('\n')
            .map(|s| split_ending(s).0)
            .chain((data.is_empty() || data.ends_with('\n')).then_some(""));
        let mut changed = rows.clone().enumerate();
        let (first, raw) = changed
            .find(|&(i, s)| lines.get(i).is_none_or(|line| line.raw != s))
            .unwrap_or((len, ""));
        let same = lines[first..]
            .iter()
            .rev()
            .zip(rows.rev())
            .take(len - first)
            .take_while(|(a, b)| a.raw == **b)
            .count();
        let start = (0..first / STEP)
            .rev()
            .find(|&i| state(old, i).is_some())
            .map_or(0, |i| i + 1);
        let right = blocks(len);
        for (to, from) in right.iter().zip(old.iter()).take(start) {
            let _ = to.set(from.get()?.clone());
        }
        let pending = if same + first < len
            && let Some(line) = lines.get(first)
        {
            styles.pending(first, &line.raw, raw)
        } else {
            vec![]
        };
        Some(Arc::new(Styles {
            language: styles.language,
            sides: [styles.sides[0].clone(), right],
            resume: Some(Resume {
                start,
                changed: first..len - same,
                shift: lines.len() as isize - len as isize,
                pending,
                old: old.clone(),
            }),
        }))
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
                sides: self.lines.each_ref().map(|side| blocks(side.len())),
                resume: None,
            });
            *self.styles.write().unwrap() = Some(styles.clone());
            styles
        });
        if styles.complete(self) {
            if styles.resume.is_none() {
                return;
            }
        } else if language == Language::JSON {
            for side in [1, 0] {
                if styles.ready(self, side) {
                    continue;
                }
                // A long line can start on an earlier page.
                let partial = self.position(side, 0).1 > 0;
                let mut lexer = crate::json::format::Lexer::starting(partial);
                let mut start = 0;
                for rows in self.lines[side].split_inclusive(|l| !l.ending.is_empty()) {
                    if cancel() {
                        return;
                    }
                    let end = start + rows.len();
                    lexer.highlight(rows, |i, spans| styles.store(side, start + i, spans));
                    if start / 256 != end / 256 {
                        repaint();
                    }
                    start = end;
                }
            }
        } else if let Some(edit) = &styles.resume {
            styles.rehighlight(self, edit, cancel, &repaint);
        } else {
            styles.highlight(self, cancel, &repaint);
        }
        // Drop the fallback as soon as both sides are exact. A frame
        // already using the previous version can still finish painting.
        if styles.resume.is_some() && styles.complete(self) {
            *self.styles.write().unwrap() = Some(Arc::new(Styles {
                language,
                sides: styles.sides.clone(),
                resume: None,
            }));
        }
        repaint();
    }
}

fn spans(blocks: &Blocks, n: usize) -> Option<&Spans> {
    blocks[n / STEP].get()?.spans[n % STEP].get()
}

fn state(blocks: &Blocks, i: usize) -> Option<&Arc<Highlighter>> {
    blocks[i].get()?.after.get()
}

impl Styles {
    // Let the token under the caret grow or shrink with the edit. The
    // worker replaces these temporary colors, including on multiline edits.
    fn pending(&self, n: usize, old: &str, raw: &str) -> Spans {
        let Some(spans) = self.get(1, n) else {
            return vec![];
        };
        let same = old
            .bytes()
            .zip(raw.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let delta = raw.len() as isize - old.len() as isize;
        let mut spans = spans.clone();
        for (end, _) in &mut spans {
            if *end >= same {
                *end = raw.floor_char_boundary(end.saturating_add_signed(delta).max(same));
            }
        }
        spans
    }

    pub fn get(&self, side: usize, n: usize) -> Option<&Spans> {
        spans(&self.sides[side], n).or_else(|| {
            // A repaint can race the syntax worker. Only fall back to matching
            // rows and the adjusted edit above, never use these for parsing.
            let edit = self.resume.as_ref().filter(|_| side == 1)?;
            if edit.changed.contains(&n) {
                return (n == edit.changed.start).then_some(&edit.pending);
            }
            let old = if n < edit.changed.start {
                n
            } else {
                n.saturating_add_signed(edit.shift)
            };
            spans(&edit.old, old)
        })
    }
    fn store(&self, side: usize, n: usize, spans: Spans) {
        let block = self.sides[side][n / STEP].get_or_init(Arc::default);
        let _ = block.spans[n % STEP].set(spans);
    }
    fn ready(&self, text: &Text, side: usize) -> bool {
        text.lines[side]
            .len()
            .checked_sub(1)
            .is_none_or(|n| spans(&self.sides[side], n).is_some())
    }
    pub fn complete(&self, text: &Text) -> bool {
        self.ready(text, 0) && self.ready(text, 1)
    }
    fn checkpoint(&self, n: usize, lexer: &Highlighter) {
        if (n + 1).is_multiple_of(STEP) && lexer.can_cache() {
            let blocks = &self.sides[1];
            let i = n / STEP;
            let previous = i.checked_sub(1).and_then(|j| state(blocks, j));
            let saved = match previous {
                Some(prev) if **prev == *lexer => prev.clone(),
                _ => Arc::new(lexer.clone()),
            };
            let _ = blocks[i].get().unwrap().after.set(saved);
        }
    }

    fn rehighlight(
        &self,
        text: &Text,
        edit: &Resume,
        cancel: impl Fn() -> bool,
        repaint: impl Fn(),
    ) {
        let mut buf = String::new();
        let [left, right] = &text.lines;
        let blocks = &self.sides[1];
        let start = edit.start * STEP;
        let mut current = match edit.start.checked_sub(1).and_then(|i| state(blocks, i)) {
            Some(saved) => (**saved).clone(),
            None => Highlighter::new(self.language),
        };
        for (i, line) in right.iter().enumerate().skip(start) {
            if cancel() {
                return;
            }
            self.store(1, i, current.spans(&line.raw, &mut buf));
            self.checkpoint(i, &current);
            // Even matching rows can change color if an earlier edit
            // opened a comment or string. Wait for the states to agree.
            if (i + 1).is_multiple_of(STEP)
                && edit.shift == 0
                && i + 1 >= edit.changed.end
                && spans(&edit.old, right.len() - 1).is_some()
                && state(&edit.old, i / STEP).is_some_and(|s| **s == current)
            {
                for (to, from) in blocks.iter().zip(edit.old.iter()).skip(i / STEP + 1) {
                    let _ = to.set(from.get().unwrap().clone());
                }
                break;
            }
            if (i - start) % 256 == STEP - 1 {
                repaint();
            }
        }
        // The first keystroke can interrupt the initial pass.
        if !self.ready(text, 0) {
            repaint();
            let mut lexer = Highlighter::new(self.language);
            for (i, line) in left.iter().enumerate() {
                if cancel() {
                    return;
                }
                self.store(0, i, lexer.spans(&line.raw, &mut buf));
            }
        }
    }

    fn highlight(&self, text: &Text, cancel: impl Fn() -> bool, repaint: impl Fn()) {
        let mut buf = String::new();
        let [left, right] = &text.lines;
        // On first load, only fork the lexer when the two sides differ.
        let mut current = Highlighter::new(self.language);
        let mut previous = None;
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
                self.store(0, a, spans.clone());
                self.store(1, b, spans);
            } else {
                if !left.is_empty() {
                    let old = previous.get_or_insert_with(|| current.clone());
                    if let Some(a) = row.a {
                        self.store(0, a, old.spans(&left[a].raw, &mut buf));
                    }
                }
                if let Some(b) = row.b {
                    self.store(1, b, current.spans(&right[b].raw, &mut buf));
                }
            }
            if text.editable
                && let Some(n) = row.b
            {
                self.checkpoint(n, &current);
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
