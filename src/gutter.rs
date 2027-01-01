//! Changes in Current are keyed by target line, independently of the visible
//! pages. Deletions live between lines, including before the first and at EOF.
use crate::{
    document::Text,
    format::{Format, Options},
    git::{SYMLINK, Snapshot},
    pages::{self, Source},
    theme::{ACCENT, MINUS, PLUS},
};
use anyhow::Result;
use eframe::egui::*;
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq, Eq)]
pub struct Edit {
    pub start: usize,
    pub before: usize,
    pub after: usize,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Mark {
    bar: Option<Color32>,
    deleted: bool,
}

fn mark(edits: &[Edit], line: usize) -> Mark {
    let i = edits.partition_point(|e| e.start + e.after < line);
    let mut m = Mark::default();
    for e in edits[i..].iter().take_while(|e| e.start <= line) {
        let offset = line - e.start;
        if offset < e.after {
            m.bar = Some(if offset < e.before { ACCENT } else { PLUS });
        } else if e.before > e.after {
            m.deleted = true;
        }
    }
    m
}

pub struct Gutter(Arc<Mutex<Vec<Edit>>>);

impl Gutter {
    pub fn start(
        ctx: &Context,
        s: &Arc<Snapshot>,
        path: &str,
        text: &Arc<Text>,
        options: Options,
    ) -> Option<Self> {
        let change = s.changes.get(path)?;
        if change.kind == 'A' || change.modes.contains(&SYMLINK) || text.is_hex() {
            return None;
        }
        let s = s.clone();
        let path = change.old.as_deref().unwrap_or(path).to_owned();
        let text = text.clone();
        let ctx = ctx.clone();
        let edits = Arc::new(Mutex::new(Vec::<Edit>::new()));
        let weak = Arc::downgrade(&edits);
        std::thread::spawn(move || {
            let Ok(mut source) = Source::version(&s, true, &path, || weak.strong_count() == 0)
                .and_then(|src| src.decompress(|| weak.strong_count() == 0))
            else {
                return;
            };
            let path = source.inner(&path);
            if options.format == Format::Formatted
                && crate::formatted::source(
                    &mut source,
                    options.language_of(text.file_info),
                    options.encoding,
                    path,
                    true,
                    None,
                    &|| weak.strong_count() == 0,
                )
                .is_err()
            {
                return;
            }
            if options.terminal(text.file_info) {
                let encoding = source.encoding(options.encoding);
                source = source.terminal(encoding);
            }
            let _ = compare(
                source,
                &text,
                options.encoding,
                || weak.strong_count() == 0,
                |batch| {
                    if !batch.is_empty()
                        && let Some(edits) = weak.upgrade()
                    {
                        let mut edits = edits.lock().unwrap();
                        for edit in batch {
                            if let Some(last) = edits.last_mut()
                                && last.start + last.after == edit.start
                            {
                                last.before += edit.before;
                                last.after += edit.after;
                            } else {
                                edits.push(edit);
                            }
                        }
                        ctx.request_repaint();
                    }
                },
            );
        });
        Some(Self(edits))
    }

    // The comparison worker alone holds a weak handle while it streams
    // edits. Don't leave this file just because the next batch isn't ready.
    pub fn complete(&self) -> bool {
        Arc::weak_count(&self.0) == 0
    }

    pub fn covers(&self, line: usize) -> bool {
        let edits = self.0.lock().unwrap();
        let i = edits.partition_point(|e| e.start + e.after <= line);
        edits.get(i).is_some_and(|e| e.start <= line)
    }

    /// The line that begins the next change, or on the way back ends one.
    pub fn next(&self, line: usize, back: bool, last: usize) -> Option<usize> {
        let edits = self.0.lock().unwrap();
        let at = |e: &Edit| {
            let rest = if back { e.after.saturating_sub(1) } else { 0 };
            // A deletion at EOF is drawn at the foot of the final visible line.
            (e.start + rest).min(last)
        };
        let target = if back {
            let i = edits.partition_point(|e| at(e) < line);
            edits[..i].last().or_else(|| edits.last())
        } else {
            let i = edits.partition_point(|e| at(e) <= line);
            edits.get(i).or_else(|| edits.first())
        };
        target.map(at)
    }

    pub fn paint(&self, painter: &Painter, r: Rect, line: usize, first: bool, last: bool) {
        let edits = self.0.lock().unwrap();
        let m = mark(&edits, line);
        let x = r.left() + 4.;
        if let Some(color) = m.bar {
            painter.rect_filled(
                Rect::from_min_size(pos2(x, r.top()), vec2(3., r.height())),
                0,
                color,
            );
        }
        let deletion = |y: f32| {
            painter.add(Shape::convex_polygon(
                vec![pos2(x - 1., y - 4.), pos2(x + 6., y), pos2(x - 1., y + 4.)],
                MINUS,
                Stroke::NONE,
            ));
        };
        if first && m.deleted {
            deletion(r.top() + if line == 0 { 4. } else { 0. });
        }
        if last && mark(&edits, line + 1).deleted {
            deletion(r.bottom());
        }
    }
}

fn compare(
    mut old: Source,
    text: &Text,
    encoding: usize,
    cancel: impl Fn() -> bool,
    mut publish: impl FnMut(Vec<Edit>),
) -> Result<()> {
    let enc = old.encoding(encoding);
    let mut new = String::new();
    if text.book.is_none() {
        for line in &text.lines[1] {
            new.push_str(&line.raw);
            new.push_str(line.ending);
        }
        if old.size <= pages::SMALL_FILE {
            let bytes = old.all()?;
            let old = enc.decode_with_bom_removal(&bytes).0;
            let diff = text.comparison.diff(old.as_bytes(), new.as_bytes());
            publish(
                diff.hunks()
                    .map(|h| Edit {
                        start: h.after.start as usize,
                        before: h.before.len(),
                        after: h.after.len(),
                    })
                    .collect(),
            );
            return Ok(());
        }
    }
    pages::current_changes(old, enc, text, new.into_bytes(), cancel, publish)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Mode,
        pages::{Book, ROWS},
    };
    fn source(value: &str) -> Source {
        Source::bytes(value.as_bytes().to_vec())
    }

    fn changes(old: &str, text: &Text) -> Vec<Edit> {
        let mut edits = Vec::new();
        compare(source(old), text, 0, || false, |v| edits.extend(v)).unwrap();
        edits
    }

    #[test]
    fn current_marks_edits_without_inserting_old_rows() {
        let current = Text::single("a\nchanged\nb\nnew\nc\nd\n", "rs", 1);
        let edits = changes("start\na\nold\nb\nc\nremoved\nd\nend\n", &current);
        assert!(mark(&edits, 0).deleted);
        assert_eq!(mark(&edits, 1).bar, Some(ACCENT));
        assert_eq!(mark(&edits, 2), Mark::default());
        assert_eq!(mark(&edits, 3).bar, Some(PLUS));
        assert!(mark(&edits, 5).deleted);
        assert!(mark(&edits, 6).deleted);
        let gutter = Gutter(Arc::new(Mutex::new(edits)));
        assert_eq!(gutter.next(3, false, 5), Some(5));
        assert_eq!(gutter.next(5, false, 5), Some(0));
        assert_eq!(gutter.next(0, true, 5), Some(5));
        let long = Edit {
            start: 2,
            before: 0,
            after: 4,
        };
        let gutter = Gutter(Arc::new(Mutex::new(vec![long])));
        assert_eq!(gutter.next(0, false, 9), Some(2));
        assert_eq!(gutter.next(9, true, 9), Some(5));
        assert_eq!(
            [1, 2, 5, 6].map(|line| gutter.covers(line)),
            [false, true, true, false]
        );
        assert_eq!(current.unified.len(), 6);
        assert!(current.lines[0].is_empty());
        assert!(current.unified.iter().all(|row| !row.changed));
        assert!(changes("a\nchanged\nb\nnew\nc\nd\n", &current).is_empty());
        assert!(mark(&changes("gone\n", &Text::single("", "rs", 1)), 0).deleted);
    }

    #[test]
    fn paged_changes_follow_source_lines_across_deletions() -> Result<()> {
        let mut old = String::new();
        let mut new = String::new();
        for i in 0..ROWS * 5 {
            old.push_str(&format!("{i}\n"));
            if i == ROWS - 1 {
                new.push_str("extra\n");
            }
            if !(ROWS + 5..ROWS * 2 + 10).contains(&i) {
                new.push_str(&format!("{i}\n"));
            }
        }
        old.push_str("eof\n");
        let book = Book::new(
            [None, Some(source(&new))],
            Mode::Current,
            Default::default(),
            false,
            0,
            Default::default(),
        )?;
        let text = book.page(0, || false)?;
        let edits = changes(&old, &text);
        assert_eq!(mark(&edits, ROWS - 1).bar, Some(PLUS));
        assert_eq!(mark(&edits, ROWS), Mark::default());
        assert!(mark(&edits, ROWS + 6).deleted);
        assert_eq!(mark(&edits, ROWS + 7), Mark::default());
        assert!(mark(&edits, new.lines().count()).deleted);
        assert_eq!(book.page(1, || false)?.number(1, 0), ROWS);
        Ok(())
    }
}
