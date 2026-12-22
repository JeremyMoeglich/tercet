//! Align arrays and JSON Lines without changing either source's indices.
use super::{
    index::{Pair, Part},
    input,
};
use anyhow::{Result, ensure};
use imara_diff::{Algorithm, Diff, Hunk, InternedInput};
use indexmap::IndexSet;
use serde_json::value::RawValue;

pub(super) fn scalar_id(key: &str) -> bool {
    matches!(key.as_bytes().first(), Some(b'"' | b'-' | b'0'..=b'9'))
}

// Use only an explicit, unique scalar id. A name or title is useful for
// display but isn't evidence that two records are the same.
fn ids<'a>(items: &[&'a RawValue]) -> Option<IndexSet<&'a str>> {
    #[derive(serde::Deserialize)]
    struct Record<'a> {
        #[serde(borrow)]
        id: &'a RawValue,
    }
    let mut ids = IndexSet::new();
    for item in items {
        if !item.get().starts_with('{') {
            return None;
        }
        let record: Record<'_> = serde_json::from_str(item.get()).ok()?;
        let key = record.id.get();
        if !scalar_id(key) || !ids.insert(key) {
            return None;
        }
    }
    Some(ids)
}

// Comments have been masked. Ignore whitespace between tokens without
// materializing another compact copy of each record.
#[derive(Default, Eq)]
struct Content<'a>(&'a str);

impl PartialEq for Content<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 || input::tokens(self.0).eq(input::tokens(other.0))
    }
}

impl std::hash::Hash for Content<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for token in input::tokens(self.0) {
            token.hash(state);
        }
    }
}

// A gap has unpaired members on one or both sides. Everything between
// gaps is paired in order. Don't allocate a list of pairs for a large array.
fn gaps([before, after]: &[Vec<&RawValue>; 2]) -> Vec<Hunk> {
    if before.is_empty() || after.is_empty() {
        return Vec::new();
    }
    let start = before
        .iter()
        .zip(after)
        .take_while(|(a, b)| a.get() == b.get())
        .count();
    let before = &before[start..];
    let after = &after[start..];
    let tail = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(a, b)| a.get() == b.get())
        .count();
    let before = &before[..before.len() - tail];
    let after = &after[..after.len() - tail];
    if before.is_empty() && after.is_empty() {
        return Vec::new();
    }
    let mut input = InternedInput::default();
    let keyed = if let Some(a) = ids(before)
        && let Some(b) = ids(after)
    {
        if a.iter().eq(b.iter()) {
            return Vec::new();
        }
        input.update_before(a.into_iter().map(Content));
        input.update_after(b.into_iter().map(Content));
        true
    } else {
        input.update_before(before.iter().map(|v| Content(v.get())));
        input.update_after(after.iter().map(|v| Content(v.get())));
        false
    };
    Diff::compute(Algorithm::Histogram, &input)
        .hunks()
        // Between unchanged anchors, compare substitutions by position
        // only if the lengths match and no record ids contradict them.
        .filter(|h| keyed || h.before.len() != h.after.len())
        .map(|mut h| {
            for r in [&mut h.before, &mut h.after] {
                r.start += start as u32;
                r.end += start as u32;
            }
            h
        })
        .collect()
}

pub(super) fn align<'a>(
    arrays: [Vec<&'a RawValue>; 2],
) -> Result<impl ExactSizeIterator<Item = (Part, Pair<'a>)>> {
    ensure!(
        arrays.iter().all(|a| a.len() <= i32::MAX as usize),
        "Too many JSON array items"
    );
    let gaps = gaps(&arrays);
    let len = if arrays[1].is_empty() {
        arrays[0].len()
    } else {
        arrays[1].len() + gaps.iter().map(|h| h.before.len()).sum::<usize>()
    };
    let mut gaps = gaps.into_iter().peekable();
    let mut at = [0u32; 2];
    let mut items = arrays.map(Vec::into_iter);
    Ok((0..len).map(move |_| {
        let key = Part::Item(at);
        let mut pair = [None; 2];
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
    }))
}
