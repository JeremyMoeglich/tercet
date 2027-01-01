//! Background syntax coloring. Each published line is ready to paint.
use super::{Text, split_ending};
use crate::{
    language::{Highlighter, Language},
    pages::terminal::SharedInks,
};
use eframe::egui::Color32;
use imara_diff::Hunk;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

pub type Spans = Vec<(usize, Color32)>;

// Share a block at a time rather than allocating and counting references
// for every token or line.
const STEP: usize = 32;

#[derive(Default)]
struct Block {
    spans: [OnceLock<Spans>; STEP],
    // The lexer after one of these rows. Lines inserted above move the
    // rows across blocks, so the checkpoint isn't always the last one.
    state: OnceLock<(usize, Arc<Highlighter>)>,
}
type Blocks = Arc<[OnceLock<Arc<Block>>]>;

pub struct Styles {
    language: Language,
    sides: [Blocks; 2],
    // Only while the worker is still coloring.
    draft: Option<[Draft; 2]>,
    // Until when a frame waits for the colors of the rows it shows, so a
    // new file doesn't appear without any first.
    patience: Option<Instant>,
}

struct Draft {
    source: Source,
    // Colors for rows the worker hasn't reached yet, where the source has
    // none or the reader already saw newer ones. Never used for parsing.
    guess: Blocks,
    wanted: AtomicUsize,
}

// Where each row had the same text before: in the document this one
// replaces, or on the other side of a new comparison. Never a chain.
struct Source {
    rows: Vec<Option<usize>>,
    blocks: Blocks,
    // Every row of that text has its colors.
    finished: bool,
}

fn blocks(rows: usize) -> Blocks {
    (0..rows.div_ceil(STEP)).map(|_| OnceLock::new()).collect()
}

fn spans(blocks: &Blocks, n: usize) -> Option<&Spans> {
    blocks[n / STEP].get()?.spans[n % STEP].get()
}

fn store(blocks: &Blocks, n: usize, spans: Spans) {
    let block = blocks[n / STEP].get_or_init(Arc::default);
    let _ = block.spans[n % STEP].set(spans);
}

fn state(blocks: &Blocks, n: usize) -> Option<&Arc<Highlighter>> {
    let (row, state) = blocks[n / STEP].get()?.state.get()?;
    (*row == n % STEP).then_some(state)
}

fn save(blocks: &Blocks, n: usize, lexer: &Arc<Highlighter>) {
    let block = blocks[n / STEP].get_or_init(Arc::default);
    let _ = block.state.set((n % STEP, lexer.clone()));
}

// The colors of a line for what it was edited into.
fn stretch(spans: &Spans, old: &str, new: &str) -> Spans {
    let same = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let delta = new.len() as isize - old.len() as isize;
    let mut spans = spans.clone();
    for (end, _) in spans.iter_mut().filter(|(end, _)| *end >= same) {
        *end = new.floor_char_boundary(end.saturating_add_signed(delta).max(same));
    }
    spans
}

impl Text {
    pub fn styles(&self, language: Language) -> Option<Arc<Styles>> {
        self.styles
            .read()
            .unwrap()
            .as_ref()
            .filter(|s| s.language == language || self.is_hex())
            .cloned()
    }

    /// Whether the worker has anything to do. Afterwards a frame can say
    /// which rows it shows, even before the worker gets to this text.
    pub fn start_coloring(&self, language: Language) -> bool {
        if language == Language::PLAIN || self.is_hex() {
            return false;
        }
        if let Some(styles) = self.styles(language) {
            return !styles.complete();
        }
        let sides = self.lines.each_ref().map(|side| blocks(side.len()));
        // Most of a comparison is the same text twice.
        let mut rows = [
            vec![None; self.lines[0].len()],
            vec![None; self.lines[1].len()],
        ];
        for row in &self.unified {
            if let (Some(a), Some(b)) = (row.a, row.b)
                && self.lines[0][a].raw == self.lines[1][b].raw
            {
                rows[0][a] = Some(b);
            }
        }
        let draft = Some(rows.map(|rows| {
            Draft::new(Source {
                rows,
                blocks: sides[1].clone(),
                finished: false,
            })
        }));
        *self.styles.write().unwrap() = Some(Arc::new(Styles {
            language,
            sides,
            draft,
            patience: Some(Instant::now() + Duration::from_millis(25)),
        }));
        true
    }

    /// Terminal output brings its own colors. Take them from the byte where
    /// each side starts.
    pub fn color(&mut self, inks: [Option<(SharedInks, u64)>; 2]) {
        let mut sides = [vec![], vec![]];
        for (side, inks) in inks.into_iter().enumerate() {
            if let Some((inks, start)) = inks {
                sides[side] = inks.lock().unwrap().spans(start, &self.lines[side]);
            }
        }
        self.ink(sides);
    }

    /// Take the colors of every line from whoever wrote it.
    pub fn ink(&mut self, sides: [Vec<Spans>; 2]) {
        let styles = Styles {
            language: Language::TERMINAL,
            sides: self.lines.each_ref().map(|lines| blocks(lines.len())),
            draft: None,
            patience: None,
        };
        for (side, lines) in sides.into_iter().enumerate() {
            for (n, spans) in lines.into_iter().enumerate() {
                store(&styles.sides[side], n, spans);
            }
        }
        *self.styles.get_mut().unwrap() = Some(styles.into());
    }

    fn raw(&self) -> [Vec<&str>; 2] {
        self.lines
            .each_ref()
            .map(|lines| lines.iter().map(|l| l.raw.as_str()).collect())
    }

    /// Keep the colors of this text in the one it turns into, before the
    /// old lines are gone. Autosave doesn't change the base.
    pub(super) fn edited_styles(&self, data: &str) -> Option<Arc<Styles>> {
        let styles = self.styles.read().unwrap().clone()?;
        let [base, before] = self.raw();
        let mut after: Vec<_> = data
            .split_inclusive('\n')
            .map(|s| split_ending(s).0)
            .collect();
        // Include the empty insertion row at EOF, just like allow_input.
        if data.is_empty() || data.ends_with('\n') {
            after.push("");
        }
        let edits = [vec![], crate::diff::changes(&before, &after)];
        Some(Arc::new(styles.carry(self, [base, after], &edits)))
    }

    /// Keep the colors of a file that another program just wrote.
    pub(crate) fn keep_colors(&self, old: &Text, edits: &[Vec<Hunk>; 2]) {
        let Some(styles) = old.styles.read().unwrap().clone() else {
            return;
        };
        self.styles
            .write()
            .unwrap()
            .get_or_insert_with(|| Arc::new(styles.carry(old, self.raw(), edits)));
    }

    // Only the syntax worker writes spans. Readers can finish a frame with
    // the old set while a new language starts on the same diff and lines.
    pub fn colorize(&self, language: Language, cancel: impl Fn() -> bool, repaint: impl Fn()) {
        if cancel() || !self.start_coloring(language) {
            return;
        }
        let Some(styles) = self.styles(language) else {
            return;
        };
        for side in [1, 0] {
            let done = if language == Language::JSON {
                styles.json(self, side, &cancel, &repaint)
            } else {
                styles.lex(self, side, &cancel, &repaint)
            };
            if !done {
                return;
            }
        }
        // Drop the fallbacks as soon as both sides are exact. A frame
        // already using the previous version can still finish painting.
        *self.styles.write().unwrap() = Some(Arc::new(Styles {
            language,
            sides: styles.sides.clone(),
            draft: None,
            patience: None,
        }));
        repaint();
    }
}

impl Draft {
    fn new(source: Source) -> Self {
        Self {
            guess: blocks(source.rows.len()),
            wanted: AtomicUsize::new(usize::MAX),
            source,
        }
    }
}

impl Source {
    fn spans(&self, n: usize) -> Option<&Spans> {
        spans(&self.blocks, self.rows[n]?)
    }

    // Once the lexer is in the state it had before the same row, what
    // follows has the same colors until the next edit. The lexer can only
    // go on from a checkpoint, so stop at the last one.
    fn resume(
        &self,
        n: usize,
        lexer: &Highlighter,
    ) -> Option<(usize, usize, Option<&Highlighter>)> {
        let from = self.rows[n]?;
        let agrees = match from.checked_sub(1) {
            Some(before) => **state(&self.blocks, before)? == *lexer,
            None => n == 0,
        };
        if !agrees {
            return None;
        }
        let same = self.rows[n..]
            .iter()
            .zip(from..)
            .take_while(|&(row, from)| *row == Some(from) && spans(&self.blocks, from).is_some())
            .count();
        if n + same == self.rows.len() {
            Some((from, same, None))
        } else {
            (1..=same)
                .rev()
                .find_map(|len| Some((from, len, Some(&**state(&self.blocks, from + len - 1)?))))
        }
    }
}

impl Styles {
    fn carry(&self, old: &Text, new: [Vec<&str>; 2], edits: &[Vec<Hunk>; 2]) -> Self {
        let draft = [0, 1].map(|side| {
            let (before, after, edits) = (&old.lines[side], &new[side], &edits[side]);
            // Another edit can arrive before the worker is done with the
            // last one. Go on from the same finished version then, so only
            // the lines edited since are lexed again.
            let earlier = self.draft.as_ref().map(|draft| &draft[side].source);
            let finished = earlier.filter(|source| source.finished);
            let mut draft = Draft::new(Source {
                rows: vec![None; after.len()],
                blocks: finished.map_or(&self.sides[side], |s| &s.blocks).clone(),
                finished: self.complete() || finished.is_some(),
            });
            let mut next = edits.iter().peekable();
            let mut from = 0;
            for (n, raw) in after.iter().enumerate() {
                while let Some(edit) = next.next_if(|e| e.after.end as usize <= n) {
                    from = edit.before.end as usize + n - edit.after.end as usize;
                }
                if next.peek().is_some_and(|e| e.after.start as usize <= n) {
                    continue;
                }
                from += 1;
                // The alignment can ignore indentation.
                if before.get(from - 1).is_none_or(|l| l.raw != *raw) {
                    continue;
                }
                let source = &mut draft.source;
                source.rows[n] = finished.map_or(Some(from - 1), |s| s.rows[from - 1]);
                let shown = self.get(side, from - 1);
                if let Some(spans) = shown.filter(|_| shown != source.spans(n)) {
                    store(&draft.guess, n, spans.clone());
                }
            }
            // Let the token under the caret grow or shrink with the edit.
            for edit in edits.iter().filter(|e| !e.after.is_empty()) {
                let (from, to) = (edit.before.start as usize, edit.after.start as usize);
                if !edit.before.is_empty()
                    && let Some(spans) = self.get(side, from)
                {
                    let spans = stretch(spans, &before[from].raw, after[to]);
                    store(&draft.guess, to, spans);
                }
            }
            draft
        });
        Self {
            language: self.language,
            sides: new.map(|rows| blocks(rows.len())),
            draft: Some(draft),
            patience: None,
        }
    }

    pub fn get(&self, side: usize, n: usize) -> Option<&Spans> {
        spans(&self.sides[side], n).or_else(|| {
            let draft = &self.draft.as_ref()?[side];
            spans(&draft.guess, n).or_else(|| draft.source.spans(n))
        })
    }

    /// The colors of a row on screen. The worker turns to it if it has none.
    pub fn show(&self, side: usize, n: usize) -> Option<&Spans> {
        loop {
            let spans = self.get(side, n);
            let Some(draft) = self.draft.as_ref().filter(|_| spans.is_none()) else {
                return spans;
            };
            draft[side].wanted.fetch_min(n, Relaxed);
            if self.patience.is_none_or(|until| Instant::now() >= until) {
                return None;
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    pub fn complete(&self) -> bool {
        self.draft.is_none()
    }

    fn lex(&self, text: &Text, side: usize, cancel: impl Fn() -> bool, repaint: impl Fn()) -> bool {
        let Some(draft) = &self.draft else {
            return true;
        };
        let (blocks, source) = (&self.sides[side], &draft[side].source);
        let lines = &text.lines[side];
        let mut buf = String::new();
        let mut lexer = Highlighter::new(self.language);
        let mut saved = Arc::new(lexer.clone());
        let mut n = 0;
        while n < lines.len() {
            if cancel() {
                return false;
            }
            if let Some((mut from, len, state)) = source.resume(n, &lexer) {
                let end = n + len;
                while n < end {
                    if n.is_multiple_of(STEP)
                        && from.is_multiple_of(STEP)
                        && n + STEP <= end
                        && let Some(block) = source.blocks[from / STEP].get()
                        && blocks[n / STEP].set(block.clone()).is_ok()
                    {
                        n += STEP;
                        from += STEP;
                        continue;
                    }
                    store(blocks, n, spans(&source.blocks, from).unwrap().clone());
                    if let Some(lexer) = self::state(&source.blocks, from) {
                        save(blocks, n, lexer);
                    }
                    n += 1;
                    from += 1;
                }
                if let Some(state) = state {
                    lexer = state.clone();
                }
                continue;
            }
            for (other, waiting) in draft.iter().enumerate() {
                let row = waiting.wanted.swap(usize::MAX, Relaxed);
                // The rows just ahead are as quick to get right.
                if row != usize::MAX && (other != side || row > n + STEP) {
                    self.guess(text, other, row, &mut buf);
                    repaint();
                }
            }
            store(blocks, n, lexer.spans(&lines[n].raw, &mut buf));
            n += 1;
            if n.is_multiple_of(STEP) && lexer.can_cache() {
                if *saved != lexer {
                    saved = Arc::new(lexer.clone());
                }
                save(blocks, n - 1, &saved);
            }
            if n % (8 * STEP) == 2 * STEP {
                repaint();
            }
        }
        true
    }

    // Lex a screenful out of order. The lines it is nested in, by their
    // indentation, are nearly always enough to know where it starts.
    fn guess(&self, text: &Text, side: usize, row: usize, buf: &mut String) {
        let Some(draft) = &self.draft else { return };
        let lines = &text.lines[side];
        let end = lines.len().min(row + 2 * STEP);
        let indent = |raw: &str| {
            let code = raw.trim_start();
            (!code.is_empty()).then(|| raw.len() - code.len())
        };
        let mut depth = lines[row..end]
            .iter()
            .find_map(|l| indent(&l.raw))
            .unwrap_or(0);
        let mut outer = vec![];
        for line in lines[..row].iter().rev() {
            if depth == 0 {
                break;
            }
            if let Some(indent) = indent(&line.raw).filter(|&i| i < depth) {
                depth = indent;
                outer.push(&line.raw);
            }
        }
        // The first line of an RPG or PHP file can decide what the others are.
        if let Some(first) = lines[..row].first().map(|l| &l.raw)
            && (first.starts_with("**") || first.starts_with("<?"))
            && !outer.last().is_some_and(|&l| std::ptr::eq(l, first))
        {
            outer.push(first);
        }
        let mut lexer = Highlighter::new(self.language);
        for raw in outer.into_iter().rev() {
            lexer.spans(raw, buf);
        }
        for (n, line) in lines.iter().enumerate().take(end).skip(row) {
            let spans = lexer.spans(&line.raw, buf);
            if self.get(side, n).is_none() {
                store(&draft[side].guess, n, spans);
            }
        }
    }

    fn json(
        &self,
        text: &Text,
        side: usize,
        cancel: impl Fn() -> bool,
        repaint: impl Fn(),
    ) -> bool {
        // A long line can start on an earlier page.
        let partial = text.position(side, 0).1 > 0;
        let mut lexer = crate::json::format::Lexer::starting(partial);
        let mut start = 0;
        for rows in text.lines[side].split_inclusive(|l| !l.ending.is_empty()) {
            if cancel() {
                return false;
            }
            let end = start + rows.len();
            lexer.highlight(rows, |i, spans| store(&self.sides[side], start + i, spans));
            if start / 256 != end / 256 {
                repaint();
            }
            start = end;
        }
        true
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

#[cfg(test)]
mod tests {
    use super::super::Mode;
    use super::*;
    use std::cell::Cell;

    const RUST: Language = Language("Rust");

    fn code(rows: std::ops::Range<usize>) -> String {
        rows.map(|n| format!("fn f{n}() {{\n    let s = \"{n}\";\n}}\n"))
            .collect()
    }

    fn colored(old: &str, new: &str) -> Text {
        let mut text = Text::new(old, new, "rs");
        text.allow_input(Mode::Compare);
        text.colorize(RUST, || false, || {});
        text
    }

    // Sharing colors, between the sides or with an earlier version, must
    // give what lexing each side on its own does.
    fn assert_exact(text: &Text) {
        let styles = text.styles(RUST).unwrap();
        assert!(styles.complete());
        for (side, lines) in text.lines.iter().enumerate() {
            let mut lexer = Highlighter::new(RUST);
            for (n, line) in lines.iter().enumerate() {
                let spans = lexer.spans(&line.raw, &mut String::new());
                assert_eq!(styles.get(side, n), Some(&spans), "side {side}, row {n}");
            }
        }
    }

    #[test]
    fn colors_survive_edits_and_match_a_fresh_start() {
        let base = code(0..200);
        let all = |new: &str| {
            let old = colored(&base, &base);
            // Typing in Tercet, and the same write by another program.
            let typed = Arc::new(colored(&base, &base)).edited(new, Mode::Compare, false, 1);
            let mut loaded = Text::new(&base, new, "rs");
            loaded.allow_input(Mode::Compare);
            let hunks = crate::track::edits(&old.lines[1], &loaded.lines[1]);
            loaded.keep_colors(&old, &[vec![], hunks]);
            for text in [typed, loaded] {
                let before = text.styles(RUST).unwrap();
                let last = text.lines[1].len() - 2;
                for row in [last / 2, last] {
                    assert!(before.get(1, row).is_some_and(|s| !s.is_empty()));
                }
                text.colorize(RUST, || false, || {});
                assert_exact(&text);
            }
        };
        let line = |n: usize| format!("    let s = \"{n}\";\n");
        all(&base.replace(&line(20), "\n\n"));
        all(&base.replace(&line(20), ""));
        all(&base
            .replace(&line(20), "/*\n")
            .replace(&line(150), "*/\n\n"));
        all(&base.replace(&line(20), "\tlet s = \"20\";\n"));
        all(&format!(
            "{}{}",
            code(300..340),
            base.replace(&line(99), "// end\n")
        ));
    }

    #[test]
    fn edits_only_color_their_surroundings_again() {
        let base = code(0..2000);
        let mut text = Arc::new(colored(&base, &base));
        let mut data = base.clone();
        // The next key can arrive before the last one has its colors.
        for i in 0..40 {
            data.insert(
                data.find("f9()").unwrap(),
                if i % 8 == 0 { '\n' } else { 'x' },
            );
            text = Arc::new(text.edited(&data, Mode::Compare, false, i));
            text.colorize(RUST, || true, || {});
        }
        let steps = Cell::new(0);
        text.colorize(
            RUST,
            || {
                steps.set(steps.get() + 1);
                false
            },
            || {},
        );
        assert!(steps.get() < 300, "{}", steps.get());
        assert_exact(&text);
    }

    #[test]
    fn rows_on_screen_do_not_wait_for_the_start_of_the_file() {
        let base = format!(
            "{}/*\n * one\n * two\n */\n{}",
            code(0..500),
            code(500..900)
        );
        let text = Text::new(&base, &base, "rs");
        assert!(text.start_coloring(RUST));
        let early = text.styles(RUST).unwrap();
        for side in 0..2 {
            assert!(early.show(side, 1502).is_none());
        }
        let steps = Cell::new(0);
        text.colorize(
            RUST,
            || {
                steps.set(steps.get() + 1);
                steps.get() > 10
            },
            || {},
        );
        let seen = [0, 1].map(|side| early.get(side, 1502).unwrap().clone());
        assert!(!early.complete());
        text.colorize(RUST, || false, || {});
        assert_exact(&text);
        let exact = text.styles(RUST).unwrap();
        assert_eq!(
            seen,
            [0, 1].map(|side| exact.get(side, 1502).unwrap().clone())
        );
    }

    #[test]
    fn the_next_key_keeps_the_colors_on_screen() {
        let base = code(0..2000);
        let mut text = Arc::new(colored(&base, &base));
        let mut seen = None;
        // The second key arrives while the worker is still busy with what
        // the first one turned into a comment.
        for start in ["/*", "/* x"] {
            let data = base.replacen("fn f9()", &format!("{start} fn f9()"), 1);
            text = Arc::new(text.edited(&data, Mode::Compare, false, 1));
            let color = |text: &Text| text.styles(RUST).unwrap().get(1, 60).cloned();
            assert!(seen.is_none() || seen == color(&text));
            let steps = Cell::new(0);
            let cancel = || steps.replace(steps.get() + 1) > 500;
            text.colorize(RUST, cancel, || {});
            seen = color(&text);
        }
        text.colorize(RUST, || false, || {});
        assert_exact(&text);
    }

    #[test]
    fn the_first_line_decides_how_rows_on_screen_are_read() {
        // Without the first line, the F of the second is in a column of its own.
        let source = format!("**FREE\n{}", "dcl-s x int(3);\n    if x = 1;\n".repeat(900));
        let text = Text::new(&source, &source, "rpgle");
        text.start_coloring(Language::RPG);
        let early = text.styles(Language::RPG).unwrap();
        assert!(early.show(1, 1502).is_none());
        let steps = Cell::new(0);
        let stop = || {
            steps.set(steps.get() + 1);
            steps.get() > 10
        };
        text.colorize(Language::RPG, stop, || {});
        let seen = early.get(1, 1502).unwrap().clone();
        text.colorize(Language::RPG, || false, || {});
        let exact = text.styles(Language::RPG).unwrap();
        assert_eq!(Some(&seen), exact.get(1, 1502));
    }
}
