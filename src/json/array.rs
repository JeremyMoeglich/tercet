//! Align arrays and JSON Lines without changing either source's indices.
use super::{
    index::{Pair, Part},
    input,
};
use anyhow::{Result, ensure};
use imara_diff::{Hunk, InternedInput};
use indexmap::{IndexMap, IndexSet};
use serde_json::value::RawValue;

pub(super) fn scalar_id(key: &str) -> bool {
    matches!(key.as_bytes().first(), Some(b'"' | b'-' | b'0'..=b'9'))
}

// Use only an explicit scalar id. A name or title is useful for
// display but isn't evidence that two records are the same.
fn id(item: &RawValue) -> Option<&str> {
    #[derive(serde::Deserialize)]
    struct Record<'a> {
        #[serde(borrow)]
        id: &'a RawValue,
    }
    if !item.get().starts_with('{') {
        return None;
    }
    let record: Record<'_> = serde_json::from_str(item.get()).ok()?;
    Some(record.id.get()).filter(|id| scalar_id(id))
}

fn unique_ids<'a>(items: &[&'a RawValue]) -> Option<IndexSet<&'a str>> {
    let mut ids = IndexSet::new();
    let unique = items.iter().all(|v| id(v).is_some_and(|id| ids.insert(id)));
    unique.then_some(ids)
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

// The keys and values of a record, numbered and in no order, to weigh it
// against others.
struct Record<'a> {
    id: Option<&'a str>,
    words: Vec<usize>,
}

impl<'a> Record<'a> {
    fn new(item: &'a RawValue, counts: &mut IndexMap<&'a str, usize>) -> Self {
        let mut words = Vec::new();
        for token in input::tokens(item.get()).filter(|t| !"{}[]:,".contains(t)) {
            let word = counts.entry(token);
            words.push(word.index());
            *word.or_default() += 1;
        }
        words.sort_unstable();
        Self {
            id: id(item),
            words,
        }
    }

    // Two records go together if more than half of their words are the same.
    // Records of one kind share their keys, so what is rare counts for more.
    fn likeness(&self, other: &Self, rarity: &[u32]) -> u32 {
        if self.id.zip(other.id).is_some_and(|(a, b)| a != b) {
            return 0;
        }
        let (mut i, mut j, mut shared, mut weight) = (0, 0, 0, 1);
        while let (Some(a), Some(b)) = (self.words.get(i), other.words.get(j)) {
            if a == b {
                shared += 1;
                weight += rarity[*a];
            }
            (i, j) = (i + usize::from(a <= b), j + usize::from(b <= a));
        }
        let alike = shared * 4 > self.words.len() + other.words.len();
        if alike { weight } else { 0 }
    }
}

// Split a run of changed records at those that are still recognizable.
fn split(hunk: Hunk, [before, after]: [&[&RawValue]; 2], budget: &mut usize) -> Vec<Hunk> {
    let before = &before[hunk.before.start as usize..hunk.before.end as usize];
    let after = &after[hunk.after.start as usize..hunk.after.end as usize];
    if !(2..*budget).contains(&(before.len() * after.len())) {
        return vec![hunk];
    }
    let mut counts = IndexMap::new();
    let [old, new] = [before, after].map(|items| {
        let records = items.iter().map(|v| Record::new(v, &mut counts));
        records.collect::<Vec<_>>()
    });
    let words = |records: &[Record]| records.iter().map(|r| r.words.len() + 4).sum::<usize>();
    let work = words(&old) * new.len() + words(&new) * old.len();
    if work > *budget {
        return vec![hunk];
    }
    *budget -= work;
    let total = (old.len() + new.len()) as f32;
    let rarity = counts.values().map(|&n| (total / n as f32).log2() * 4.0);
    let rarity: Vec<_> = rarity.map(|bits| bits as u32).collect();
    let pairs = crate::diff::match_up(old.len(), new.len(), |i, weights| {
        for (weight, new) in weights.iter_mut().zip(&new) {
            *weight = old[i].likeness(new, &rarity);
        }
    });
    let mut hunks = Vec::new();
    let mut start = [hunk.before.start, hunk.after.start];
    let ends = pairs
        .into_iter()
        .filter_map(|[a, b]| Some([hunk.before.start + a? as u32, hunk.after.start + b? as u32]));
    for [i, j] in ends.chain([[hunk.before.end, hunk.after.end]]) {
        hunks.push(Hunk {
            before: start[0]..i,
            after: start[1]..j,
        });
        start = [i + 1, j + 1];
    }
    hunks
}

// A gap has unpaired members on one or both sides. Everything between
// gaps is paired in order. Don't allocate a list of pairs for a large array.
fn gaps([before, after]: &[Vec<&RawValue>; 2], budget: &mut usize) -> Vec<Hunk> {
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
    let keyed = if let Some(a) = unique_ids(before)
        && let Some(b) = unique_ids(after)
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
    crate::diff::compute(&input)
        .hunks()
        .flat_map(|h| match keyed {
            true => vec![h],
            false => split(h, [before, after], budget),
        })
        // Between these anchors, compare substitutions by position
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
    budget: &mut usize,
) -> Result<impl ExactSizeIterator<Item = (Part, Pair<'a>)> + use<'a>> {
    ensure!(
        arrays.iter().all(|a| a.len() <= i32::MAX as usize),
        "Too many JSON array items"
    );
    let gaps = gaps(&arrays, budget);
    Ok(crate::diff::align(arrays, gaps).map(|(at, pair)| (Part::Item(at), pair)))
}
