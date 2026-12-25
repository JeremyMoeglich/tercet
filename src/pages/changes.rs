//! Compares two versions a few blocks at a time, however long they are.
use super::{
    ROWS, Source,
    index::{Block, Marks, Side, tail_column},
};
use crate::{
    document::{Comparison, Text},
    work::caught,
};
use anyhow::Result;
use encoding_rs::Encoding;
use std::{ops::Range, sync::Arc};

// Look ahead on both sides, then cut the next page at the same *diff row*.
// An insertion consumes only target lines. Carry the unused source lines
// forward instead of restarting both inputs at a multiple of ROWS.
#[derive(Default)]
struct Window {
    data: Vec<u8>,
    next: usize,
    offset: u64,
    line: usize,
    column: usize,
}
impl Window {
    fn fill(&mut self, side: &Side, cancelled: &impl Fn() -> bool) -> Result<()> {
        let mut lines = self.data.iter().filter(|&&b| b == b'\n').count();
        while lines < 2 * ROWS && self.data.len() < 1024 * 1024 {
            if cancelled() {
                return Ok(());
            }
            let (n, done) = side.count()?;
            if self.next >= n {
                if done {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            let Block { offset, len, .. } = side.index.lock().unwrap().blocks[self.next];
            if self.next == 0 {
                self.offset = offset;
            }
            self.next += 1;
            let at = self.data.len();
            self.data.resize(at + len, 0);
            side.store.read(&mut self.data[at..], offset)?;
            lines += self.data[at..].iter().filter(|&&b| b == b'\n').count();
        }
        Ok(())
    }
    fn take(&mut self, rows: usize) -> (Block, usize) {
        let len = self
            .data
            .split_inclusive(|&b| b == b'\n')
            .take(rows)
            .map(<[u8]>::len)
            .sum();
        let block = Block {
            offset: self.offset,
            len,
            at: (self.line, self.column),
        };
        self.offset = block.end();
        self.column = tail_column(self.column, &self.data[..len]);
        self.line += self.data[..len].iter().filter(|&&b| b == b'\n').count();
        let rows = self.line - block.at.0 + usize::from(len > 0 && self.data[len - 1] != b'\n');
        self.data.drain(..len);
        (block, rows)
    }
}
fn aligned_cut(
    old: &[u8],
    new: &[u8],
    comparison: Comparison,
    mut edit: impl FnMut([usize; 2], [usize; 2]),
) -> ([usize; 2], [u64; 2]) {
    if old == new {
        return ([ROWS; 2], [0; 2]);
    }
    let diff = comparison.diff(old, new);
    let (mut a, mut b, mut left) = (0, 0, ROWS);
    let mut changes = [0u64; 2];
    for h in diff.hunks() {
        let common = h.before.start as usize - a;
        if common >= left {
            break;
        }
        a += common;
        b += common;
        left -= common;
        let first = (ROWS - left) * 64 / ROWS;
        for (mask, n) in changes.iter_mut().zip([h.before.len(), h.after.len()]) {
            if n > 0 {
                let last = (ROWS - left + n.min(left) - 1) * 64 / ROWS;
                *mask |= (u64::MAX << first) & (u64::MAX >> (63 - last));
            }
        }
        edit([a, b], [h.before.len().min(left), h.after.len().min(left)]);
        a += h.before.len().min(left);
        b += h.after.len().min(left);
        left = left.saturating_sub(h.before.len().max(h.after.len()));
        if left == 0 {
            break;
        }
    }
    ([a + left, b + left], changes)
}

// Git grep delivers matches in line order. Diff only the file it is
// currently reporting and retain at most one page of large-file edits.
pub struct ChangedLines {
    side: usize,
    ranges: Vec<Range<usize>>,
    rolling: Option<([Side; 2], [Window; 2])>,
}

impl ChangedLines {
    pub fn new(mut a: Source, mut b: Source, side: usize) -> Result<Self> {
        let (left, right) = (a.encoding(0), b.encoding(0));
        let mut ranges = Vec::new();
        let rolling = if let Some(old) = a.small_text(left)?
            && let Some(new) = b.small_text(right)?
        {
            let diff = Comparison::Exact.diff(old.as_bytes(), new.as_bytes());
            for h in diff.hunks() {
                let r = if side == 0 { h.before } else { h.after };
                if !r.is_empty() {
                    ranges.push(r.start as usize..r.end as usize);
                }
            }
            None
        } else {
            Some((
                [Side::new(a, false, left)?, Side::new(b, false, right)?],
                Default::default(),
            ))
        };
        Ok(Self {
            side,
            ranges,
            rolling,
        })
    }

    pub fn contains(&mut self, line: usize, cancel: &impl Fn() -> bool) -> Result<bool> {
        let side = self.side;
        if let Some((inputs, windows)) = &mut self.rolling {
            while line >= windows[side].line {
                // Very long lines can span several blocks.
                if self.ranges.last().is_some_and(|r| r.contains(&line)) {
                    return Ok(true);
                }
                for (window, source) in windows.iter_mut().zip(inputs.iter()) {
                    window.fill(source, cancel)?;
                }
                if cancel() || windows.iter().all(|w| w.data.is_empty()) {
                    return Ok(false);
                }
                self.ranges.clear();
                let (cut, _) = aligned_cut(
                    &windows[0].data,
                    &windows[1].data,
                    Comparison::Exact,
                    |at, count| {
                        let start = windows[side].line + at[side];
                        if count[side] > 0 {
                            self.ranges.push(start..start + count[side]);
                        }
                    },
                );
                for (window, n) in windows.iter_mut().zip(cut) {
                    window.take(n);
                }
            }
        }
        let i = self.ranges.partition_point(|r| r.end <= line);
        Ok(self.ranges.get(i).is_some_and(|r| r.contains(&line)))
    }
}

// Use the same rolling diff as Compare, but leave the current book's
// original page boundaries intact. A deleted block consumes no visible rows.
pub fn current_changes(
    old: Source,
    encoding: &'static Encoding,
    text: &Text,
    new: Vec<u8>,
    cancel: impl Fn() -> bool,
    mut publish: impl FnMut(Vec<crate::gutter::Edit>),
) -> Result<()> {
    let book = text.book.as_deref();
    let previous = Side::new(old, false, encoding)?;
    let mut a = Window::default();
    let mut b = Window {
        data: new,
        ..Default::default()
    };
    let mut eof = 0;
    while !cancel() {
        a.fill(&previous, &cancel)?;
        if let Some(side) = book.and_then(|book| book.sides[1].as_ref()) {
            b.fill(side, &cancel)?;
        }
        if cancel() || (a.data.is_empty() && b.data.is_empty()) {
            break;
        }
        let mut batch = Vec::new();
        let ([left, right], _) = aligned_cut(
            &a.data,
            &b.data,
            text.comparison,
            |[_, offset], [before, after]| {
                batch.push(crate::gutter::Edit {
                    start: b.line.max(eof) + offset,
                    before,
                    after,
                });
            },
        );
        a.take(left);
        let (block, rows) = b.take(right);
        // An unterminated last line consumes one row but no newline.
        // Old-only pages beyond it still attach to the same EOF boundary.
        if b.data.is_empty()
            && book
                .and_then(|book| book.sides[1].as_ref())
                .is_none_or(|side| side.count().is_ok_and(|(n, done)| done && b.next == n))
        {
            eof = eof.max(block.at.0 + rows);
        }
        publish(batch);
    }
    Ok(())
}

pub fn align(sides: &mut [Option<Side>; 2], comparison: Comparison) {
    let [Some(a), Some(b)] = sides else {
        return;
    };
    let swap = |side: &mut Side| {
        let output = Side {
            store: side.store.clone(),
            direct: None,
            index: Default::default(),
            inks: side.inks.clone(),
        };
        std::mem::replace(side, output)
    };
    let input = [swap(a), swap(b)];
    let outputs = [Arc::downgrade(&a.index), Arc::downgrade(&b.index)];
    std::thread::spawn(move || {
        let cancel = || outputs[0].strong_count() == 0;
        let result = caught(|| -> Result<()> {
            let mut windows = [Window::default(), Window::default()];
            let mut at_boundary = false;
            while !cancel() {
                for (window, side) in windows.iter_mut().zip(&input) {
                    window.fill(side, &cancel)?;
                }
                if windows.iter().all(|w| w.data.is_empty()) || cancel() {
                    break;
                }
                let mut last_end = None;
                let mut continued = false;
                let mut starts = false;
                let (cut, masks) = aligned_cut(
                    &windows[0].data,
                    &windows[1].data,
                    comparison,
                    |[_, at], [_, added]| {
                        if last_end.is_none() && at_boundary && at == 0 {
                            continued = true;
                        } else {
                            starts = true;
                        }
                        last_end = Some(at + added);
                    },
                );
                at_boundary = last_end == Some(cut[1]);
                for i in 0..2 {
                    let (block, rows) = windows[i].take(cut[i]);
                    if let Some(idx) = outputs[i].upgrade() {
                        let mut idx = idx.lock().unwrap();
                        if i == 1 && last_end.is_some() {
                            let page = idx.blocks.len();
                            idx.changes.push(Marks {
                                page,
                                masks,
                                continued,
                                starts,
                            });
                        }
                        idx.blocks.push(block);
                        idx.tail_rows = rows;
                    }
                }
            }
            Ok(())
        })
        .flatten();
        for output in outputs {
            if let Some(index) = output.upgrade() {
                let mut idx = index.lock().unwrap();
                idx.done = true;
                idx.error = result.as_ref().err().map(|e| e.to_string());
            }
        }
    });
}

#[test]
fn inserted_lines_do_not_repeat_at_page_boundaries() -> Result<()> {
    use super::Book;
    use crate::document::Mode;
    use std::fs;
    let original: String = (0..6500).map(|i| format!("unique line {i}\n")).collect();
    let changed = original.replacen("unique line 1021\n", &"extra\n".repeat(10), 1);
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("old"), &original)?;
    fs::write(dir.path().join("new"), &changed)?;
    let source = |p| Source::disk(dir.path(), p).map(Some);
    let b = Book::new(
        [source("old")?, source("new")?],
        Mode::Compare,
        Default::default(),
        false,
        0,
        Default::default(),
    )?;
    let mut output = [String::new(), String::new()];
    let mut count = 0;
    for page in 0..7 {
        let t = b.page(page, || false)?;
        count += t.unified.iter().filter(|r| r.changed).count();
        if page > 1 {
            assert!(t.split.iter().all(|r| !r.changed));
        }
        for (i, s) in output.iter_mut().enumerate() {
            for l in &t.lines[i] {
                s.push_str(&l.raw);
                s.push('\n');
            }
        }
    }
    assert_eq!(output, [original, changed]);
    assert_eq!(count, 11);
    assert!(!b.change_at(0, 0, 63));
    assert!(b.change_at(0, 63, 64));
    assert!(b.change_at(1, 63, 64));
    assert!(b.change_at(1, 64, 65));
    assert!(!b.change_at(1, 65, 448));
    assert!(b.continued(1));
    assert_eq!(b.change_page(0, false, || false)?, 0);
    assert_eq!(b.change_page(6, true, || false)?, 1);
    assert_eq!(b.page_for(0, (2040, 0), || false)?, 2);
    Ok(())
}
