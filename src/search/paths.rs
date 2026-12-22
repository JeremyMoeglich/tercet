//! Resolve literal paths and rank Go to file results. Disk results stay
//! independent of the comparison, even when it can supply change labels.
use super::{Hit, fuzzy};
use crate::{
    document::Mode,
    files::{self, Files, Walk},
    git::{self, Snapshot},
};
use anyhow::{Context, Result};
use nucleo_matcher::{Config, pattern::CaseMatching};
use std::path::Path;

// A numeric suffix may be part of a filename. Try the literal name
// before interpreting one or two suffixes as line and column.
fn locations(input: &str) -> impl Iterator<Item = (&str, Option<usize>, usize)> {
    std::iter::successors(Some((input, None, 0)), |(name, line, _)| {
        let (prefix, n) = name.rsplit_once(':')?;
        Some((
            prefix,
            Some(n.parse::<usize>().ok()?.saturating_sub(1)),
            line.unwrap_or(0),
        ))
    })
    .take(3)
}

pub fn location(input: &str) -> (&str, Option<usize>, usize) {
    locations(input).last().unwrap()
}

pub const LIMIT: usize = 200;

// Keep at most the best 200 paths, even when every file in a large
// dependency tree matches. Empty queries stop at the first page.
fn rank_paths(
    query: &str,
    base: bool,
    disk: bool,
    overlay: Option<&Snapshot>,
    visit: impl FnOnce(&mut dyn FnMut(&str, Option<&git::Change>) -> bool),
) -> Vec<Hit> {
    let (query, line, column) = location(query);
    let hit = |path| Hit {
        line,
        column,
        base,
        disk,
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
    let mut rank = |path: &str, changed: bool| {
        // Exact paths, filenames, stems and prefixes beat fuzzy matches.
        // Prefer changes within each group so typing the dot in `lib.rs`
        // doesn't send the file under review down the list.
        if path == query {
            return Some((4, changed, 0));
        }
        let fuzzy = score(path)?;
        let name = path.rsplit('/').next().unwrap();
        let exact = if name.eq_ignore_ascii_case(query) {
            3
        } else if name
            .rsplit_once('.')
            .is_some_and(|(stem, _)| stem.eq_ignore_ascii_case(query))
        {
            2
        } else if name
            .get(..query.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(query))
        {
            1
        } else {
            0
        };
        let preferred = exact > 0
            && (changed
                || overlay.is_some_and(|s| {
                    s.changes
                        .get(path)
                        .is_some_and(|c| c.kind != 'D' && c.modes[1] != git::GITLINK)
                }));
        Some((exact, preferred, fuzzy))
    };
    let mut best = std::collections::BinaryHeap::<(_, usize, String)>::new();
    visit(&mut |path, change| {
        let old = change.and_then(|c| c.old.as_deref()).filter(|p| *p != path);
        if let Some(score) = rank(path, change.is_some()).max(old.and_then(|p| rank(p, true))) {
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

// A changed path is keyed by its name on the right, even when the
// picker is listing an older revision. Apply this to recent files too.
fn change_path<'a>(path: &'a str, change: &'a git::Change, base: bool) -> Option<&'a str> {
    if base {
        (change.kind != 'A').then_some(change.old.as_deref().unwrap_or(path))
    } else {
        Some(path)
    }
}

pub fn files(s: &Snapshot, query: &str, mode: Mode, cancel: impl Fn() -> bool) -> Vec<Hit> {
    let base = mode == Mode::Previous;
    let overlay = (mode == Mode::Current).then_some(s);
    rank_paths(query, base, false, overlay, |add| {
        // Lead with the comparison, including deletions and both names
        // of a rename. A previous-only view lists just the original names.
        if mode != Mode::Current {
            for (i, (path, change)) in s.changes.iter().enumerate() {
                if i % 1024 == 0 && cancel() {
                    return;
                }
                if let Some(path) = change_path(path, change, base)
                    && !add(path, Some(change))
                {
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
            if mode != Mode::Current {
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

// One open file picker can reuse a complete listing between keystrokes.
// NUL separates every possible name without an allocation per path.
pub type DiskNames = std::sync::Arc<std::sync::OnceLock<Box<str>>>;

// The filesystem decides which paths exist. An already available
// comparison can improve their order without blocking discovery on Git.
#[derive(Default)]
pub struct DiskPaths {
    pub names: DiskNames,
    pub comparison: Option<std::sync::Arc<Snapshot>>,
}

// Opening Go to file should work even if the root contains only folders.
// Offer shallow files first. Typing a name searches the whole tree.
fn suggestions(
    root: &Path,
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
                if folders.len() < FOLDERS && !name.starts_with('.') {
                    folders.push(format!("{prefix}{name}/"));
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
    disk: &DiskPaths,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    let mut warning = None;
    let names = &disk.names;
    let hits = rank_paths(query, false, true, disk.comparison.as_deref(), |add| {
        if location(query).0.is_empty() {
            warning = suggestions(root, &cancel, |path| add(path, None));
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

impl Files {
    fn literal(&self, name: &str, mode: Mode) -> Option<Hit> {
        match self {
            Self::Folder(root) => files::listed_file(root, name).then(|| Hit {
                disk: true,
                ..Hit::file(name)
            }),
            Self::Comparison(s) => Some(Hit {
                base: [false, true].into_iter().find(|&base| {
                    (mode == Mode::Compare || base == (mode == Mode::Previous))
                        && s.path_key(name, base).is_some()
                })?,
                ..Hit::file(name)
            }),
        }
    }

    fn resolve_path(&self, path: &Path, mode: Mode, quoted: bool) -> Result<Option<Hit>> {
        let path = if path.is_absolute() {
            path.strip_prefix(self.root())
                .context("Path is outside this scope")?
        } else {
            path.strip_prefix(".").unwrap_or(path)
        };
        let key = files::display(path).context("Invalid file path")?;
        // A literal backslash takes priority over a displayed byte escape.
        let mut hit = self.literal(&key, mode);
        if !quoted
            && hit.is_none()
            && let Some(name) = path.to_str()
            && files::native(name).to_str().is_none()
        {
            hit = self.literal(name, mode);
        }
        Ok(hit)
    }

    pub fn paths(
        &self,
        query: &str,
        mode: Mode,
        recent: Vec<String>,
        disk: &DiskPaths,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        let path = Path::new(query);
        let quoted = query.starts_with('"');
        let explicit = quoted || path.is_absolute() || path.starts_with(".");
        // On disk an exact match also avoids walking the dependency tree.
        if explicit || query.contains(['/', ':', '\\']) {
            for (name, line, column) in locations(query) {
                let Some(path) = files::unquote(name) else {
                    continue;
                };
                if let Some(hit) = self.resolve_path(&path, mode, quoted)? {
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
        let mut hits = match self {
            Self::Comparison(s) => files(s, query, mode, &cancel),
            Self::Folder(root) => disk_files(root, query, disk, &cancel)?,
        };
        if recent.is_empty() || cancel() {
            return Ok(hits);
        }
        let base = mode == Mode::Previous;
        let mut first = vec![];
        for path in recent {
            let name = match self {
                Self::Comparison(s)
                    if mode != Mode::Current
                        && let Some(change) = s.changes.get(&path) =>
                {
                    change_path(&path, change, base)
                }
                Self::Comparison(s) => s
                    .files
                    .binary_search(&path)
                    .is_ok()
                    .then_some(path.as_str()),
                Self::Folder(root) => files::listed_file(root, &path).then_some(path.as_str()),
            };
            if let Some(name) = name {
                first.push(Hit {
                    base,
                    disk: matches!(self, Self::Folder(_)),
                    preview: "Recent".into(),
                    ..Hit::file(name)
                });
            }
        }
        hits.retain(|h| !first.iter().any(|r| r.path == h.path));
        first.extend(hits);
        first.truncate(LIMIT);
        Ok(first)
    }
}
