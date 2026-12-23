//! Compute the line edits shared by the reader, change marks and search.
//! Only the reader needs paired lines and character-level emphasis.
use crate::document::{Comparison, Line, Row, Text};
use imara_diff::{Algorithm, Diff, InternedInput};
use std::ops::Range;

// Histogram gives good anchors in source code but repeatedly scans the
// remaining text when small edits alternate with short common runs. Count
// approximate runs in one pass. This affects algorithm choice only.
fn algorithm<T>(input: &InternedInput<T>) -> Algorithm {
    if input.before.len().min(input.after.len()) < 2048 {
        return Algorithm::Histogram;
    }
    let mut next = vec![0u32; input.interner.num_tokens() as usize];
    for (i, token) in input.before.iter().enumerate() {
        next[token.0 as usize] = i as u32 + 1;
    }
    let (mut cursor, mut runs) = (0, 0);
    for token in &input.after {
        if input.before.get(cursor) == Some(token) {
            cursor += 1;
            continue;
        }
        cursor = next[token.0 as usize] as usize;
        if cursor != 0 {
            runs += 1;
            if runs >= 256 {
                return Algorithm::Myers;
            }
        }
    }
    Algorithm::Histogram
}

pub fn compute<T>(input: &InternedInput<T>) -> Diff {
    Diff::compute(algorithm(input), input)
}

impl Comparison {
    // Normalize only diff tokens. Keep one token per source line, even
    // when an unterminated last line consists entirely of whitespace.
    pub fn diff(self, old: &[u8], new: &[u8]) -> Diff {
        fn tokens(data: &[u8]) -> impl Iterator<Item = std::borrow::Cow<'_, [u8]>> {
            data.split_inclusive(|&b| b == b'\n').map(|line| {
                let space = |&b: &u8| b != b'\n' && b.is_ascii_whitespace();
                let mut token = std::borrow::Cow::Borrowed(line);
                if line.iter().any(space) {
                    token.to_mut().retain(|b| !space(b));
                }
                token
            })
        }
        fn lines<T: AsRef<[u8]>>(input: &InternedInput<T>) -> Diff {
            let mut diff = compute(input);
            diff.postprocess_lines(input);
            diff
        }
        if self == Self::IgnoreSpace {
            let mut input = InternedInput::default();
            input.update_before(tokens(old));
            input.update_after(tokens(new));
            lines(&input)
        } else {
            lines(&InternedInput::new(old, new))
        }
    }
}

// A gap holds unpaired items on either side. Match the rest in order,
// consuming the two sequences without a third list of aligned records.
pub fn align<T>(
    arrays: [Vec<T>; 2],
    gaps: Vec<imara_diff::Hunk>,
) -> impl ExactSizeIterator<Item = ([u32; 2], [Option<T>; 2])> {
    let len = if arrays[1].is_empty() {
        arrays[0].len()
    } else {
        arrays[1].len() + gaps.iter().map(|h| h.before.len()).sum::<usize>()
    };
    let mut gaps = gaps.into_iter().peekable();
    let mut at = [0u32; 2];
    let mut items = arrays.map(Vec::into_iter);
    (0..len).map(move |_| {
        let key = at;
        let mut pair = [None, None];
        if gaps.peek().is_some_and(|h| h.before.contains(&at[0])) {
            pair[0] = items[0].next();
        } else if gaps.peek().is_some_and(|h| h.after.contains(&at[1])) {
            pair[1] = items[1].next();
        } else {
            pair = items.each_mut().map(Iterator::next);
        }
        for i in 0..2 {
            at[i] += u32::from(pair[i].is_some());
        }
        if gaps
            .peek()
            .is_some_and(|h| at == [h.before.end, h.after.end])
        {
            gaps.next();
        }
        (key, pair)
    })
}

pub(crate) type Highlights = Box<[Range<usize>]>;

// Skip the current change whether the cursor is on it or between two.
// With no cursor, enter the list at the corresponding end.
pub fn next_change<T: Ord + Copy>(changes: &[T], at: Option<T>, back: bool) -> Option<T> {
    if back {
        let end = at.map_or(changes.len(), |key| changes.partition_point(|p| *p < key));
        changes[..end].last().copied()
    } else {
        let start = at.map_or(0, |key| changes.partition_point(|p| *p <= key));
        changes.get(start).copied()
    }
}

// Strip equal ends first, including on very long lines. Most edits need
// no token diff. For edits far apart, use words to find matching runs.
fn intraline(a: &str, b: &str, budget: &mut usize) -> [Highlights; 2] {
    use crate::selection::columns;
    use unicode_segmentation::UnicodeSegmentation;
    let raw = [a, b];
    let [a, b] = raw.map(str::trim_ascii_start);
    if a == b {
        return Default::default();
    }
    fn common<T: PartialEq>(
        a: impl Iterator<Item = T>,
        b: impl Iterator<Item = T>,
        len: impl Fn(T) -> usize,
    ) -> usize {
        a.zip(b)
            .take_while(|(a, b)| a == b)
            .map(|(s, _)| len(s))
            .sum()
    }
    // Never cut through a grapheme (including its combining marks).
    let (start, end) = if a.is_ascii() && b.is_ascii() {
        let start = common(a.bytes(), b.bytes(), |_| 1);
        (
            start,
            common(a[start..].bytes().rev(), b[start..].bytes().rev(), |_| 1),
        )
    } else {
        let start = common(a.graphemes(true), b.graphemes(true), str::len);
        (
            start,
            common(
                a[start..].graphemes(true).rev(),
                b[start..].graphemes(true).rev(),
                str::len,
            ),
        )
    };
    let prefix = columns(&a[..start]);
    let offset = raw.map(|s| columns(&s[..s.len() - s.trim_ascii_start().len()]) + prefix);
    let common = prefix + columns(&a[a.len() - end..]);
    let changed = [a, b].map(|s| &s[start..s.len() - end]);
    let size = changed[0].len() + changed[1].len();
    let lengths = changed.map(columns);
    // Leading indentation alone doesn't make two statements related.
    let similar = |kept: usize| {
        let shared = common + kept;
        shared >= 2 && shared * 2 >= lengths[0] + lengths[1] - kept * 2
    };
    let mut input = InternedInput::default();
    let words = size > 768;
    const MAX_TOKENS: usize = 8192;
    if size <= *budget && changed.iter().all(|s| s.len() >= 4) {
        *budget -= size;
        if words {
            input.update_before(changed[0].split_word_bounds().take(MAX_TOKENS));
            input.update_after(changed[1].split_word_bounds().take(MAX_TOKENS));
        } else {
            input.update_before(changed[0].graphemes(true));
            input.update_after(changed[1].graphemes(true));
        }
    }
    // A replacement full of punctuation can have a token per byte.
    // Never diff a truncated sequence or lose the equal-end treatment.
    if input.before.is_empty() || input.before.len().max(input.after.len()) >= MAX_TOKENS {
        if !similar(0) {
            return Default::default();
        }
        return [0, 1].map(|side| -> Highlights {
            let start = offset[side];
            let end = start + lengths[side];
            (start != end).then_some(start..end).into_iter().collect()
        });
    }
    let diff = Diff::compute(Algorithm::Myers, &input);
    // Only count text that will remain unhighlighted. A few matching
    // letters scattered through two different statements aren't anchors.
    let mut hunks = Vec::<imara_diff::Hunk>::new();
    for h in diff.hunks() {
        if let Some(last) = hunks.last_mut()
            && !words
            && h.before.start - last.before.end < 3
        {
            last.before.end = h.before.end;
            last.after.end = h.after.end;
        } else if hunks.len() < 24 {
            hunks.push(h);
        } else {
            return Default::default();
        }
    }
    let highlights: [Highlights; 2] = [0, 1].map(|side| {
        let tokens = if side == 0 {
            &input.before
        } else {
            &input.after
        };
        let mut offsets = Vec::with_capacity(tokens.len() + 1);
        let mut col = offset[side];
        offsets.push(col);
        for &token in tokens {
            col += columns(input.interner[token]);
            offsets.push(col);
        }
        hunks
            .iter()
            .filter_map(|h| {
                let r = if side == 0 { &h.before } else { &h.after };
                (!r.is_empty()).then(|| offsets[r.start as usize]..offsets[r.end as usize])
            })
            .collect()
    });
    let kept = lengths[0] - highlights[0].iter().map(|r| r.len()).sum::<usize>();
    if similar(kept) {
        highlights
    } else {
        Default::default()
    }
}

// Positionally pair runs with no better match. Every source line appears
// exactly once, including additions or removals with no opposite line.
fn append(rows: &mut Vec<Row>, mut a: Range<usize>, mut b: Range<usize>) {
    while !a.is_empty() || !b.is_empty() {
        rows.push(Row {
            a: a.next(),
            b: b.next(),
            changed: true,
        });
    }
}

// Rank by the longest common subsequence of bytes, bounded to
// a single 128-bit word. Only the exact grapheme diff paints highlights.
fn affinity(masks: &[u128; 256], a: &[u8], b: &[u8]) -> u32 {
    // Bit-parallel LCS (Allison and Dix). A set bit marks a column
    // where the length increases. Subtraction carries each previous
    // boundary to the first possible match in its interval.
    let mut row = 0u128;
    for byte in b {
        let matches = row | masks[*byte as usize];
        row = matches & !matches.wrapping_sub((row << 1) | 1);
    }
    // Reward shared text and discount unmatched characters on both sides.
    let width = (a.len() + b.len()) as u32;
    (row.count_ones() * 2).saturating_sub(width.div_ceil(2))
}

fn pair(
    rows: &mut Vec<Row>,
    lines: &[Vec<Line>; 2],
    l: Range<usize>,
    r: Range<usize>,
    budget: &mut usize,
) {
    let (m, n) = (l.len(), r.len());
    let cells = m.saturating_mul(n);
    if cells <= 1 {
        return append(rows, l, r);
    }
    let a = &lines[0][l.clone()];
    let b = &lines[1][r.clone()];
    if cells > (*budget).min(4096) {
        // An entire reindented file can be one large replacement.
        let mut input = InternedInput::default();
        input.update_before(a.iter().map(|l| l.raw.trim_ascii()));
        input.update_after(b.iter().map(|l| l.raw.trim_ascii()));
        let (mut i, mut j) = (l.start, r.start);
        for h in compute(&input).hunks() {
            let (x, y) = (
                l.start + h.before.start as usize,
                r.start + h.after.start as usize,
            );
            append(rows, i..x, j..y);
            i = x + h.before.len();
            j = y + h.after.len();
            append(rows, x..i, y..j);
        }
        return append(rows, i..l.end, j..r.end);
    }
    *budget -= cells;
    // Weighted sequence alignment. Prefer a compact replacement until
    // there is enough common text to justify leaving a gap on one side.
    fn sample(line: &Line) -> &[u8] {
        let bytes = line.raw.trim_ascii().as_bytes();
        &bytes[..bytes.len().min(u128::BITS as usize)]
    }
    let right: Vec<_> = b.iter().map(sample).collect();
    let stride = n + 1;
    let mut score = vec![0u32; (m + 1) * stride];
    for (i, x) in a.iter().enumerate() {
        let x = sample(x);
        let mut masks = [0u128; 256];
        for (i, &byte) in x.iter().enumerate() {
            masks[byte as usize] |= 1 << i;
        }
        for (j, y) in right.iter().enumerate() {
            let k = (i + 1) * stride + j + 1;
            let paired = score[k - stride - 1] + 6 + affinity(&masks, x, y);
            score[k] = paired.max(score[k - 1]).max(score[k - stride]);
        }
    }
    let start = rows.len();
    let (mut i, mut j) = (m, n);
    while i != 0 || j != 0 {
        let k = i * stride + j;
        let (old, new) = if j > 0 && score[k] == score[k - 1] {
            (false, true)
        } else if i > 0 && score[k] == score[k - stride] {
            (true, false)
        } else {
            (true, true)
        };
        i -= usize::from(old);
        j -= usize::from(new);
        rows.push(Row {
            a: old.then_some(l.start + i),
            b: new.then_some(r.start + j),
            changed: true,
        });
    }
    rows[start..].reverse();
}

impl Text {
    pub(crate) fn compare(&mut self, diff: Diff) {
        let Self {
            lines,
            unified,
            split,
            ..
        } = self;
        let (mut i, mut j) = (0, 0);
        // Bound both the alignment matrix per edit and the total work
        // per file. Large replacements still align exact trimmed lines.
        let mut cells = 128 * 1024;
        let equal = |i: usize, j: usize, n: usize, u: &mut Vec<Row>, s: &mut Vec<Row>| {
            for k in 0..n {
                let row = Row {
                    a: Some(i + k),
                    b: Some(j + k),
                    changed: false,
                };
                u.push(row);
                s.push(row);
            }
        };
        for h in diff.hunks() {
            let l = h.before.start as usize..h.before.end as usize;
            let r = h.after.start as usize..h.after.end as usize;
            equal(i, j, l.start - i, unified, split);
            append(unified, l.clone(), 0..0);
            append(unified, 0..0, r.clone());
            i = l.end;
            j = r.end;
            pair(split, lines, l, r, &mut cells);
        }
        equal(i, j, lines[0].len() - i, unified, split);
        let mut budget = 128 * 1024;
        for row in split.iter() {
            if row.changed
                && let (Some(i), Some(j)) = (row.a, row.b)
            {
                let [left, right] = intraline(&lines[0][i].raw, &lines[1][j].raw, &mut budget);
                lines[0][i].highlights = left;
                lines[1][j].highlights = right;
            }
        }
    }
}
