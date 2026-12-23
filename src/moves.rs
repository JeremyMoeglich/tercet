// Git pairs files. Independently pair distinctive runs of lines across those
// identities. Index both whole sides, including the parts that stayed put:
// a retained copy makes an anchor ambiguous and must not imply a move.
use crate::{
    git::{Objects, Snapshot},
    pages::{Format, Source},
};
use imara_diff::{Diff, InternedInput};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    io::Read,
    ops::Range,
    sync::Arc,
};

pub type Links = HashMap<String, Vec<Link>>;
#[derive(Clone, Debug)]
pub struct Link {
    pub side: usize,
    pub here: Range<usize>,
    pub key: String,
    pub path: String,
    pub there: Range<usize>,
    pub edited: bool,
    rows: Arc<[(u32, Option<u32>)]>,
}
impl Link {
    // Blank lines are deliberately absent from the correspondence.
    pub fn edited_at(&self, line: usize) -> bool {
        self.edited
            && self
                .rows
                .binary_search_by_key(&(line as u32), |r| r.0)
                .is_ok_and(|i| self.rows[i].1.is_none())
    }

    pub fn direction(&self) -> &'static str {
        if self.side == 0 { "to" } else { "from" }
    }

    pub fn destination(&self, line: usize) -> usize {
        let n = self.rows.partition_point(|r| r.0 <= line as u32);
        self.rows[..n]
            .iter()
            .rev()
            .find_map(|&(here, there)| {
                there.map(|t| (t as usize + line - here as usize).min(self.there.end - 1))
            })
            .unwrap_or(self.there.start)
    }
    pub fn label(&self) -> String {
        format!(
            "L{}–{}   {}   {}:{}–{}{}",
            self.here.start + 1,
            self.here.end,
            self.direction(),
            self.path,
            self.there.start + 1,
            self.there.end,
            if self.edited { "   · edited" } else { "" }
        )
    }
}
pub fn at(links: &[Link], side: usize, line: usize) -> Option<&Link> {
    let n = links.partition_point(|l| (l.side, l.here.start) <= (side, line));
    links
        .get(n.checked_sub(1)?)
        .filter(|l| l.side == side && l.here.contains(&line))
}

struct File<'a> {
    key: &'a str,
    path: [&'a str; 2],
    lines: [Vec<Line>; 2],
}
struct Line {
    hash: u64,
    number: u32,
    weight: u16,
    changed: bool,
}
const MAX_INPUT: u64 = 16 * 1024 * 1024;
const MAX_LINES: usize = 1_000_000;

fn read(mut source: Source, hash: &RandomState, left: usize) -> Option<Vec<Line>> {
    if source.size > MAX_INPUT || source.guess() != Format::Text {
        return None;
    }
    let encoding = source.encoding(0);
    source
        .input
        .take(MAX_INPUT + 1 - source.prefix.len() as u64)
        .read_to_end(&mut source.prefix)
        .ok()?;
    if source.prefix.len() as u64 > MAX_INPUT {
        return None;
    }
    let (text, errors) = encoding.decode_with_bom_removal(&source.prefix);
    if errors {
        return None;
    }
    let mut lines = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if lines.len() > left {
            break;
        }
        let weight = if line.chars().filter(|c| c.is_alphanumeric()).take(3).count() == 3 {
            line.len().min(80) as u16
        } else {
            0
        };
        lines.push(Line {
            hash: hash.hash_one(line),
            number: i as u32,
            weight,
            changed: true,
        });
    }
    Some(lines)
}

// Anchor once with individual lines (survives small edits), then with
// three-line context (disambiguates repeated expressions). Never enumerate
// all pairs of occurrences of common text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Anchor {
    a: u32,
    b: u32,
    i: u32,
    j: u32,
}
fn anchors(files: &[File], width: usize, hits: &mut Vec<Anchor>) {
    let mut keys = Vec::new();
    for (f, file) in files.iter().enumerate() {
        for (side, lines) in file.lines.iter().enumerate() {
            for (i, w) in lines.windows(width).enumerate() {
                if w[0].weight == 0 {
                    continue;
                }
                let key = if width == 1 {
                    w[0].hash
                } else {
                    w[0].hash ^ w[1].hash.rotate_left(21) ^ w[2].hash.rotate_left(42)
                };
                keys.push((key, side as u32, f as u32, i as u32));
            }
        }
    }
    keys.sort_unstable();
    for group in keys.chunk_by(|x, y| x.0 == y.0) {
        if let &[(_, 0, a, i), (_, 1, b, j)] = group
            && a != b
        {
            let from = &files[a as usize].lines[0][i as usize..];
            let to = &files[b as usize].lines[1][j as usize..];
            if (0..width).all(|k| from[k].hash == to[k].hash) {
                for k in 0..width as u32 {
                    let old = &from[k as usize];
                    let new = &to[k as usize];
                    if old.weight > 0 && old.changed && new.changed {
                        hits.push(Anchor {
                            a,
                            b,
                            i: i + k,
                            j: j + k,
                        });
                    }
                }
            }
        }
    }
}

struct Candidate {
    files: [usize; 2],
    ranges: [Range<usize>; 2],
    score: usize,
}

fn line_diff(a: &[Line], b: &[Line]) -> Diff {
    let mut input = InternedInput::default();
    input.update_before(a.iter().map(|l| l.hash));
    input.update_after(b.iter().map(|l| l.hash));
    crate::diff::compute(&input)
}

// Diff the linked fragments against one another. Keep a bidirectional map
// back to physical line numbers, including after insertions and blank lines.
fn correspondence(a: &[Line], b: &[Line]) -> [Vec<(u32, Option<u32>)>; 2] {
    let mut before: Vec<_> = a.iter().map(|l| (l.number, None)).collect();
    let mut after: Vec<_> = b.iter().map(|l| (l.number, None)).collect();
    let diff = line_diff(a, b);
    let mut j = 0;
    for (i, r) in before.iter_mut().enumerate() {
        if diff.is_removed(i as u32) {
            continue;
        }
        while diff.is_added(j as u32) {
            j += 1
        }
        r.1 = Some(after[j].0);
        after[j].1 = Some(r.0);
        j += 1;
    }
    [before, after]
}
fn candidate(files: &[File], chain: &[Anchor]) -> Option<Candidate> {
    let first = chain[0];
    let last = *chain.last()?;
    let ids = [first.a as usize, first.b as usize];
    let a = &files[ids[0]].lines[0];
    let b = &files[ids[1]].lines[1];
    let (i, j) = (first.i as usize, first.j as usize);
    let (mut x, mut y) = (last.i as usize + 1, last.j as usize + 1);
    // Include surrounding syntax, but don't absorb a repeated neighbouring function.
    while x < a.len()
        && y < b.len()
        && a[x].weight == 0
        && a[x].hash == b[y].hash
        && a[x].changed
        && b[y].changed
    {
        x += 1;
        y += 1
    }
    let score = chain
        .iter()
        .map(|h| a[h.i as usize].weight as usize)
        .sum::<usize>();
    if chain.len() < 3 || score < 40 || chain.len() * 2 < (x - i).max(y - j) {
        return None;
    }
    Some(Candidate {
        files: ids,
        ranges: [i..x, j..y],
        score,
    })
}
fn pair(files: &[File], cancel: &impl Fn() -> bool) -> Links {
    let mut hits = vec![];
    for width in [1, 3] {
        anchors(files, width, &mut hits);
        if cancel() {
            return Links::new();
        }
    }
    hits.sort_unstable();
    hits.dedup();
    let mut candidates = hits
        .chunk_by(|a, b| {
            a.a == b.a
                && a.b == b.b
                && (1..=4).contains(&(b.i - a.i))
                && (1..=4).contains(&b.j.saturating_sub(a.j))
        })
        .filter_map(|chain| candidate(files, chain))
        .collect::<Vec<_>>();
    candidates.sort_by_key(|c| std::cmp::Reverse(c.score));
    let mut used: Vec<_> = files
        .iter()
        .map(|f| f.lines.each_ref().map(|lines| vec![false; lines.len()]))
        .collect();
    let mut result = Links::new();
    for c in candidates {
        if (0..2).any(|s| used[c.files[s]][s][c.ranges[s].clone()].contains(&true)) {
            continue;
        }
        let ranges: [_; 2] = std::array::from_fn(|s| {
            let r = c.ranges[s].clone();
            let lines = &files[c.files[s]].lines[s];
            used[c.files[s]][s][r.clone()].fill(true);
            lines[r.start].number as usize..lines[r.end - 1].number as usize + 1
        });
        let rows = correspondence(
            &files[c.files[0]].lines[0][c.ranges[0].clone()],
            &files[c.files[1]].lines[1][c.ranges[1].clone()],
        );
        let edited = rows.iter().flatten().any(|r| r.1.is_none());
        for (side, map) in rows.into_iter().enumerate() {
            let other = &files[c.files[1 - side]];
            result
                .entry(files[c.files[side]].key.to_owned())
                .or_default()
                .push(Link {
                    side,
                    here: ranges[side].clone(),
                    key: other.key.to_owned(),
                    path: other.path[1 - side].to_owned(),
                    there: ranges[1 - side].clone(),
                    edited,
                    rows: map.into(),
                });
        }
    }
    for links in result.values_mut() {
        links.sort_by_key(|l| (l.side, l.here.start))
    }
    result
}

pub fn detect(s: &Snapshot, cancel: impl Fn() -> bool) -> Links {
    let eligible = || {
        s.changes.iter().filter(|(_, c)| {
            !c.deferred && c.conflict.is_none() && !c.modes.contains(&crate::git::GITLINK)
        })
    };
    if !(2..=5000).contains(&eligible().count())
        || !eligible().any(|(_, c)| c.kind != 'A')
        || !eligible().any(|(_, c)| c.kind != 'D')
    {
        return Links::new();
    }
    let Ok(mut blobs) = Objects::new(&s.root) else {
        return Links::new();
    };
    let hash = RandomState::new();
    let mut files = vec![];
    let mut left = MAX_LINES;
    for (key, ch) in eligible() {
        if cancel() {
            return Links::new();
        }
        let path = [ch.old.as_deref().unwrap_or(key), key.as_str()];
        let mut lines = [Vec::new(), Vec::new()];
        for (side, rev) in [Some(s.left.as_str()), s.right.as_deref()]
            .into_iter()
            .enumerate()
        {
            if ch.kind == ['A', 'D'][side] {
                continue;
            }
            let src = if let Some(rev) = rev {
                match blobs.read(rev, path[side], MAX_INPUT) {
                    Ok(Some(bytes)) => Some(Source::bytes(bytes)),
                    Ok(None) => None,
                    Err(_) => return Links::new(),
                }
            } else {
                Source::disk(&s.root, path[side]).ok()
            };
            let Some(data) = src.and_then(|source| read(source, &hash, left)) else {
                // Both sides must be accounted for before calling a move.
                lines = [vec![], vec![]];
                break;
            };
            if data.len() > left {
                return Links::new();
            }
            lines[side] = data;
        }
        let count = lines[0].len() + lines[1].len();
        if count > left {
            return Links::new();
        }
        left -= count;
        // A unique three-line window can include an unchanged import or
        // signature. Keep it as context but only link actual removals/additions.
        let [before, after] = &mut lines;
        if !before.is_empty() && !after.is_empty() {
            let diff = line_diff(before, after);
            for (i, line) in before.iter_mut().enumerate() {
                line.changed = diff.is_removed(i as u32)
            }
            for (i, line) in after.iter_mut().enumerate() {
                line.changed = diff.is_added(i as u32)
            }
        }
        if count != 0 {
            files.push(File { key, path, lines })
        }
    }
    pair(&files, &cancel)
}
