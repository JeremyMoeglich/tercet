//! Compare the contents of all changed files: how much each one changed, code
//! that moved between or within them and edits that many of them repeat. Read
//! each file once for all of it.
use crate::{
    document::Comparison,
    format,
    git::{COMPARED, Change, Counts, Snapshot, Stats},
    marks,
    moves::{self, Links},
    pages::Versions,
    repeats::{self, Repeats},
};
use anyhow::Result;
use imara_diff::Diff;
use std::{
    hash::RandomState,
    io::Read,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

const MAX_INPUT: u64 = 16 * 1024 * 1024;
const MAX_LINES: usize = 1_000_000;

/// What is known as soon as the files have been read.
pub struct Findings {
    /// Counted with the diff on the page. Only a file with lines has counts.
    pub stats: Stats,
    pub repeats: Repeats,
}

/// Hands over the first findings while it goes on to look for moves, which
/// takes longer. Finds nothing if Git can't be read.
pub fn find(
    s: &Snapshot,
    cancel: impl Fn() -> bool + Sync,
    found: impl FnOnce(Result<Findings>),
) -> Links {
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
        let repeated = repeats::File::new(path, change, sides, version);
        (file.counts().map(|c| (path.to_owned(), c)), moved, repeated)
    });
    if cancel() {
        return Links::new();
    }
    let files = match files {
        Ok(files) => files,
        Err(e) => {
            found(Err(e));
            return Links::new();
        }
    };
    let mut stats = Stats::new();
    let (mut moved, mut repeated) = (vec![], vec![]);
    for (counts, file, edits) in files {
        stats.extend(counts);
        moved.push(file);
        repeated.extend(edits);
    }
    found(Ok(Findings {
        stats,
        repeats: Repeats::find(&repeated),
    }));
    // A move is only certain if no other file has the same code.
    if lines.into_inner() > MAX_LINES {
        return Links::new();
    }
    moves::find(&moved, &cancel)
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
    let changes: Vec<_> = s
        .changes
        .iter()
        .filter(|(_, c)| !c.deferred && c.conflict.is_none() && !c.repository())
        .collect();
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
