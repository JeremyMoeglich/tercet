//! Compute the line edits shared by the reader, change marks and search.
//! Only the reader needs paired lines and inline emphasis.
use crate::{
    document::{Comparison, Line, Row, Text},
    selection::columns,
};
use imara_diff::{Algorithm, Diff, Hunk, InternedInput, Token};
use std::{borrow::Cow, hash::Hash, ops::Range};

// Histogram gives good anchors in source code. It splits both files at their
// longest common run, reads each part again and splits that. Runs of one length
// only take off the first piece each time, so records that alternate between a
// unique line and a changed one could take minutes.
fn algorithm<T>(input: &InternedInput<T>) -> Algorithm {
    if lines_read(input) > 40_000_000 {
        Algorithm::Myers
    } else {
        Algorithm::Histogram
    }
}

// How many lines Histogram would read, from the runs found in a single pass.
fn lines_read<T>(input: &InternedInput<T>) -> usize {
    let (before, after) = (&input.before, &input.after);
    let mut next = vec![0; input.interner.num_tokens() as usize];
    for (i, token) in before.iter().enumerate() {
        next[token.0 as usize] = i + 1;
    }
    let mut runs: Vec<Range<usize>> = vec![];
    let mut cursor = 0;
    for (i, token) in after.iter().enumerate() {
        if before.get(cursor) == Some(token)
            && let Some(run) = runs.last_mut().filter(|run| run.end == i)
        {
            run.end += 1;
            cursor += 1;
            continue;
        }
        cursor = next[token.0 as usize];
        if cursor != 0 {
            runs.push(i..i + 1);
        }
    }
    // The part that a run splits lies between the longer ones around it.
    let mut read = 0;
    let mut around: Vec<(usize, Range<usize>)> = vec![];
    let end = after.len()..usize::MAX;
    for run in runs.into_iter().chain(std::iter::once(end)) {
        while let Some((start, _)) = around.pop_if(|(_, last)| last.len() < run.len()) {
            read += run.start - start;
        }
        let start = around.last().map_or(0, |(_, last)| last.end);
        around.push((start, run));
    }
    // The old side has its share of every part.
    read + read / after.len().max(1) * before.len()
}

pub fn compute<T>(input: &InternedInput<T>) -> Diff {
    Diff::compute(algorithm(input), input)
}

// Where two versions of a list differ. Only what lies between the first and
// the last difference takes time, which is next to nothing while typing.
pub fn changes<T: Copy + Default + Eq + Hash>(mut old: &[T], mut new: &[T]) -> Vec<Hunk> {
    let first = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    (old, new) = (&old[first..], &new[first..]);
    let ends = old.iter().rev().zip(new.iter().rev());
    let same = ends.take_while(|(a, b)| a == b).count();
    let mut input = InternedInput::default();
    input.update_before(old[..old.len() - same].iter().copied());
    input.update_after(new[..new.len() - same].iter().copied());
    let moved = |r: Range<u32>| r.start + first as u32..r.end + first as u32;
    compute(&input)
        .hunks()
        .map(|h| Hunk {
            before: moved(h.before),
            after: moved(h.after),
        })
        .collect()
}

// Whether most lines end in CRLF, unless there are no line endings.
fn crlf(data: &[u8]) -> Option<bool> {
    let lines = data.iter().filter(|&&b| b == b'\n').count();
    let crlf = data.windows(2).filter(|w| w == b"\r\n").count();
    (lines != 0).then_some(crlf * 2 > lines)
}

impl Comparison {
    // Normalize only diff tokens. Keep one token per source line, even
    // when an unterminated last line consists entirely of whitespace.
    pub fn diff(self, old: &[u8], new: &[u8]) -> Diff {
        type Token<'a> = Cow<'a, [u8]>;
        fn lines<T: AsRef<[u8]> + Eq + Hash>(input: &InternedInput<T>) -> Diff {
            let mut diff = compute(input);
            diff.postprocess_lines(input);
            diff
        }
        let normalized = |token: fn(&[u8]) -> Token| {
            let mut input = InternedInput::default();
            input.update_before(old.split_inclusive(|&b| b == b'\n').map(token));
            input.update_after(new.split_inclusive(|&b| b == b'\n').map(token));
            lines(&input)
        };
        if self == Self::IgnoreSpace {
            normalized(|line| {
                let space = |&b: &u8| b != b'\n' && b.is_ascii_whitespace();
                let mut token = Cow::Borrowed(line);
                if line.iter().any(space) {
                    token.to_mut().retain(|b| !space(b));
                }
                token
            })
        } else if crlf(old).is_some_and(|a| crlf(new).is_some_and(|b| a != b)) {
            // The file was converted. Report that once, not on every line.
            normalized(|line| match line.strip_suffix(b"\r\n") {
                Some(text) => [text, b"\n"].concat().into(),
                None => line.into(),
            })
        } else {
            lines(&InternedInput::new(old, new))
        }
    }
}

// A gap holds unpaired items on either side. Match the rest in order,
// consuming the two sequences without a third list of aligned records.
pub fn align<T>(
    arrays: [Vec<T>; 2],
    gaps: Vec<Hunk>,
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

// Pair two sequences in order so that the weights of the pairs add up to the
// most. `weigh` tells how well one item goes with each of the other side.
// Items that weigh nothing together are never paired.
pub fn match_up(
    m: usize,
    n: usize,
    mut weigh: impl FnMut(usize, &mut [u32]),
) -> Vec<[Option<usize>; 2]> {
    let stride = n + 1;
    let mut score = vec![0u32; (m + 1) * stride];
    let mut weights = vec![0; n];
    for i in 0..m {
        weigh(i, &mut weights);
        for (j, weight) in weights.iter().enumerate() {
            let k = (i + 1) * stride + j + 1;
            let paired = score[k - stride - 1] + weight;
            score[k] = paired.max(score[k - 1]).max(score[k - stride]);
        }
    }
    let mut pairs = Vec::with_capacity(m.max(n));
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
        pairs.push([old.then_some(i), new.then_some(j)]);
    }
    pairs.reverse();
    pairs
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

// Keep an identifier (or an operator like !=) together. In a long
// unbroken string let an edit point at the actual differing characters.
fn token_class(byte: u8) -> u8 {
    match byte {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' => 1,
        b'=' | b'!' | b'<' | b'>' | b'|' | b'&' | b'+' | b'-' | b'*' | b'/' | b'%' | b'^' => 2,
        _ => 0,
    }
}

fn tokens(s: &str) -> impl Iterator<Item = &str> {
    use unicode_segmentation::UnicodeSegmentation;
    let (ascii, other) = if s.is_ascii() { (s, "") } else { ("", s) };
    ascii
        .as_bytes()
        .chunk_by(|&a, &b| token_class(a) != 0 && token_class(a) == token_class(b))
        .map(|w| std::str::from_utf8(w).unwrap())
        .chain(other.split_word_bounds())
}

fn blank(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

// Compare ASCII bytes in the common case. For other scripts use a
// grapheme as the smallest unit, including any combining characters.
fn matching_edge<T: Eq>(
    mut a: impl Iterator<Item = T>,
    mut b: impl Iterator<Item = T>,
    part: impl Fn(T) -> (usize, u8),
) -> usize {
    let (mut matched, mut run, mut prev) = (0, 0, 0);
    loop {
        let (x, y) = (a.next(), b.next());
        let next = |c| part(c).1 == prev;
        if x != y || x.is_none() {
            if prev != 0 && run < 64 && (x.is_some_and(next) || y.is_some_and(next)) {
                matched -= run;
            }
            return matched;
        }
        let (width, kind) = part(x.unwrap());
        run = if prev == kind { run + width } else { width };
        prev = kind;
        matched += width;
    }
}

pub(crate) fn intraline(a: &str, b: &str, budget: &mut usize) -> [Highlights; 2] {
    use unicode_segmentation::UnicodeSegmentation;

    let raw = [a, b];
    let [a, b] = raw.map(str::trim_ascii_start);
    if a == b {
        return Default::default();
    }
    let (start, end) = if a.is_ascii() && b.is_ascii() {
        let byte = |c| (1, token_class(c));
        let start = matching_edge(a.bytes(), b.bytes(), byte);
        (
            start,
            matching_edge(a[start..].bytes().rev(), b[start..].bytes().rev(), byte),
        )
    } else {
        let glyph = |g: &str| {
            (
                g.len(),
                match g.as_bytes() {
                    [c] => token_class(*c),
                    _ => 0,
                },
            )
        };
        let start = matching_edge(a.graphemes(true), b.graphemes(true), glyph);
        (
            start,
            matching_edge(
                a[start..].graphemes(true).rev(),
                b[start..].graphemes(true).rev(),
                glyph,
            ),
        )
    };
    let prefix = columns(&a[..start]);
    let mut at = raw.map(|s| prefix + columns(&s[..s.len() - s.trim_ascii_start().len()]));
    let mut shared = prefix + columns(a[a.len() - end..].trim_ascii_end());
    let changed = [a, b].map(|s| &s[start..s.len() - end]);
    let size = changed[0].len() + changed[1].len();
    const LIMIT: usize = 8192;
    // One replacement needs no interning or second diff. Bound the total
    // tokenization work across all the paired lines in a file.
    let single = changed.iter().all(|s| tokens(s).nth(1).is_none());
    let pair = !changed.contains(&"");
    let mut input = InternedInput::default();
    if pair && !single && size <= *budget {
        *budget -= size;
        input.update_before(tokens(changed[0]).take(LIMIT));
        input.update_after(tokens(changed[1]).take(LIMIT));
    }
    if input.before.is_empty() || input.before.len().max(input.after.len()) >= LIMIT {
        let width = changed.map(columns);
        let rename = pair && single && size <= 128;
        if shared == 0 || !rename && (shared < 2 || shared * 2 < width[0] + width[1]) {
            return Default::default();
        }
        return [0, 1].map(|i| -> Highlights {
            let end = at[i] + width[i];
            (end > at[i]).then_some(at[i]..end).into_iter().collect()
        });
    }
    // Count each one-for-one substitution as a single token on each
    // side. This keeps long names from drowning out nearby changes.
    let diff = Diff::compute(Algorithm::Myers, &input);
    let mut marks: [Vec<Range<usize>>; 2] = Default::default();
    let mut cost = 0;
    let mut prev = 0;
    let width = |tokens: &[Token]| {
        tokens
            .iter()
            .map(|&t| columns(input.interner[t]))
            .sum::<usize>()
    };
    for (n, h) in diff.hunks().enumerate() {
        if n >= 24 {
            return Default::default();
        }
        let same = &input.before[prev..h.before.start as usize];
        let gap = width(same);
        let spaces = same.iter().all(|&t| blank(input.interner[t]));
        if !spaces {
            shared += gap;
        }
        prev = h.before.end as usize;
        let rename = h.before.len() == 1 && h.after.len() == 1;
        for (i, (r, parts)) in [(h.before, &input.before), (h.after, &input.after)]
            .into_iter()
            .enumerate()
        {
            at[i] += gap;
            if !r.is_empty() {
                let len = width(&parts[r.start as usize..r.end as usize]);
                // Read several changed words as one edit.
                match marks[i].last_mut() {
                    Some(last) if spaces && last.end + gap == at[i] => last.end += gap + len,
                    _ => marks[i].push(at[i]..at[i] + len),
                }
                at[i] += len;
                cost += if rename { 1 } else { len };
            }
        }
    }
    if shared >= 2 && 2 * shared >= cost {
        marks.map(Vec::into_boxed_slice)
    } else {
        Default::default()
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

// Letters and digits. Brackets and separators match by accident.
fn substance(s: &str) -> usize {
    s.chars().filter(|c| c.is_alphanumeric()).count()
}

struct Alignment<'a> {
    lines: &'a [Vec<Line>; 2],
    rows: &'a mut Vec<Row>,
    // Unchanged lines inside the current block.
    kept: Vec<(usize, usize)>,
    // Pairs of lines that can still be weighed in this file.
    budget: usize,
}

impl Alignment<'_> {
    fn push(&mut self, a: Option<usize>, b: Option<usize>) {
        let same = a.zip(b).is_some_and(|(a, b)| {
            let [old, new] = [&self.lines[0][a], &self.lines[1][b]];
            self.kept.binary_search(&(a, b)).is_ok()
                || old.raw == new.raw && old.ending == new.ending && substance(&old.raw) > 6
        });
        self.rows.push(Row {
            a,
            b,
            changed: !same,
        });
    }

    // Every source line appears exactly once, including additions or
    // removals with no opposite line.
    fn pair(&mut self, mut l: Range<usize>, mut r: Range<usize>, passages: &[Passage]) {
        let (m, n) = (l.len(), r.len());
        let cells = m.saturating_mul(n);
        if cells > self.budget && !passages.is_empty() {
            // Line up the shared text and weigh only what is between.
            let (mut i, mut j) = (l.start, r.start);
            for p in passages {
                let [old, new] = p.lines.clone();
                self.pair(i..old.start, j..new.start, &[]);
                (i, j) = (old.end, new.end);
                self.pair(old, new, &[]);
            }
            return self.pair(i..l.end, j..r.end, &[]);
        }
        if cells <= 1 || cells > self.budget {
            while !l.is_empty() || !r.is_empty() {
                self.push(l.next(), r.next());
            }
            return;
        }
        self.budget -= cells;
        // Weighted sequence alignment. Prefer a compact replacement until
        // there is enough common text to justify leaving a gap on one side.
        fn sample(line: &Line) -> &[u8] {
            let bytes = line.raw.trim_ascii().as_bytes();
            &bytes[..bytes.len().min(u128::BITS as usize)]
        }
        let right: Vec<_> = self.lines[1][r.clone()].iter().map(sample).collect();
        let pairs = match_up(m, n, |i, weights| {
            let x = sample(&self.lines[0][l.start + i]);
            let mut masks = [0u128; 256];
            for (i, &byte) in x.iter().enumerate() {
                masks[byte as usize] |= 1 << i;
            }
            let kept = self.kept.iter().find(|row| row.0 == l.start + i);
            for (j, (y, weight)) in right.iter().zip(weights).enumerate() {
                let affinity = affinity(&masks, x, y);
                *weight = 6 + affinity;
                // Pairing an unchanged line differently must gain a lot.
                if kept.is_some_and(|row| row.1 == r.start + j) {
                    *weight += 8 + affinity;
                }
            }
        });
        for [a, b] in pairs {
            self.push(a.map(|i| l.start + i), b.map(|j| r.start + j));
        }
    }
}

// Text that both sides share, however each breaks it into lines.
struct Passage {
    lines: [Range<usize>; 2],
    marks: [Vec<(usize, Range<usize>)>; 2],
    // Lines that are paired with one outside.
    apart: [Vec<usize>; 2],
    // How much text matches here, how much of it the paired lines match on
    // their own, and how much differs.
    shared: usize,
    paired: usize,
    cost: usize,
}

// Join neighboring changes where the text between them says too little.
fn fold(hunks: impl Iterator<Item = Hunk>, join: impl Fn(&Hunk, &Hunk) -> bool) -> Vec<Hunk> {
    let mut folded: Vec<Hunk> = vec![];
    for h in hunks {
        match folded.last_mut() {
            Some(last) if join(last, &h) => {
                last.before.end = h.before.end;
                last.after.end = h.after.end;
            }
            _ => folded.push(h),
        }
    }
    folded
}

// The words of some lines and where each stands.
fn words(lines: &[Line], first: usize, whole: bool) -> (Vec<&str>, Vec<(usize, Range<usize>)>) {
    let mut words = vec![];
    let mut places = vec![];
    for (n, line) in lines.iter().enumerate().map(|(i, line)| (first + i, line)) {
        if whole {
            words.push(line.raw.trim_ascii());
            places.push((n, 0..1));
            continue;
        }
        let start = places.len();
        let mut at = 0;
        let mut parts = tokens(&line.raw).peekable();
        while let Some(word) = parts.next() {
            let from = at;
            at += columns(word);
            // Wrapping a comment also adds or removes its leaders.
            let leader = places.len() == start
                && matches!(word, "//" | "///" | "//!" | "*" | "#")
                && parts.peek().is_none_or(|next| blank(next));
            if !blank(word) && !leader {
                words.push(word);
                places.push((n, from..at));
            }
        }
    }
    (words, places)
}

fn passages(
    lines: &[Vec<Line>; 2],
    l: Range<usize>,
    r: Range<usize>,
    budget: &mut usize,
) -> Vec<Passage> {
    if l.len() * r.len() <= 1 {
        return vec![];
    }
    let block = [&lines[0][l.clone()], &lines[1][r.clone()]];
    let size: usize = block.into_iter().flatten().map(|l| l.raw.len()).sum();
    // An entire reindented file can be one large replacement. Comparing words
    // takes quadratic time at worst, so there look only for identical lines.
    let whole = size > (*budget).min(32 * 1024);
    if !whole {
        *budget -= size;
    }
    let (old, before) = words(block[0], l.start, whole);
    let (new, after) = words(block[1], r.start, whole);
    let (words, places) = ([old, new], [before, after]);
    let mut input = InternedInput::default();
    input.update_before(words[0].iter().copied());
    input.update_after(words[1].iter().copied());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    // Where an addition fits in several places, prefer whole lines.
    diff.postprocess_with_heuristic(&input, |side: &[Token], hunk: Range<u32>, earliest| {
        // This runs for the new side, then for the old one.
        let places = &places[usize::from(std::ptr::eq(side, &*input.after))];
        let whole = |end: &u32| {
            let start = (end - (hunk.end - hunk.start)) as usize;
            start == 0 || places[start - 1].0 != places[start].0
        };
        (earliest..=hunk.end).rev().find(whole).unwrap_or(hunk.end)
    });
    let hunks = fold(diff.hunks(), |last, next| {
        let same = &words[0][last.before.end as usize..next.before.start as usize];
        let size = |h: &Hunk| h.before.len() + h.after.len();
        same.len() <= 3
            && size(last).min(size(next)) >= 6
            && same.iter().all(|word| substance(word) == 0)
    });

    // Matching words tie the lines they stand on together.
    let mut found: Vec<Passage> = vec![];
    let (mut i, mut j) = (0, 0);
    let end = words[0].len() as u32;
    for h in hunks.iter().cloned().chain([Hunk {
        before: end..end,
        after: 0..0,
    }]) {
        while i < h.before.start as usize {
            let at = [places[0][i].0, places[1][j].0];
            if found
                .last()
                .is_none_or(|p| (0..2).all(|side| p.lines[side].end <= at[side]))
            {
                found.push(Passage {
                    lines: at.map(|n| n..n),
                    marks: Default::default(),
                    apart: Default::default(),
                    shared: 0,
                    paired: 0,
                    cost: 0,
                });
            }
            let last = found.last_mut().unwrap();
            for (lines, n) in last.lines.iter_mut().zip(at) {
                lines.end = n + 1;
            }
            last.shared += substance(words[0][i]);
            (i, j) = (i + 1, j + 1);
        }
        (i, j) = (h.before.end as usize, h.after.end as usize);
    }
    for h in &hunks {
        let rename = h.before.len() == 1 && h.after.len() == 1;
        for (side, range) in [&h.before, &h.after].into_iter().enumerate() {
            let mut previous = None;
            for i in range.start as usize..range.end as usize {
                let (n, place) = &places[side][i];
                let next = words[side].get(i + 1);
                // A formatter adds a comma where it breaks a list.
                if words[side][i] == "," && matches!(next, Some(&(")" | "]" | "}" | ">"))) {
                    continue;
                }
                let Some(p) = holding(&found, side, *n) else {
                    continue;
                };
                let p = &mut found[p];
                p.cost += if rename { 1 } else { place.len() };
                match p.marks[side].last_mut() {
                    Some((_, last)) if previous == Some(n) => last.end = place.end,
                    _ => p.marks[side].push((*n, place.clone())),
                }
                previous = Some(n);
            }
        }
    }
    found
}

// The passage that a line belongs to.
fn holding(passages: &[Passage], side: usize, n: usize) -> Option<usize> {
    let i = passages.partition_point(|p| p.lines[side].end <= n);
    passages.get(i)?.lines[side].contains(&n).then_some(i)
}

// Mark what differs between paired lines. If more text matches when a
// passage is read as a whole, it was wrapped or joined, so mark that instead.
fn emphasize(
    lines: &mut [Vec<Line>; 2],
    rows: &[Row],
    mut passages: Vec<Passage>,
    budget: &mut usize,
) {
    for row in rows {
        let (true, Some(i), Some(j)) = (row.changed, row.a, row.b) else {
            continue;
        };
        let [old, new] = [&lines[0][i].raw, &lines[1][j].raw];
        let marks = intraline(old, new, budget);
        let found = [(0, i), (1, j)].map(|(side, n)| holding(&passages, side, n));
        if found[0] != found[1] {
            // Reading one of them as part of a passage would leave the other
            // marked against a line that no longer says the same.
            for (side, (found, n)) in found.into_iter().zip([i, j]).enumerate() {
                if let Some(p) = found {
                    passages[p].apart[side].push(n);
                }
            }
        } else if let Some(p) = found[0]
            && (marks.iter().any(|m| !m.is_empty()) || old.trim_ascii() == new.trim_ascii())
        {
            let mut at = 0;
            for c in old.chars() {
                passages[p].paired +=
                    usize::from(c.is_alphanumeric() && !marks[0].iter().any(|m| m.contains(&at)));
                at += if c == '\t' { 4 } else { 1 };
            }
        }
        [lines[0][i].highlights, lines[1][j].highlights] = marks;
    }
    for p in passages {
        if p.shared <= p.paired || p.lines.iter().all(|l| l.len() == 1) {
            continue;
        }
        let alike = p.shared >= 2 && 2 * p.shared >= p.cost;
        for (side, marks) in p.marks.into_iter().enumerate() {
            let together = |n: &usize| !p.apart[side].contains(n);
            for n in p.lines[side].clone().filter(together) {
                lines[side][n].highlights = Box::default();
            }
            let runs = marks.chunk_by(|a, b| a.0 == b.0);
            for run in runs.filter(|run| alike && together(&run[0].0)) {
                lines[side][run[0].0].highlights = run.iter().map(|m| m.1.clone()).collect();
            }
        }
    }
}

impl Text {
    pub(crate) fn compare(&mut self, diff: Diff) {
        let Self {
            lines,
            unified,
            split,
            ..
        } = self;
        // Bound the work per file. Editing repeats it for every keystroke.
        const BUDGET: usize = 128 * 1024;
        // A few lines that match inside a rewrite can belong to different
        // statements. Weigh them again together with what surrounds them.
        let blocks = fold(diff.hunks(), |last, next| {
            let same = last.before.end as usize..next.before.start as usize;
            let size = |h: &Hunk| h.before.len() + h.after.len();
            let cells = |old: Range<u32>, new: Range<u32>| old.len() * new.len();
            same.len() <= 3
                && size(last).max(size(next)) >= 8
                && lines[0][same]
                    .iter()
                    .map(|l| substance(&l.raw))
                    .sum::<usize>()
                    <= 24
                && cells(
                    last.before.start..next.before.end,
                    last.after.start..next.after.end,
                ) <= BUDGET / 2
        });
        let mut alignment = Alignment {
            lines,
            rows: split,
            kept: vec![],
            budget: BUDGET,
        };
        let same = |rows: &mut Vec<Row>, a: Range<usize>, b: usize| {
            rows.extend(a.zip(b..).map(|(a, b)| Row {
                a: Some(a),
                b: Some(b),
                changed: false,
            }));
        };
        let mut text = BUDGET;
        let mut compared = vec![];
        let (mut i, mut j) = (0, 0);
        for block in blocks {
            let l = block.before.start as usize..block.before.end as usize;
            let r = block.after.start as usize..block.after.end as usize;
            same(alignment.rows, i..l.start, j);
            (i, j) = (l.end, r.end);
            let start = alignment.rows.len();
            alignment.kept = (l.clone().filter(|&a| !diff.is_removed(a as u32)))
                .zip(r.clone().filter(|&b| !diff.is_added(b as u32)))
                .collect();
            let found = passages(lines, l.clone(), r.clone(), &mut text);
            alignment.pair(l, r, &found);
            compared.push((start..alignment.rows.len(), found));
        }
        same(alignment.rows, i..lines[0].len(), j);
        let mut budget = BUDGET;
        for (rows, found) in compared {
            emphasize(lines, &split[rows], found, &mut budget);
        }
        // Removed lines come before the added ones of the same change.
        for run in split.chunk_by(|a, b| a.changed == b.changed) {
            if run[0].changed {
                let (a, b) = (run.iter().copied(), run.iter().copied());
                unified.extend(a.filter(|r| r.a.is_some()).map(|r| Row { b: None, ..r }));
                unified.extend(b.filter(|r| r.b.is_some()).map(|r| Row { a: None, ..r }));
            } else {
                unified.extend(run);
            }
        }
    }
}
