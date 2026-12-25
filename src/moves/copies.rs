//! New code that says the same as other code of the changed files. Every line
//! of it has to, so that the claim holds, and enough of them do something that
//! one function could have served both places.
use super::{File, Kind, Line, Link};

const STATEMENTS: usize = 10;

/// Many places import, list, configure and explain the same things for good
/// reasons. A formatter can spread one such literal over any number of lines.
pub fn statement(line: &str) -> bool {
    let import = ["import ", "from ", "use ", "using "];
    let comment = ["//", "#", "--"];
    let line = line.trim_start_matches(['}', ' ']);
    let begins = |words: &[&str]| words.iter().any(|w| line.starts_with(w));
    !(line.ends_with(',') || begins(&import) || begins(&comment) || begins(&["case ", "| "]))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    file: usize,
    line: usize,
}

/// Returns each link with the file it is in. Code that moved is left out.
pub fn find(files: &[File], moved: &[[Vec<bool>; 2]]) -> Vec<(usize, Link)> {
    let mut windows = vec![];
    for (file, f) in files.iter().enumerate().filter(|(_, f)| f.code) {
        for (side, lines) in f.lines.iter().enumerate() {
            for line in 0..lines.len() {
                if let Some(hash) = window(&lines[line..]) {
                    windows.push((hash, side, Place { file, line }));
                }
            }
        }
    }
    windows.sort_unstable();
    let lines = |p: Place| &files[p.file].lines[1][p.line..];
    let length = |here: Place, there: Place| {
        // Something that repeats has no end of its own.
        let limit = match here.file == there.file {
            true => here.line.abs_diff(there.line),
            false => usize::MAX,
        };
        let moved = &moved[here.file][1][here.line..];
        let same = |((a, b), moved): &((&Line, &Line), &bool)| {
            a.hash == b.hash && !**moved && (a.hunk.is_some() || !a.statement)
        };
        let pairs = lines(here).iter().zip(lines(there)).zip(moved);
        let same = pairs.take(limit).take_while(same);
        let last = same.enumerate().filter(|(_, ((a, _), _))| a.hunk.is_some());
        last.last().map_or(0, |(i, _)| i + 1)
    };
    let mut pairs = vec![];
    for group in windows.chunk_by(|a, b| a.0 == b.0) {
        let (old, new) = group.split_at(group.partition_point(|w| w.1 == 0));
        // Code that was already there as often, and moved, is no news.
        if new.len() <= old.len().max(1) {
            continue;
        }
        let kept = new.iter().position(|w| lines(w.2)[0].hunk.is_none());
        for (i, w) in new.iter().enumerate() {
            for n in [kept, i.checked_sub(1), Some(i + 1)].into_iter().flatten() {
                if n != i
                    && let Some(there) = new.get(n)
                {
                    pairs.push((w.2, kept == Some(n), there.2));
                }
            }
        }
    }
    pairs.sort_unstable();
    let mut found = vec![];
    let mut end = Place { file: 0, line: 0 };
    for pairs in pairs.chunk_by(|a, b| a.0 == b.0) {
        let here = pairs[0].0;
        if here < end {
            continue;
        }
        // Of places that share as much, prefer one that was there before.
        let ranked = pairs.iter().map(|p| (length(here, p.2), p.1, p.2));
        let (len, _, there) = ranked.max().unwrap();
        let [a, b] = [here, there].map(|p| &lines(p)[..len]);
        if a.iter().filter(|l| l.statement).count() < STATEMENTS {
            continue;
        }
        end = Place {
            line: here.line + len,
            ..here
        };
        let [from, to] = [a, b].map(|l| l[0].number as usize..l[len - 1].number as usize + 1);
        let rows = a.iter().zip(b).map(|(a, b)| (a.number, Some(b.number)));
        found.push((
            here.file,
            Link {
                side: 1,
                here: from,
                path: files[there.file].path[1].to_owned(),
                there: to,
                edited: false,
                reindented: false,
                within: here.file == there.file,
                kind: Kind::Copy,
                rows: rows.collect(),
            },
        ));
    }
    found
}

// Identifies the shortest code from here on that is long enough.
fn window(lines: &[Line]) -> Option<u64> {
    let mut left = STATEMENTS;
    let mut hash = 0_u64;
    for line in lines.iter().take_while(|_| lines[0].statement) {
        hash = (hash.rotate_left(5) ^ line.hash).wrapping_mul(0x517c_c1b7_2722_0a95);
        left -= usize::from(line.statement);
        if left == 0 {
            return Some(hash);
        }
    }
    None
}
