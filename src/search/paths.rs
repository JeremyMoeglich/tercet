//! Resolve literal paths and rank Go to file results. Disk results stay
//! independent of the comparison, even when it can supply change labels.
use super::{Hit, fuzzy};
use crate::{
    files::{self, Files, Walk},
    git::{self, Snapshot},
};
use anyhow::{Context, Result};
use nucleo_matcher::{Config, pattern::CaseMatching};
use std::{
    borrow::Cow,
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

// A numeric suffix may be part of a filename. Try the literal name
// before interpreting one or two suffixes as line and column.
pub fn locations(input: &str) -> impl Iterator<Item = (&str, Option<usize>, usize)> {
    std::iter::successors(Some((input, None, 0)), |(name, line, _)| {
        let (prefix, n) = name.rsplit_once(':')?;
        // A range opens at its first line.
        let n = match n.split_once('-') {
            Some((first, last)) if last.parse::<usize>().is_ok() => first,
            _ => n,
        };
        Some((
            prefix,
            Some(n.parse::<usize>().ok()?.saturating_sub(1)),
            line.unwrap_or(0),
        ))
    })
    .take(3)
}

pub fn location(input: &str) -> (&str, Option<usize>, usize) {
    match bracket(input) {
        // A lone number is more often a copy, such as report(1).
        Some((name, line, Some(column))) => (name, Some(line), column),
        _ => locations(input).last().unwrap(),
    }
}

fn number(text: &str) -> Option<usize> {
    Some(text.trim().parse::<usize>().ok()?.saturating_sub(1))
}

// Some compilers write main.ts(12,5) or main.cpp(12).
fn bracket(text: &str) -> Option<(&str, usize, Option<usize>)> {
    let (name, at) = text.strip_suffix(')')?.rsplit_once('(')?;
    Some(match at.split_once(',') {
        Some((line, column)) => (name, number(line)?, Some(number(column)?)),
        None => (name, number(at)?, None),
    })
}

// The ways to read a path with a position, the literal name first. Web
// links write guide.md#L12.
pub fn readings(text: &str) -> Vec<(Cow<'_, str>, Option<usize>, usize)> {
    let mut list: Vec<_> = locations(text)
        .map(|(name, line, column)| (Cow::Borrowed(name), line, column))
        .collect();
    if let Some((name, line, column)) = bracket(text) {
        list.push((name.into(), Some(line), column.unwrap_or(0)));
    }
    if let Some((name, anchor)) = text.split_once('#') {
        let line = anchor.strip_prefix('L').and_then(|n| number(digits(n)));
        list.push((name.into(), line, 0));
    }
    for i in 0..list.len() {
        let (name, line, column) = &list[i];
        if name.contains('%')
            && let Ok(decoded) = percent_encoding::percent_decode_str(name).decode_utf8()
        {
            let decoded = Cow::Owned(decoded.into_owned());
            list.push((decoded, *line, *column));
        }
    }
    list.retain(|(name, ..)| !name.is_empty());
    list
}

pub fn digits(text: &str) -> &str {
    let end = text.find(|c: char| !c.is_ascii_digit());
    &text[..end.unwrap_or(text.len())]
}

pub const LIMIT: usize = 200;
const RECENT: &str = "Recent";

// The files Git lists for a folder on disk, in order. The rest are
// ignored or newer than the listing. Without one, nothing is set apart.
#[derive(Clone, Copy)]
pub struct Project<'a>(&'a [String]);

impl Project<'_> {
    pub fn has(&self, path: &str) -> bool {
        let listed = |p: &str| self.0.binary_search_by(|q| q.as_str().cmp(p)).is_ok();
        // A submodule is listed like a file, any other repository as a folder.
        self.0.is_empty()
            || listed(path)
            || path
                .match_indices('/')
                .any(|(i, _)| listed(&path[..i]) || listed(&path[..=i]))
    }

    pub fn has_folder(&self, dir: &str) -> bool {
        let inside = format!("{dir}/");
        let start = self.0.partition_point(|p| *p < inside);
        self.0.get(start).is_some_and(|p| p.starts_with(&inside)) || self.has(dir)
    }
}

// Keep at most the best 200 paths, even when every file in a large
// dependency tree matches. Empty queries stop at the first page.
fn rank_paths(
    query: &str,
    disk: Option<Project>,
    overlay: Option<&Snapshot>,
    recent: &[String],
    visit: impl FnOnce(&mut dyn FnMut(&str, Option<&git::Change>) -> bool),
) -> Vec<Hit> {
    let (query, line, column) = location(query);
    let ignored = |path: &str| disk.is_some_and(|project| !project.has(path));
    // The latest first.
    let visited = |path: &str| recent.iter().rev().position(|p| p == path);
    let hit = |path: String| Hit {
        line,
        column,
        disk: disk.is_some(),
        ignored: ignored(&path),
        preview: visited(&path).map_or("", |_| RECENT).into(),
        ..Hit::file(path)
    };
    if query.is_empty() {
        let mut results = Vec::new();
        visit(&mut |path, _| {
            results.push(hit(path.to_owned()));
            results.len() < LIMIT
        });
        return results;
    }
    let mut score = fuzzy(query, CaseMatching::Smart, Config::DEFAULT.match_paths());
    // A renamed file can match under either name.
    let mut rank = |path: &str, name: &str, changed: bool| {
        // Only a whole path puts what Git ignores before the project.
        // Filenames, stems and prefixes beat fuzzy matches. Within each of
        // those, prefer what the reader just had open and then changes, so
        // typing the dot in `lib.rs` doesn't send either down the list.
        if name == query {
            return Some((true, true, 0, None, changed, 0));
        }
        let fuzzy = score(name)?;
        let own = !ignored(path);
        let file = name.rsplit('/').next().unwrap();
        let exact = if file.eq_ignore_ascii_case(query) {
            3
        } else if file
            .rsplit_once('.')
            .is_some_and(|(stem, _)| stem.eq_ignore_ascii_case(query))
        {
            2
        } else if file
            .get(..query.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(query))
        {
            1
        } else {
            0
        };
        let recent = visited(path).filter(|_| exact > 0);
        let changed = exact > 0
            && (changed
                || overlay.is_some_and(|s| {
                    s.changes
                        .get(path)
                        .is_some_and(|c| c.kind != 'D' && c.modes[1] != git::GITLINK)
                }));
        Some((false, own, exact, recent, changed, fuzzy))
    };
    let mut best = std::collections::BinaryHeap::<(_, usize, String)>::new();
    visit(&mut |path, change| {
        let old = change.and_then(|c| c.old.as_deref()).filter(|p| *p != path);
        let score = rank(path, path, change.is_some());
        if let Some(score) = score.max(old.and_then(|p| rank(path, p, true))) {
            let rank = std::cmp::Reverse(score);
            if best.len() < LIMIT
                || best
                    .peek()
                    .is_some_and(|(r, n, p)| (rank, path.len(), path) < (*r, *n, p.as_str()))
            {
                best.push((rank, path.len(), path.to_owned()));
                if best.len() > LIMIT {
                    best.pop();
                }
            }
        }
        true
    });
    best.into_sorted_vec()
        .into_iter()
        .map(|(_, _, path)| hit(path))
        .collect()
}

// The Changes list includes both names of a rename and deleted files.
// An explicit snapshot lists only paths in the requested revision.
pub fn files(
    s: &Snapshot,
    query: &str,
    changes: bool,
    recent: &[String],
    cancel: impl Fn() -> bool,
) -> Vec<Hit> {
    rank_paths(query, None, (!changes).then_some(s), recent, |add| {
        if changes {
            for (i, (path, change)) in s.changes.iter().enumerate() {
                if i % 1024 == 0 && cancel() || !add(path, Some(change)) {
                    return;
                }
            }
        }
        // Both sets are sorted, so skip duplicates in one linear pass.
        let mut changed = s.changes.keys().peekable();
        for (i, path) in s.files.iter().enumerate() {
            if i % 1024 == 0 && cancel() {
                break;
            }
            if changes {
                while changed.next_if(|p| *p < path).is_some() {}
                if changed.next_if_eq(&path).is_some() {
                    continue;
                }
            }
            if !add(path, None) {
                break;
            }
        }
    })
}

// One open picker can reuse complete listings between keystrokes.
#[derive(Default)]
pub struct Listing {
    // NUL separates every possible name without an allocation per path.
    names: OnceLock<Box<str>>,
    project: OnceLock<Vec<String>>,
}

// The filesystem decides which paths exist. Git only helps to order them.
#[derive(Default)]
pub struct DiskPaths {
    pub listing: Arc<Listing>,
    pub comparison: Option<Arc<Snapshot>>,
}

impl DiskPaths {
    pub fn project(&self, root: &Path, cancel: impl Fn() -> bool) -> Project<'_> {
        if let Some(s) = &self.comparison {
            return Project(&s.files);
        }
        let known = &self.listing.project;
        if known.get().is_none() {
            // The results matter more than their order if Git stalls.
            let start = Instant::now();
            let late = || cancel() || start.elapsed() > Duration::from_secs(3);
            let files = git::listed(root, late).unwrap_or_default();
            if cancel() {
                return Project(&[]);
            }
            let _ = known.set(files);
        }
        Project(known.get().map_or(&[], Vec::as_slice))
    }
}

// Opening Go to file should work even if the root contains only folders.
// Offer shallow files first. Typing a name searches the whole tree.
fn suggestions(
    root: &Path,
    project: Project,
    cancel: &impl Fn() -> bool,
    mut add: impl FnMut(&str) -> bool,
) -> Option<String> {
    const FOLDERS: usize = 32;
    let mut folders = vec![String::new()];
    let mut full = false;
    let mut error = None;
    for i in 0..FOLDERS {
        if i == folders.len() || full || cancel() {
            break;
        }
        let prefix = std::mem::take(&mut folders[i]);
        let dir = root.join(files::relative(&prefix));
        let warning = files::walk(&dir, cancel, |name, ty, _| {
            if ty.is_dir() {
                let path = format!("{prefix}{name}");
                if folders.len() < FOLDERS && !name.starts_with('.') && project.has_folder(&path) {
                    folders.push(path + "/");
                }
            } else if !add(&format!("{prefix}{name}")) {
                full = true;
                return Walk::Stop;
            }
            Walk::Skip
        });
        error = error.or(warning);
    }
    error
}

pub fn disk_files(
    root: &Path,
    query: &str,
    recent: &[String],
    disk: &DiskPaths,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    let mut warning = None;
    let names = &disk.listing.names;
    let project = disk.project(root, &cancel);
    let comparison = disk.comparison.as_deref();
    let hits = rank_paths(query, Some(project), comparison, recent, |add| {
        if location(query).0.is_empty() {
            warning = suggestions(root, project, &cancel, |path| add(path, None));
            return;
        }
        if let Some(list) = names.get() {
            for path in list.split_terminator('\0') {
                if cancel() || !add(path, None) {
                    break;
                }
            }
            return;
        }
        let mut list = Some(String::new());
        warning = files::walk(root, &cancel, |path, ty, _| {
            if ty.is_dir() {
                return Walk::Descend;
            }
            if let Some(buf) = &mut list {
                if buf.len() + path.len() < 8 << 20 {
                    buf.push_str(path);
                    buf.push('\0');
                } else {
                    list = None;
                }
            }
            if add(path, None) {
                Walk::Skip
            } else {
                Walk::Stop
            }
        });
        if let Some(list) = list
            && warning.is_none()
            && !cancel()
        {
            let _ = names.set(list.into_boxed_str());
        }
    });
    if hits.is_empty()
        && let Some(error) = warning
    {
        anyhow::bail!("{error}");
    }
    Ok(hits)
}

pub fn literal(source: &Files, name: &str, changes: bool) -> Option<Hit> {
    match source {
        Files::Folder(root) => files::listed_file(root, name).then(|| Hit {
            disk: true,
            ..Hit::file(name)
        }),
        Files::Comparison(s) => Some(Hit {
            base: [false, true]
                .into_iter()
                .find(|&base| (!base || changes) && s.path_key(name, base).is_some())?,
            ..Hit::file(name)
        }),
    }
}

fn resolve_path(source: &Files, path: &Path, changes: bool, quoted: bool) -> Result<Option<Hit>> {
    let real;
    let path = if !path.is_absolute() {
        path.strip_prefix(".").unwrap_or(path)
    } else if let Ok(inside) = path.strip_prefix(source.root()) {
        inside
    } else {
        // The way here can lead through a link.
        real = path.canonicalize().unwrap_or_default();
        let Ok(inside) = real.strip_prefix(source.root()) else {
            return Ok(files::display(path)
                .filter(|_| real.is_file())
                .map(|name| Hit {
                    disk: true,
                    external: true,
                    ..Hit::file(name)
                }));
        };
        inside
    };
    let key = files::display(path).context("Invalid file path")?;
    // A literal backslash takes priority over a displayed byte escape.
    let mut hit = literal(source, &key, changes);
    if !quoted
        && hit.is_none()
        && let Some(name) = path.to_str()
        && files::native(name).to_str().is_none()
    {
        hit = literal(source, name, changes);
    }
    Ok(hit)
}

pub fn lookup(
    source: &Files,
    query: &str,
    changes: bool,
    recent: &[String],
    disk: &DiskPaths,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    let path = Path::new(query);
    let quoted = query.starts_with('"');
    let explicit = quoted || path.is_absolute() || path.starts_with(".");
    // On disk an exact match also avoids walking the dependency tree.
    if explicit || query.contains(['/', ':', '\\']) {
        for (name, line, column) in readings(query) {
            let Some(path) = files::unquote(&name) else {
                continue;
            };
            if let Some(hit) = resolve_path(source, &path, changes, quoted)? {
                return Ok(vec![Hit {
                    line,
                    column,
                    ..hit
                }]);
            }
        }
        if explicit {
            return Ok(vec![]);
        }
    }
    #[cfg(windows)]
    let query = &query.replace('\\', "/");
    let mut hits = match source {
        Files::Comparison(s) => files(s, query, changes, recent, &cancel),
        Files::Folder(root) => disk_files(root, query, recent, disk, &cancel)?,
    };
    if !query.is_empty() || cancel() {
        return Ok(hits);
    }
    // Nothing has been typed that would find these.
    let mut first = vec![];
    for path in recent {
        let exists = match source {
            Files::Comparison(s) => {
                changes && s.changes.contains_key(path) || s.files.binary_search(path).is_ok()
            }
            Files::Folder(root) => files::listed_file(root, path),
        };
        if exists {
            first.push(Hit {
                disk: matches!(source, Files::Folder(_)),
                preview: RECENT.into(),
                ..Hit::file(path)
            });
        }
    }
    hits.retain(|h| !first.iter().any(|r| r.path == h.path));
    first.extend(hits);
    first.truncate(LIMIT);
    Ok(first)
}
