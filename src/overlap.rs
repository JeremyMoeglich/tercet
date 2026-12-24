//! Compare the changed files with each other: code that moved between them
//! and edits that many of them repeat. Both need every file, so read each
//! one once.
use crate::{
    format::Format,
    git::{Change, GITLINK, Objects, Snapshot},
    moves::{self, Links},
    pages::Source,
    repeats::{self, Repeats},
};
use anyhow::Result;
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

type Files<'a> = (Vec<moves::File<'a>>, Vec<repeats::File<'a>>);

/// Hands over the repeated edits as soon as they are known. The moves take
/// longer. Finds nothing if some of the files can't be read.
pub fn find(s: &Snapshot, cancel: impl Fn() -> bool + Sync, found: impl FnOnce(Repeats)) -> Links {
    let files = read(s, &cancel).unwrap_or_default();
    if cancel() {
        return Links::new();
    }
    found(Repeats::find(&files.1));
    moves::find(&files.0, &cancel)
}

fn read<'a>(s: &'a Snapshot, cancel: &(impl Fn() -> bool + Sync)) -> Result<Files<'a>> {
    let changes: Vec<_> = s
        .changes
        .iter()
        .filter(|(_, c)| !c.deferred && c.conflict.is_none() && !c.modes.contains(&GITLINK))
        .collect();
    if !(2..=5000).contains(&changes.len())
        || changes.iter().all(|(_, c)| c.kind == 'A')
        || changes.iter().all(|(_, c)| c.kind == 'D')
    {
        return Ok(Default::default());
    }
    // Git answers one question at a time, so ask from several threads.
    let cores = thread::available_parallelism().map_or(1, |n| n.get());
    let threads = changes.len().div_ceil(16).min(cores).min(4);
    let hash = RandomState::new();
    let (next, lines) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let done = Mutex::new(vec![]);
    let run = || -> Result<()> {
        let mut blobs = s.in_git().then(|| Objects::new(&s.root)).transpose()?;
        let mut files = vec![];
        while !cancel() {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some((key, change)) = changes.get(i) else {
                break;
            };
            let left = MAX_LINES.saturating_sub(lines.load(Ordering::Relaxed));
            if let Some((count, moved, repeated)) =
                file(blobs.as_mut(), s, key, change, &hash, left)?
            {
                lines.fetch_add(count, Ordering::Relaxed);
                files.push((i, moved, repeated));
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
    let mut result = Files::default();
    for (_, moved, repeated) in files {
        result.0.push(moved);
        result.1.extend(repeated);
    }
    // A move is only certain if no other file has the same code.
    if lines.into_inner() > MAX_LINES {
        result.0.clear();
    }
    Ok(result)
}

type File<'a> = (usize, moves::File<'a>, Option<repeats::File<'a>>);

fn file<'a>(
    mut blobs: Option<&mut Objects>,
    s: &Snapshot,
    key: &'a str,
    change: &'a Change,
    hash: &RandomState,
    left: usize,
) -> Result<Option<File<'a>>> {
    let path = [change.old.as_deref().unwrap_or(key), key];
    let mut lines = [vec![], vec![]];
    let mut bytes = [vec![], vec![]];
    for side in 0..2 {
        if change.kind == ['A', 'D'][side] {
            continue;
        }
        let base = side == 0;
        let source = if let (Some(blobs), Some(rev)) = (&mut blobs, s.revision(base)) {
            blobs.read(rev, path[side], MAX_INPUT)?.map(Source::bytes)
        } else {
            Source::version(s, base, path[side], || false).ok()
        };
        // Both sides must be accounted for before calling a move.
        let Some(mut source) = source.filter(|s| s.size <= MAX_INPUT) else {
            return Ok(None);
        };
        if Format::detect(source.sample()) != Format::Text {
            return Ok(None);
        }
        let encoding = source.encoding(0);
        let rest = MAX_INPUT + 1 - source.prefix.len() as u64;
        let read = source.input.take(rest).read_to_end(&mut source.prefix);
        if read.is_err() || source.prefix.len() as u64 > MAX_INPUT {
            return Ok(None);
        }
        let (text, errors) = encoding.decode_with_bom_removal(&source.prefix);
        if errors {
            return Ok(None);
        }
        lines[side] = moves::lines(&text, hash, left);
        bytes[side] = source.prefix;
    }
    let count = lines[0].len() + lines[1].len();
    let version = s
        .right
        .is_none()
        .then(|| crate::files::raw_version(&bytes[1]));
    let repeated = repeats::File::new(key, change, bytes.each_ref().map(Vec::as_slice), version);
    Ok(Some((count, moves::File::new(key, path, lines), repeated)))
}
