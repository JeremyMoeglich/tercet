//! Compute the line edits shared by the reader, change marks and search.
//! Only the reader needs paired lines and character-level emphasis.
use crate::document::{Comparison, Row, Text};
use imara_diff::{Algorithm, Diff, InternedInput};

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

pub(crate) type Highlights = Box<[std::ops::Range<usize>]>;

// Keep common runs intact within a changed pair. Trim the ends first so
// the usual single edit needs no token table. Whole-file rewrites have a
// bounded character-diff budget and still get the prefix/suffix treatment.
fn intraline(a: &str, b: &str, budget: &mut usize) -> [Highlights; 2] {
    use crate::selection::columns;
    use unicode_segmentation::UnicodeSegmentation;
    if a == b || a.len().max(b.len()) > 2000 {
        return Default::default();
    }
    let shared = |(a, b): &(&str, &str)| a == b;
    let start: usize = a
        .graphemes(true)
        .zip(b.graphemes(true))
        .take_while(shared)
        .map(|(g, _)| g.len())
        .sum();
    let end: usize = a[start..]
        .graphemes(true)
        .rev()
        .zip(b[start..].graphemes(true).rev())
        .take_while(shared)
        .map(|(g, _)| g.len())
        .sum();
    let offset = columns(&a[..start]);
    let changed = [a, b].map(|s| &s[start..s.len() - end]);
    let size = changed[0].len() + changed[1].len();
    if size > (*budget).min(768) || changed.iter().any(|s| s.len() < 5) {
        if start + end < 3 {
            return Default::default();
        }
        return changed.map(|s| -> Highlights {
            if s.is_empty() {
                Box::default()
            } else {
                let span = offset..offset + columns(s);
                Box::new([span])
            }
        });
    }
    *budget -= size;
    let mut input = InternedInput::default();
    input.update_before(changed[0].graphemes(true));
    input.update_after(changed[1].graphemes(true));
    let diff = Diff::compute(Algorithm::Myers, &input);
    let common = input.before.len() - diff.count_removals() as usize;
    if start + end + common < 3 {
        return Default::default();
    }
    let mut hunks = Vec::<imara_diff::Hunk>::new();
    for h in diff.hunks() {
        if let Some(last) = hunks.last_mut()
            && h.before.start - last.before.end < 3
        {
            last.before.end = h.before.end;
            last.after.end = h.after.end;
        } else {
            hunks.push(h);
        }
    }
    if hunks.len() > 24 {
        return Default::default();
    }
    [0, 1].map(|side| {
        let mut col = offset;
        let mut offsets = vec![col];
        for g in changed[side].graphemes(true) {
            col += columns(g);
            offsets.push(col);
        }
        hunks
            .iter()
            .filter_map(|h| {
                let r = if side == 0 { &h.before } else { &h.after };
                (!r.is_empty()).then(|| offsets[r.start as usize]..offsets[r.end as usize])
            })
            .collect()
    })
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
            for k in l.clone() {
                unified.push(Row {
                    a: Some(k),
                    b: None,
                    changed: true,
                });
            }
            for k in r.clone() {
                unified.push(Row {
                    a: None,
                    b: Some(k),
                    changed: true,
                });
            }
            for k in 0..l.len().max(r.len()) {
                split.push(Row {
                    a: (k < l.len()).then_some(l.start + k),
                    b: (k < r.len()).then_some(r.start + k),
                    changed: true,
                });
            }
            i = l.end;
            j = r.end;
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
