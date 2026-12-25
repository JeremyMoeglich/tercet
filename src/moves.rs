// Git pairs files. Independently pair distinctive runs of lines, within a file
// or across those identities. Index both whole sides, including the parts that
// stayed put: a retained copy makes an anchor ambiguous and must not imply a move.
// What didn't move can still be a copy, which takes many identical lines.
use crate::language::Purpose;
use imara_diff::{Diff, InternedInput};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    ops::Range,
    sync::Arc,
};

mod copies;

pub type Links = HashMap<String, Vec<Link>>;
// Each line that isn't blank, with its counterpart unless it was edited.
type Counterparts = Vec<(u32, Option<u32>)>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Move,
    /// Only the code around it changed how far it is indented.
    InPlace,
    /// It is new, and the same as other code that is still there.
    Copy,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Link {
    pub side: usize,
    pub here: Range<usize>,
    pub path: String,
    pub there: Range<usize>,
    pub edited: bool,
    pub reindented: bool,
    /// Both ends are in the same file.
    pub within: bool,
    pub kind: Kind,
    rows: Arc<[(u32, Option<u32>)]>,
}
impl Link {
    /// Whether the line was there before, somewhere else.
    pub fn moved_at(&self, line: usize) -> bool {
        self.kind != Kind::Copy && !self.edited_at(line)
    }

    // Blank lines are deliberately absent from the correspondence.
    pub fn edited_at(&self, line: usize) -> bool {
        self.edited
            && self
                .rows
                .binary_search_by_key(&(line as u32), |r| r.0)
                .is_ok_and(|i| self.rows[i].1.is_none())
    }

    /// Where the other end is.
    pub fn relation(&self) -> &'static str {
        match (self.kind, self.side) {
            (Kind::Move, 0) => "Moved to",
            (Kind::Move, _) => "Moved from",
            (Kind::InPlace, 0) => "Reindented to",
            (Kind::InPlace, _) => "Reindented from",
            (Kind::Copy, _) => "Same as",
        }
    }

    /// Whether the other end is in the old version.
    pub fn base(&self) -> bool {
        self.side == 1 && self.kind != Kind::Copy
    }

    /// Goes along with an edit of the new version of its file, given where that
    /// put each line. False if it took away an end of the link.
    pub fn follow(&mut self, to: impl Fn(usize) -> Option<usize>) -> bool {
        let line = |new: bool, line: u32| match new {
            true => to(line as usize).map(|n| n as u32),
            false => Some(line),
        };
        let range = |new: bool, r: &Range<usize>| match new {
            true => Some(to(r.start)?..to(r.end - 1)? + 1).filter(|r| !r.is_empty()),
            false => Some(r.clone()),
        };
        let (here, there) = (self.side == 1, self.within && !self.base());
        let ends = (range(here, &self.here), range(there, &self.there));
        let (Some(a), Some(b)) = ends else {
            return false;
        };
        (self.here, self.there) = (a, b);
        let rows = self.rows.iter();
        let rows = rows.filter_map(|r| Some((line(here, r.0)?, r.1.and_then(|n| line(there, n)))));
        let mut rows: Vec<_> = rows.collect();
        rows.sort_unstable();
        self.rows = rows.into();
        true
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
        let file = if self.within {
            "L"
        } else {
            &format!("{}:", self.path)
        };
        format!(
            "L{}–{}   {} {file}{}–{}{}",
            self.here.start + 1,
            self.here.end,
            self.relation(),
            self.there.start + 1,
            self.there.end,
            self.notes()
        )
    }
    pub fn notes(&self) -> &'static str {
        match (self.reindented && self.kind == Kind::Move, self.edited) {
            (true, true) => " · reindented · edited",
            (true, false) => " · reindented",
            (false, true) => " · edited",
            _ => "",
        }
    }
}

/// What to name for a whole file. Two places within it that lead to each other
/// are named once, going by where moved code went.
pub fn listed(links: &[Link]) -> impl Iterator<Item = &Link> {
    links.iter().filter(|l| {
        let end = (usize::from(!l.base()), l.there.start);
        let back = |o: &Link| o.within && l.here.contains(&o.there.start);
        let named = l.within && end < (l.side, l.here.start);
        l.kind != Kind::InPlace && !(named && at(links, end.0, end.1).is_some_and(back))
    })
}

pub fn at(links: &[Link], side: usize, line: usize) -> Option<&Link> {
    let n = links.partition_point(|l| (l.side, l.here.start) <= (side, line));
    links
        .get(n.checked_sub(1)?)
        .filter(|l| l.side == side && l.here.contains(&line))
}

/// The lines of one changed file that a move could start or end at.
pub struct File<'a> {
    key: &'a str,
    path: [&'a str; 2],
    code: bool,
    lines: [Vec<Line>; 2],
}

impl<'a> File<'a> {
    /// A file that was added or deleted has an empty side. Takes up to one
    /// line past the limit, which is enough to notice.
    pub fn new(
        key: &'a str,
        path: [&'a str; 2],
        texts: [&str; 2],
        diff: &Diff,
        hash: &RandomState,
        limit: usize,
    ) -> Self {
        let mut lines = texts.map(|text| lines(text, hash, limit));
        // A unique three-line window can include an unchanged import or
        // signature. Keep it as context but only link actual removals/additions.
        // Of two blocks that traded places either can be the one that moved.
        // The diff on screen decides.
        for (i, hunk) in diff.hunks().enumerate() {
            for (lines, range) in lines.iter_mut().zip([hunk.before, hunk.after]) {
                let start = lines.partition_point(|l| l.number < range.start);
                for line in &mut lines[start..] {
                    if line.number >= range.end {
                        break;
                    }
                    line.hunk = Some(i);
                }
            }
        }
        Self {
            key,
            path,
            code: Purpose::of(key) == Purpose::Code,
            lines,
        }
    }

    pub fn count(&self) -> usize {
        self.lines.iter().map(Vec::len).sum()
    }
}

struct Line {
    indent: u32,
    hash: u64,
    number: u32,
    weight: u16,
    // The change it belongs to, unless it stayed the same.
    hunk: Option<usize>,
    // Whether it counts towards a copy.
    statement: bool,
}

fn lines(text: &str, hash: &RandomState, limit: usize) -> Vec<Line> {
    let mut comment = false;
    let lines = text.lines().enumerate();
    lines
        .map(|(i, line)| (i, line.len() - line.trim_start().len(), line.trim()))
        .filter(|(.., line)| !line.is_empty())
        .take(limit + 1)
        .map(|(i, indent, line)| {
            let words = line.chars().filter(|c| c.is_alphanumeric());
            let text = words.take(3).count() == 3;
            comment |= line.starts_with("/*");
            let statement = text && !comment && copies::statement(line);
            comment &= !line.contains("*/");
            Line {
                indent: indent as u32,
                hash: hash.hash_one(line),
                number: i as u32,
                weight: if text { line.len().min(80) as u16 } else { 0 },
                hunk: None,
                statement,
            }
        })
        .collect()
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
        if let &[(_, 0, a, i), (_, 1, b, j)] = group {
            let from = &files[a as usize].lines[0][i as usize..];
            let to = &files[b as usize].lines[1][j as usize..];
            if (0..width).all(|k| from[k].hash == to[k].hash) {
                for k in 0..width as u32 {
                    let old = &from[k as usize];
                    let new = &to[k as usize];
                    if old.weight > 0 && old.hunk.is_some() && new.hunk.is_some() {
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

// The line that each one is nested in, unless that is above all of them.
fn parents(lines: &[Line]) -> Vec<Option<usize>> {
    let mut open: Vec<usize> = vec![];
    let nest = |(i, line): (usize, &Line)| {
        while open
            .pop_if(|&mut p| lines[p].indent >= line.indent)
            .is_some()
        {}
        let parent = open.last().copied();
        open.push(i);
        parent
    };
    lines.iter().enumerate().map(nest).collect()
}

// Diff the linked fragments against one another. Keep a bidirectional map
// back to physical line numbers, including after insertions and blank lines.
fn correspondence(a: &[Line], b: &[Line]) -> ([Counterparts; 2], bool) {
    let diff = line_diff(a, b);
    let pairs: Vec<_> = (0..a.len())
        .filter(|&i| !diff.is_removed(i as u32))
        .zip((0..b.len()).filter(|&j| !diff.is_added(j as u32)))
        .collect();
    let mut to = vec![None; a.len()];
    let mut kept = vec![None; b.len()];
    for &(i, j) in &pairs {
        to[i] = Some(j);
        kept[j] = Some(j);
    }
    let above = [parents(a), parents(b)];
    let mut before: Vec<_> = a.iter().map(|l| (l.number, None)).collect();
    let mut after: Vec<_> = b.iter().map(|l| (l.number, None)).collect();
    let mut reindented = false;
    let mut regrouped = None;
    // The last line that isn't nested, up to the next edit.
    let mut outer = None;
    let mut next = (0, 0);
    for (i, j) in pairs {
        let indents = (a[i].indent, b[j].indent);
        reindented |= indents.0 != indents.1;
        if std::mem::replace(&mut next, (i + 1, j + 1)) != (i, j) {
            outer = None;
        }
        // A line that entered or left a loop is an edit where indentation has
        // meaning. A new width of the indentation is not, and a line that was
        // edited speaks for those nested in it.
        let parents = (above[0][i], above[1][j]);
        let same = if parents == (None, None) {
            let (x, y) = outer.unwrap_or(indents);
            let same = (x == indents.0) == (y == indents.1);
            outer = same.then_some(indents);
            same
        } else {
            let old = parents.0.map(|p| to[p]);
            let new = parents.1.map(|p| kept[p]);
            old == new || old == Some(None) || new == Some(None)
        };
        // One mark is enough for all that went along.
        if !same && regrouped.replace(parents) != Some(parents) {
            continue;
        }
        before[i].1 = Some(after[j].0);
        after[j].1 = Some(before[i].0);
    }
    ([before, after], reindented)
}
fn candidate(files: &[File], chain: &[Anchor]) -> Option<Candidate> {
    let first = chain[0];
    let last = *chain.last()?;
    let ids = [first.a as usize, first.b as usize];
    let a = &files[ids[0]].lines[0];
    let (i, j) = (first.i as usize, first.j as usize);
    let (x, y) = (last.i as usize + 1, last.j as usize + 1);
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
pub fn find(files: &[File], cancel: &impl Fn() -> bool) -> Links {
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
    candidates.retain(|c| {
        let sides = c.files.into_iter().zip(&c.ranges).enumerate();
        let free = (sides.clone()).all(|(s, (f, r))| !used[f][s][r.clone()].contains(&true));
        if free {
            sides.for_each(|(s, (f, r))| used[f][s][r.clone()].fill(true));
        }
        free
    });
    // What has no anchor of its own went along with the code it still follows.
    for c in &mut candidates {
        let [a, b] = [0, 1].map(|s| {
            let (file, end) = (c.files[s], c.ranges[s].end);
            let lines = files[file].lines[s][end..].iter();
            let free = lines.zip(&used[file][s][end..]);
            free.take_while(|(line, used)| line.hunk.is_some() && !**used)
        });
        let same = a.zip(b).take_while(|(a, b)| a.0.hash == b.0.hash).count();
        for (s, range) in c.ranges.iter_mut().enumerate() {
            used[c.files[s]][s][range.end..][..same].fill(true);
            range.end += same;
        }
    }
    let mut result = HashMap::<_, Vec<_>>::new();
    let mut placed = HashMap::<_, Vec<[usize; 2]>>::new();
    for c in candidates {
        let ranges: [_; 2] = std::array::from_fn(|s| {
            let r = c.ranges[s].clone();
            let lines = &files[c.files[s]].lines[s];
            // The blank lines below come along.
            let end = lines
                .get(r.end)
                .map_or(lines[r.end - 1].number + 1, |next| next.number);
            lines[r.start].number as usize..end as usize
        });
        let (rows, reindented) = correspondence(
            &files[c.files[0]].lines[0][c.ranges[0].clone()],
            &files[c.files[1]].lines[1][c.ranges[1].clone()],
        );
        let edited = rows.iter().flatten().any(|r| r.1.is_none());
        let within = c.files[0] == c.files[1];
        let [old, new] = [0, 1].map(|s| files[c.files[s]].lines[s][c.ranges[s].start].hunk);
        let mut in_place = within && reindented && old == new;
        if in_place {
            // Of two blocks that traded places, the smaller one moved.
            let others = placed.entry((c.files[0], old)).or_default();
            let at = ranges.each_ref().map(|r| r.start);
            in_place = others.iter().all(|o| (o[0] < at[0]) == (o[1] < at[1]));
            if in_place {
                others.push(at);
            }
        }
        for (side, map) in rows.into_iter().enumerate() {
            let other = &files[c.files[1 - side]];
            result
                .entry(files[c.files[side]].key.to_owned())
                .or_default()
                .push(Link {
                    side,
                    here: ranges[side].clone(),
                    path: other.path[1 - side].to_owned(),
                    there: ranges[1 - side].clone(),
                    edited,
                    reindented,
                    within,
                    kind: if in_place { Kind::InPlace } else { Kind::Move },
                    rows: map.into(),
                });
        }
    }
    for (file, link) in copies::find(files, &used) {
        let key = files[file].key.to_owned();
        result.entry(key).or_default().push(link);
    }
    result
        .into_iter()
        .map(|(key, mut links)| {
            links.sort_by_key(|l| (l.side, l.here.start));
            (key, links)
        })
        .collect()
}
