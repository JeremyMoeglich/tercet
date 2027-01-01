//! Compare the contents of all changed files: how much each one changed, code
//! that moved or was copied between or within them and edits that many of them
//! repeat. Read each file once for all of it.
use crate::{
    document::Comparison,
    format,
    git::{COMPARED, Change, Counts, Snapshot, Stats},
    marks,
    moves::{self, Kind, Link},
    pages::Versions,
    repeats::{self, Repeated, Repeats},
};
use anyhow::Result;
use imara_diff::Diff;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::RandomState,
    io::Read,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

const MAX_INPUT: u64 = 16 * 1024 * 1024;
const MAX_LINES: usize = 1_000_000;

/// What the files have to do with each other.
#[derive(Default)]
pub struct Findings {
    /// Counted with the diff on the page. Only a file with lines has counts.
    pub stats: Stats,
    pub remaining: Remaining,
    pub repeats: Repeats,
    pub overlaps: Overlaps,
    /// Some lines that moved or repeat an edit aren't told apart. There are
    /// too many to look for those, or to send them.
    pub partial: bool,
}

/// How many of the changed lines neither moved nor only repeat an edit.
pub type Remaining = HashMap<String, usize>;
pub type Overlaps = HashMap<String, Arc<Overlap>>;

/// Where the lines of one changed file come from, as far as that is known.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Overlap {
    pub links: Vec<Link>,
    // Those on each side to which nothing happened but a repeated edit.
    repeated: [Vec<u32>; 2],
    // Whether the file was added or deleted and most of it moved.
    moved: bool,
    // What was read from disk.
    version: Option<u64>,
    // The same for other contents than the page has.
    next: Option<Box<Overlap>>,
}

impl Overlap {
    /// How many lines this says something about.
    pub fn lines(&self) -> usize {
        let moved: usize = self.links.iter().map(|link| link.here.len()).sum();
        moved + self.repeated.iter().map(Vec::len).sum::<usize>()
    }

    /// Whether the lines are those of a page with these contents.
    pub fn describes(&self, page: Option<u64>) -> bool {
        self.version.zip(page).is_none_or(|(a, b)| a == b)
    }

    /// The page can be ahead of the comparison or behind it. Hold on to what is
    /// known about its lines until both have the same.
    pub fn wait_for(&mut self, page: Option<u64>, old: Option<Arc<Self>>) {
        if !self.describes(page)
            && let Some(old) = old.filter(|o| o.version == page)
        {
            let next = std::mem::replace(self, Arc::unwrap_or_clone(old));
            self.next = Some(Box::new(next));
        }
    }

    /// Until an edited file is compared again, its lines stay what they were.
    pub fn follow(
        &mut self,
        [before, after]: [Option<u64>; 2],
        to: impl Fn(usize) -> Option<usize>,
    ) {
        if let Some(next) = self.next.take_if(|n| n.version == after) {
            *self = *next;
        } else if before != after && self.version.is_some() && self.version == before {
            self.version = after;
            let lines = self.repeated[1].iter();
            let lines = lines.filter_map(|&n| Some(to(n as usize)? as u32));
            self.repeated[1] = lines.collect();
            // A block can change its place.
            self.repeated[1].sort_unstable();
            self.links.retain_mut(|l| l.follow(&to));
            self.links.sort_by_key(|l| (l.side, l.here.start));
        }
    }
}

/// Ordered by how much of the reader's attention a line needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    Same,
    /// It changed, but was read elsewhere.
    Known,
    Changed,
}

/// `diff` tells whether the line changed, or is None for a file shown on its own.
/// There, code that only changed its place within the file reads as any other.
pub fn mark(
    overlap: Option<&Overlap>,
    side: usize,
    line: usize,
    diff: Option<bool>,
) -> (Mark, Option<&Link>) {
    let link = overlap.and_then(|o| moves::at(&o.links, side, line));
    let link = link.filter(|l| diff.unwrap_or(!l.within || l.kind == Kind::Copy));
    // In a new file that mostly comes from elsewhere, what is new stands out.
    let changed = diff.unwrap_or(overlap.is_some_and(|o| o.moved));
    let repeated =
        || overlap.is_some_and(|o| o.repeated[side].binary_search(&(line as u32)).is_ok());
    let mark = match link.filter(|l| l.kind != Kind::Copy) {
        Some(link) if !link.edited_at(line) => Mark::Known,
        None if !changed => Mark::Same,
        _ if repeated() => Mark::Known,
        _ => Mark::Changed,
    };
    (mark, link)
}

/// Finds nothing if it is cancelled.
pub fn find(s: &Snapshot, cancel: impl Fn() -> bool + Sync) -> Result<Findings> {
    let hash = RandomState::new();
    let lines = AtomicUsize::new(0);
    let files = read(s, &cancel, |path, change, file| {
        let left = MAX_LINES.saturating_sub(lines.load(Ordering::Relaxed));
        let names = [change.old.as_deref().unwrap_or(path), path];
        let texts = file.texts.each_ref().map(String::as_str);
        let moved = moves::File::new(path, names, texts, &file.diff, &hash, left);
        lines.fetch_add(moved.count(), Ordering::Relaxed);
        let version = s.right.is_none();
        let version = version.then(|| marks::version(&file.bytes[1])).flatten();
        let sides = file.bytes.each_ref().map(Vec::as_slice);
        let edits = repeats::File::new(path, change, sides, version);
        let hunks: Vec<_> = file.diff.hunks().map(|h| [h.before, h.after]).collect();
        ((path, change, version, file.counts(), hunks), moved, edits)
    })?;
    let (mut seen, mut moved, mut edits) = (vec![], vec![], vec![]);
    for (file, lines, edited) in files {
        seen.push(file);
        moved.push(lines);
        edits.push(edited);
    }
    // A move is only certain if no other file has the same code.
    let partial = lines.into_inner() > MAX_LINES;
    let mut links = if partial {
        Default::default()
    } else {
        moves::find(&moved, &cancel)
    };
    if cancel() {
        return Ok(Findings::default());
    }
    let repeated = Repeated::new(&edits);
    let mut found = Findings {
        repeats: Repeats::find(&edits, &repeated),
        partial,
        ..Default::default()
    };
    for ((path, change, version, counts, hunks), edits) in seen.into_iter().zip(&edits) {
        let links = links.remove(path).unwrap_or_default();
        let moved = links.iter().filter(|l| l.kind != Kind::Copy);
        let moved: usize = moved.map(|l| l.here.len()).sum();
        let whole = counts.filter(|_| matches!(change.kind, 'A' | 'D'));
        let overlap = Overlap {
            links,
            repeated: repeated.lines(edits),
            moved: whole.is_some_and(|c| moved * 2 > c.plus + c.minus),
            version,
            next: None,
        };
        if let Some(counts) = counts {
            let left = |&(side, line): &(usize, u32)| {
                mark(Some(&overlap), side, line as usize, Some(true)).0 == Mark::Changed
            };
            let changed = hunks.into_iter().flat_map(|[before, after]| {
                let lines = |side| move |line| (side, line);
                before.map(lines(0)).chain(after.map(lines(1)))
            });
            let remaining = changed.filter(left).count();
            found.remaining.insert(path.to_owned(), remaining);
            found.stats.insert(path.to_owned(), counts);
        }
        found.overlaps.insert(path.to_owned(), Arc::new(overlap));
    }
    Ok(found)
}

/// Only how much each file changed.
pub fn count(s: &Snapshot, cancel: impl Fn() -> bool + Sync) -> Result<Stats> {
    let files = read(s, &cancel, |path, _, file| {
        Some((path.to_owned(), file.counts()?))
    })?;
    Ok(files.into_iter().flatten().collect())
}

/// Both versions of a changed file. One that was added or deleted has an empty
/// side. Any other than a text file is only here if it moved as it was.
struct File {
    bytes: [Vec<u8>; 2],
    text: bool,
    texts: [String; 2],
    diff: Diff,
}

impl File {
    fn counts(&self) -> Option<Counts> {
        self.text.then(|| Counts {
            plus: self.diff.count_additions() as usize,
            minus: self.diff.count_removals() as usize,
        })
    }

    // Both sides must be accounted for before calling a move.
    fn read(
        versions: &mut Versions,
        s: &Snapshot,
        path: &str,
        change: &Change,
    ) -> Result<Option<Self>> {
        let mut texts = [const { String::new() }; 2];
        let mut bytes = [vec![], vec![]];
        let mut text = true;
        for side in 0..2 {
            if change.kind == ['A', 'D'][side] {
                continue;
            }
            let base = side == 0;
            let source = match versions.up_to(MAX_INPUT, base, path, &|| false) {
                // A file on disk can be locked or gone. Git has all of them.
                Err(_) if s.folder(base).is_some() => None,
                source => source?,
            };
            let Some(mut source) = source else {
                return Ok(None);
            };
            text &= format::is_text(source.sample());
            if !text && change.kind != 'R' {
                return Ok(None);
            }
            let encoding = source.encoding(0);
            let rest = MAX_INPUT + 1 - source.prefix.len() as u64;
            let read = source.input.take(rest).read_to_end(&mut source.prefix);
            if read.is_err() || source.prefix.len() as u64 > MAX_INPUT {
                return Ok(None);
            }
            if text {
                let (text, _) = encoding.decode_with_bom_removal(&source.prefix);
                texts[side] = text.into_owned();
            }
            bytes[side] = source.prefix;
        }
        if !text && bytes[0] != bytes[1] {
            return Ok(None);
        }
        let diff = Comparison::Exact.diff(texts[0].as_bytes(), texts[1].as_bytes());
        Ok(Some(Self {
            bytes,
            text,
            texts,
            diff,
        }))
    }
}

// Visits every file that can be compared. The results keep the order of the list.
fn read<'a, T: Send>(
    s: &'a Snapshot,
    cancel: &(impl Fn() -> bool + Sync),
    visit: impl Fn(&'a str, &'a Change, File) -> T + Sync,
) -> Result<Vec<T>> {
    let changes: Vec<_> = s.changes.iter().filter(|(_, c)| c.countable()).collect();
    if changes.len() > COMPARED {
        return Ok(vec![]);
    }
    // Git answers one question at a time, so ask from several threads.
    let cores = thread::available_parallelism().map_or(1, |n| n.get());
    let threads = changes.len().div_ceil(16).min(cores).min(4);
    let next = AtomicUsize::new(0);
    let done = Mutex::new(vec![]);
    let run = || -> Result<()> {
        let mut versions = Versions::new(s);
        let mut files = vec![];
        while !cancel() {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some((path, change)) = changes.get(i) else {
                break;
            };
            if let Some(file) = File::read(&mut versions, s, path, change)? {
                files.push((i, visit(path, change, file)));
            }
        }
        done.lock().unwrap().append(&mut files);
        Ok(())
    };
    thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
        let results = workers.into_iter().map(|w| w.join().unwrap());
        results.collect::<Result<()>>()
    })?;
    let mut files = done.into_inner().unwrap();
    files.sort_unstable_by_key(|f| f.0);
    Ok(files.into_iter().map(|f| f.1).collect())
}

#[test]
fn an_overlap_describes_the_page() {
    let found = |version, repeated: [&[u32]; 2]| Overlap {
        repeated: repeated.map(<[u32]>::to_vec),
        version: Some(version),
        ..Default::default()
    };
    let mut page = found(1, [&[1], &[1, 4]]);
    let edit = |line| (line != 1).then_some(line + 2);
    // The page and the comparison can each be the first to notice it.
    for _ in 0..2 {
        page.follow([Some(1), Some(2)], edit);
        assert_eq!(page.repeated, [vec![1], vec![6]]);
    }
    // One that comes too late has other line numbers.
    let mut late = found(1, [&[1], &[1, 4]]);
    late.wait_for(Some(2), Some(page.into()));
    assert_eq!(late.repeated, [vec![1], vec![6]]);
    // One that is ahead comes with the page it belongs to.
    let mut ahead = found(3, [&[1], &[8]]);
    ahead.wait_for(Some(2), Some(late.into()));
    assert_eq!(ahead.repeated, [vec![1], vec![6]]);
    ahead.follow([Some(2), Some(3)], edit);
    assert_eq!(ahead.repeated, [vec![1], vec![8]]);
    assert!(ahead.describes(Some(3)) && !ahead.describes(Some(4)));
}
