//! Rank the files that match a name in Go to file. Disk results stay
//! independent of the comparison, even when it can supply change labels.
use super::{Hit, Progress, fuzzy};
use crate::{
    files::{self, Files, Walk},
    git::{self, Snapshot},
    links,
};
use anyhow::Result;
use nucleo_matcher::{Config, pattern::CaseMatching};
use std::{
    collections::{BinaryHeap, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub const LIMIT: usize = 200;
const RECENT: &str = "Recent";

// The files Git lists for a folder on disk, in order. The rest are
// ignored or newer than the listing. Without one, nothing is set apart.
#[derive(Default, Clone, Copy)]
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
    partial: impl FnMut(Vec<Hit>),
    visit: impl FnOnce(&mut dyn FnMut(&str, Option<&git::Change>) -> bool),
) -> Vec<Hit> {
    let mut progress = Progress::new(partial);
    let (query, line, column) = links::place(query);
    let query = query.as_ref();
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
            progress.update(results.len(), || results.clone());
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
    let mut best = BinaryHeap::<(_, usize, String)>::new();
    let mut accepted = 0;
    let list = |best: BinaryHeap<(_, usize, String)>| -> Vec<Hit> {
        let best = best.into_sorted_vec().into_iter();
        best.map(|(_, _, path)| hit(path)).collect()
    };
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
                accepted += 1;
                best.push((rank, path.len(), path.to_owned()));
                if best.len() > LIMIT {
                    best.pop();
                }
            }
        }
        progress.update(accepted, || list(best.clone()));
        true
    });
    list(best)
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
    let overlay = (!changes).then_some(s);
    // These paths are all known already.
    let partial = |_| {};
    rank_paths(query, None, overlay, recent, partial, |add| {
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

// One open picker reuses what it has read between keystrokes.
#[derive(Default)]
pub struct Listing {
    names: Mutex<Names>,
    project: OnceLock<Vec<String>>,
    id: OnceLock<u64>,
}

impl Listing {
    /// Tells another computer, which does the reading, whether this is still
    /// the same picker.
    pub fn id(&self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        *self.id.get_or_init(|| NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

// More than this is read again for every query.
const KNOWN: usize = 32 << 20;

/// The files of a folder as far as it has been read. The folders at the top
/// come first, because what someone looks for is rarely the deepest file.
/// Whatever the next query is, it goes on from here.
struct Names {
    // NUL separates every possible name without an allocation per path.
    read: String,
    // The folders to read next. Hidden and ignored ones and other file
    // systems wait for the rest. Each path ends in a slash.
    folders: [VecDeque<String>; 2],
    problem: Option<String>,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            read: String::new(),
            folders: [VecDeque::from([String::new()]), VecDeque::new()],
            problem: None,
        }
    }
}

#[cfg(unix)]
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(path.symlink_metadata().ok()?.dev())
}

#[cfg(not(unix))]
fn device(_: &Path) -> Option<u64> {
    None
}

impl Names {
    /// Every name in turn, until one is refused. Without a query the folders
    /// that wait have nothing to offer.
    fn visit(
        &mut self,
        root: &Path,
        project: Project,
        everything: bool,
        cancel: &impl Fn() -> bool,
        mut add: impl FnMut(&str) -> bool,
    ) {
        for path in self.read.split_terminator('\0') {
            if cancel() || !add(path) {
                return;
            }
        }
        let system = device(root);
        // Once there are too many names to keep, the place to go on from
        // stays where it is.
        let mut unkept = None;
        loop {
            if self.read.len() > KNOWN && unkept.is_none() {
                unkept = Some(self.folders.clone());
            }
            let [first, later] = unkept.as_mut().unwrap_or(&mut self.folders);
            let waits = first.is_empty();
            if waits && !everything {
                return;
            }
            let Some(folder) = first.front().or(later.front()).cloned() else {
                return;
            };
            let (mut names, mut folders) = (String::new(), [vec![], vec![]]);
            let dir = root.join(files::relative(&folder));
            let problem = files::walk(&dir, cancel, |name, ty, file| {
                let path = format!("{folder}{name}");
                if ty.is_dir() {
                    let wait = waits
                        || name.starts_with('.')
                        || !project.has_folder(&path)
                        || device(file) != system;
                    folders[usize::from(wait)].push(path + "/");
                } else if !(ty.is_symlink() && file.is_dir()) {
                    names.push_str(&path);
                    names.push('\0');
                }
                Walk::Skip
            });
            // Start this folder over the next time.
            if cancel() {
                return;
            }
            if waits { &mut *later } else { &mut *first }.pop_front();
            let [near, far] = folders;
            first.extend(near);
            later.extend(far);
            self.problem = self.problem.take().or(problem);
            if unkept.is_none() {
                self.read.push_str(&names);
            }
            if !names.split_terminator('\0').all(&mut add) {
                return;
            }
        }
    }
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
            // In a huge repository it takes seconds to find what isn't
            // tracked, but the results matter more than their order.
            let start = Instant::now();
            let late = || cancel() || start.elapsed() > Duration::from_millis(500);
            let files = git::listed(root, true, late);
            let files = files.or_else(|_| git::listed(root, false, &cancel));
            let files = files.unwrap_or_default();
            if cancel() {
                return Project(&[]);
            }
            let _ = known.set(files);
        }
        Project(known.get().map_or(&[], Vec::as_slice))
    }
}

pub fn disk_files(
    root: &Path,
    query: &str,
    recent: &[String],
    disk: &DiskPaths,
    partial: impl FnMut(Vec<Hit>),
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    let project = disk.project(root, &cancel);
    let comparison = disk.comparison.as_deref();
    let mut names = disk.listing.names.lock().unwrap();
    let everything = !links::place(query).0.is_empty();
    let hits = rank_paths(query, Some(project), comparison, recent, partial, |add| {
        names.visit(root, project, everything, &cancel, |path| add(path, None))
    });
    if hits.is_empty()
        && let Some(problem) = &names.problem
    {
        anyhow::bail!("{problem}");
    }
    Ok(hits)
}

pub fn lookup(
    source: &Files,
    query: &str,
    changes: bool,
    recent: &[String],
    disk: &DiskPaths,
    mut partial: impl FnMut(Vec<Hit>),
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    let origin = links::Origin {
        files: source.clone(),
        folders: vec![source.root().to_owned()],
    };
    // On disk an exact match also avoids walking the dependency tree.
    if let Some(hit) = origin.file(query, &cancel) {
        return Ok(vec![hit]);
    }
    #[cfg(windows)]
    let query = &query.replace('\\', "/");
    // Nothing has been typed that would find these.
    let mut first = vec![];
    for path in recent.iter().filter(|_| query.is_empty()) {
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
    let with_recent = |mut hits: Vec<Hit>| {
        hits.retain(|h| !first.iter().any(|r| r.path == h.path));
        hits.splice(0..0, first.iter().cloned());
        hits.truncate(LIMIT);
        hits
    };
    let hits = match source {
        Files::Comparison(s) => {
            let mut hits = files(s, query, changes, recent, &cancel);
            // Git doesn't list what it ignores, such as .env next to an
            // example of it. A folder's name in front leads to the others.
            let (name, ..) = links::place(query);
            if source.live()
                && !hits.iter().any(|h| h.path.eq_ignore_ascii_case(&name))
                && files::listed_file(&s.root, &name)
            {
                let ignored = Hit {
                    disk: true,
                    ignored: true,
                    ..Hit::file(name)
                };
                hits.insert(0, ignored);
            }
            hits
        }
        Files::Folder(root) => {
            let partial = |hits| partial(with_recent(hits));
            disk_files(root, query, recent, disk, partial, &cancel)?
        }
    };
    Ok(with_recent(hits))
}

#[cfg(unix)]
#[test]
fn a_query_goes_on_where_the_last_one_stopped_reading() -> Result<()> {
    use std::{cell::Cell, fs};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for path in [
        ".hidden/a.rs",
        "a/b/c/deep/a.rs",
        "a/b/x.rs",
        "z/a.rs",
        "top.rs",
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap())?;
        fs::write(root.join(path), "")?;
    }
    std::os::unix::fs::symlink("z", root.join("folder.rs"))?;
    std::os::unix::fs::symlink("top.rs", root.join("link.rs"))?;
    let mut names = Names::default();
    let mut find = |everything, last: &str| {
        let (mut found, stop) = (vec![], Cell::new(false));
        let project = Project::default();
        names.visit(root, project, everything, &|| stop.get(), |path| {
            found.push(path.to_owned());
            stop.set(path == last);
            true
        });
        found
    };
    // The next letter arrives as soon as the folders inside are read.
    let own = ["link.rs", "top.rs", "z/a.rs", "a/b/x.rs", "a/b/c/deep/a.rs"];
    assert_eq!(find(true, "top.rs"), own[..2]);
    // Without a query, hidden folders have nothing to offer.
    assert_eq!(find(false, ""), own);
    assert_eq!(find(true, ""), [&own[..], &[".hidden/a.rs"]].concat());
    Ok(())
}
