use crate::git::{self, Compare, Snapshot};
use anyhow::{Context, Result, ensure};
use notify::{EventKind, PathOp, RecommendedWatcher, Watcher, event::ModifyKind};
use std::{
    collections::{HashMap, HashSet},
    fs::{Metadata, ReadDir},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

// Bound optional watches, in addition to the current file and Git's known folders.
pub const MAX_DIRS: usize = 2048;

#[derive(Clone)]
pub enum Changes {
    All,
    Paths(HashMap<PathBuf, bool>),
}

impl Changes {
    pub fn structural(&self) -> bool {
        match self {
            Self::All => true,
            Self::Paths(paths) => paths.iter().any(|(path, structural)| {
                *structural || path.ends_with(".gitignore") || path.ends_with(".git/info/exclude")
            }),
        }
    }

    pub fn touches(&self, file: &Path) -> bool {
        match self {
            Self::All => true,
            Self::Paths(paths) => {
                // SQLite writes to a log beside the database first.
                let mut log = file.as_os_str().to_owned();
                log.push("-wal");
                paths.contains_key(Path::new(&log))
                    || file.ancestors().any(|p| paths.contains_key(p))
            }
        }
    }

    pub fn affects(&self, before: &Snapshot, after: &Snapshot, path: &str) -> bool {
        before.left != after.left
            || before.right != after.right
            || before.changes.get(path) != after.changes.get(path)
            || self.touches(&after.root.join(crate::files::relative(path)))
            || after.folder(true).is_some_and(|folder| {
                let old = crate::files::relative(after.path_on_side(path, true));
                self.touches(&folder.join(old))
            })
    }
}

struct Batch {
    first: Instant,
    last: Instant,
    changes: Changes,
}

/// A write gets the time of the last clock tick, so it can look this much older.
pub const TICK: Duration = Duration::from_millis(20);

fn changed_since(dir: &Path, since: SystemTime) -> bool {
    let recent = |info: io::Result<Metadata>| {
        let written = info.and_then(|info| info.modified());
        written.is_ok_and(|at| at + TICK >= since)
    };
    let inside = |entries: ReadDir| entries.flatten().any(|e| recent(e.metadata()));
    recent(dir.metadata()) || dir.read_dir().is_ok_and(inside)
}

// Shared debounce and non-recursive subscription management. The Git
// watcher decides which events affect a comparison. The browser has its
// own subscriptions and refreshes ignored files like any other file.
pub struct Observer {
    inner: RecommendedWatcher,
    dirs: HashSet<PathBuf>,
    // Folders to watch as soon as they are there again.
    missing: HashSet<PathBuf>,
    changes: Arc<Mutex<Option<Batch>>>,
}

impl Observer {
    pub fn new() -> Result<Self> {
        let changes = Arc::new(Mutex::new(None));
        let pending = changes.clone();
        let inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event
                .as_ref()
                .is_ok_and(|e| e.kind.is_access() && !e.need_rescan())
            {
                return;
            }
            let now = Instant::now();
            let mut pending = pending.lock().unwrap();
            let batch = pending.get_or_insert_with(|| Batch {
                first: now,
                last: now,
                changes: Changes::Paths(HashMap::new()),
            });
            batch.last = now;
            let Ok(event) = event else {
                batch.changes = Changes::All;
                return;
            };
            if event.need_rescan() {
                batch.changes = Changes::All;
            } else if let Changes::Paths(paths) = &mut batch.changes {
                let structural = event.kind.is_create()
                    || event.kind.is_remove()
                    || matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
                for path in event.paths {
                    // A checkout can generate millions of events. In that case
                    // let the server reread the project on its next request.
                    if paths.len() >= 4096 {
                        batch.changes = Changes::All;
                        break;
                    }
                    *paths.entry(path).or_default() |= structural;
                }
            }
        })?;
        Ok(Self {
            inner,
            dirs: HashSet::new(),
            missing: HashSet::new(),
            changes,
        })
    }

    /// Watch exactly these folders, which were read since then. Whatever
    /// happened in a new one before it was watched counts as a change.
    pub fn follow(&mut self, dirs: HashSet<PathBuf>, since: SystemTime) -> Result<()> {
        let old = self.dirs.clone();
        let result = self.subscribe(dirs);
        let mut new = self.dirs.difference(&old);
        if new.any(|dir| changed_since(dir, since)) {
            self.notice_all();
        }
        result
    }

    fn notice_all(&self) {
        let now = Instant::now();
        *self.changes.lock().unwrap() = Some(Batch {
            first: now,
            last: now,
            changes: Changes::All,
        });
    }

    fn subscribe(&mut self, mut dirs: HashSet<PathBuf>) -> Result<()> {
        let mut batch = self
            .dirs
            .difference(&dirs)
            .map(PathOp::unwatch)
            .chain(dirs.difference(&self.dirs).map(PathOp::watch_non_recursive))
            .collect::<Vec<_>>();
        let mut failure = None;
        self.missing.clear();
        while !batch.is_empty() {
            match self.inner.update_paths(batch) {
                Ok(()) => break,
                Err(err) => {
                    // Keep the working subscriptions. Retry missing paths on
                    // the next real change instead of polling the whole repo.
                    match err.origin {
                        Some(PathOp::Watch(path, _)) => {
                            dirs.remove(&path);
                            if matches!(path.try_exists(), Ok(false)) {
                                self.missing.insert(path);
                            } else {
                                failure = Some(err.source);
                            }
                        }
                        Some(PathOp::Unwatch(_)) => {}
                        _ => failure = Some(err.source),
                    }
                    batch = err.remaining;
                }
            }
        }
        self.dirs = dirs;
        if let Some(error) = failure {
            return Err(error.into());
        }
        Ok(())
    }

    pub fn due(&mut self) -> Option<Changes> {
        if self.missing.iter().any(|dir| dir.exists()) {
            let _ = self.subscribe(&self.dirs | &self.missing);
            // Whoever creates it is probably still filling it.
            self.notice_all();
        }
        let mut batch = self.changes.lock().unwrap();
        let pending = batch.as_ref()?;
        // An appended log beside the open file can keep a directory
        // busy indefinitely. Only coalesce longer for bulk changes.
        let limit = match &pending.changes {
            Changes::Paths(paths) if paths.len() <= 16 => Duration::from_millis(500),
            _ => Duration::from_secs(2),
        };
        if pending.first.elapsed() < limit && pending.last.elapsed() < Duration::from_millis(200) {
            return None;
        }
        let changes = batch.take()?.changes;
        drop(batch);
        // A directory can be replaced at the same path during the debounce.
        // Its old watch may now be on a different inode, including descendants.
        if let Changes::Paths(paths) = &changes
            && paths
                .iter()
                .any(|(path, moved)| *moved && self.dirs.contains(path))
        {
            let mut keep = self.dirs.clone();
            keep.retain(|dir| !dir.ancestors().any(|dir| paths.get(dir) == Some(&true)));
            let _ = self.subscribe(keep);
        }
        Some(changes)
    }
}

// A directory can receive its first file long after mkdir. Start with
// the folders Git identified and check the remaining children in batches,
// pruning ignored output before descending. Returns the repositories met on
// the way instead of entering them.
pub(crate) fn include_empty(
    root: &Path,
    dirs: &mut HashSet<PathBuf>,
    mut visit: Vec<PathBuf>,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<PathBuf>> {
    let mut nested = Vec::new();
    let known = dirs.len();
    while !visit.is_empty() {
        let mut children = Vec::new();
        for dir in visit.drain(..) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                ensure!(!cancel(), "Cancelled");
                if !entry.file_type().is_ok_and(|t| t.is_dir()) || entry.file_name() == ".git" {
                    continue;
                }
                let path = entry.path();
                if !dirs.contains(&path) {
                    children.push(path.strip_prefix(root)?.to_owned());
                }
            }
        }
        let ignored = git::ignored(root, children.iter().map(|p| p.as_path().into()), cancel)?;
        for child in children {
            if ignored.contains(child.as_os_str().as_encoded_bytes()) {
                continue;
            }
            let path = root.join(child);
            if path.join(".git").exists() {
                nested.push(path);
                continue;
            }
            ensure!(
                dirs.len() - known < MAX_DIRS,
                "Too many empty folders to watch"
            );
            dirs.insert(path.clone());
            visit.push(path);
        }
    }
    Ok(nested)
}

pub struct Watch<'a> {
    cancel: &'a dyn Fn() -> bool,
    observer: Observer,
    git_dir: PathBuf,
    common: PathBuf,
    metadata: HashSet<PathBuf>,
    // The log each repository inside this one keeps of its commits and
    // checkouts, with its folder.
    nested: HashMap<PathBuf, PathBuf>,
    ignored: HashSet<PathBuf>,
    resubscribe: bool,
}

impl<'a> Watch<'a> {
    pub fn needs_update(&self) -> bool {
        self.resubscribe
    }
    /// Follow what a scan that started then has read.
    pub fn sync(
        watch: &mut Option<Self>,
        s: &Snapshot,
        cmp: &Compare,
        since: SystemTime,
        cancel: &'a dyn Fn() -> bool,
    ) -> Result<()> {
        if watch.as_ref().is_some_and(|w| !w.resubscribe) {
            return Ok(());
        }
        // Of two fixed commits, only what is checked out beside them can
        // change. Revision expressions such as HEAD~2 still follow their
        // underlying reference.
        let refs = [&cmp.base, &cmp.target].map(|rev| {
            let name = rev.split(['~', '^']).next().unwrap();
            match name {
                "" if cmp.snapshot_only() => None,
                "" | "HEAD" | "@" | git::INDEX => Some("HEAD"),
                name if name.starts_with("refs/") => Some(name),
                _ => None,
            }
        });
        if refs == [None, None] && s.automatic.is_none() && s.branch.is_empty() {
            return Ok(());
        }
        let watch = match watch {
            Some(watch) => watch,
            None => watch.insert(Self::new(&s.root, cancel)?),
        };
        watch.update(s, refs, since)?;
        watch.resubscribe = false;
        Ok(())
    }

    fn new(root: &Path, cancel: &'a dyn Fn() -> bool) -> Result<Self> {
        let dirs = git::line(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
            ],
        )?;
        let (git_dir, common) = dirs.split_once('\n').context("Missing Git directory")?;
        Ok(Self {
            cancel,
            observer: Observer::new()?,
            git_dir: git_dir.into(),
            common: common.into(),
            metadata: HashSet::new(),
            nested: HashMap::new(),
            ignored: HashSet::new(),
            resubscribe: true,
        })
    }

    fn update(&mut self, s: &Snapshot, refs: [Option<&str>; 2], since: SystemTime) -> Result<()> {
        // The index and ignore rules may have changed since the last scan.
        self.ignored.clear();
        // Watch the parents so atomic replacements work. A linked worktree
        // has its own HEAD and index, but shares refs with the main checkout.
        self.metadata = HashSet::from([
            self.git_dir.join("config.worktree"),
            self.common.join("config"),
            self.common.join("packed-refs"),
            self.common.join("shallow"),
            self.common.join("info/exclude"),
            self.common.join("info/attributes"),
        ]);
        // Follow symbolic refs such as HEAD and refs/remotes/origin/HEAD.
        let automatic = s
            .automatic
            .iter()
            .flat_map(|a| a.refs.iter().filter_map(Option::as_deref));
        if s.right.is_none() || s.indexed() || s.automatic.is_some() {
            for name in [
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
                "refs/remotes/origin/master",
                "refs/heads/main",
                "refs/heads/master",
            ] {
                self.metadata.insert(self.common.join(name));
            }
        }
        let checkout = (s.right.is_some() && !s.branch.is_empty()).then_some("HEAD");
        for name in refs.into_iter().flatten().chain(automatic).chain(checkout) {
            let path = if name == "HEAD" {
                self.git_dir.join(name)
            } else {
                self.common.join(name)
            };
            if let Ok(value) = std::fs::read_to_string(&path)
                && let Some(name) = value.trim().strip_prefix("ref: refs/")
            {
                self.metadata.insert(self.common.join("refs").join(name));
            }
            self.metadata.insert(path);
        }
        let mut dirs = HashSet::new();
        if s.right.is_none() || s.indexed() {
            for name in [
                "index",
                "MERGE_HEAD",
                "CHERRY_PICK_HEAD",
                "REVERT_HEAD",
                "BISECT_LOG",
                "rebase-merge/msgnum",
                "rebase-apply/next",
            ] {
                self.metadata.insert(self.git_dir.join(name));
            }
        }
        if s.right.is_none() {
            dirs.insert(s.root.clone());
            for p in &s.files {
                for parent in crate::files::relative(p).ancestors().skip(1) {
                    if !dirs.insert(s.root.join(parent)) {
                        break;
                    }
                }
            }
        }
        let worktree = dirs.iter().cloned().collect::<Vec<_>>();
        for file in &self.metadata {
            // Packed branches can lack a loose refs directory.
            if let Some(parent) = file.ancestors().skip(1).find(|p| p.is_dir()) {
                dirs.insert(parent.to_owned());
            }
        }
        // Observe the known files before the optional ignore checks. Edits
        // made while discovering empty folders must reach the next batch.
        if !worktree.is_empty() {
            self.observer.follow(dirs.clone(), since)?;
            self.nested.clear();
            for folder in include_empty(&s.root, &mut dirs, worktree, self.cancel)? {
                let Ok(dir) = git::git_dir(&folder, self.cancel) else {
                    continue;
                };
                let log = dir.join("logs/HEAD");
                dirs.extend(log.ancestors().find(|p| p.is_dir()).map(Path::to_owned));
                self.nested.insert(log, folder);
            }
            if self.observer.dirs.len() == dirs.len() {
                return Ok(());
            }
        }
        self.observer.follow(dirs, since)
    }

    pub fn due(&mut self, s: &Snapshot) -> Option<Changes> {
        let changes = self.observer.due()?;
        self.relevant(s, changes)
    }

    pub(crate) fn relevant(&mut self, s: &Snapshot, changes: Changes) -> Option<Changes> {
        let Changes::Paths(mut paths) = changes else {
            self.resubscribe = true;
            return Some(Changes::All);
        };
        let mut git_changed = false;
        let mut unknown = Vec::new();
        let mut moved = Vec::new();
        paths.retain(|path, created| {
            // The first commit also creates the folder of the log.
            let mut nested = self.nested.iter();
            if let Some((_, folder)) =
                nested.find(|(log, _)| *log == path || (*created && log.starts_with(path)))
            {
                moved.push(folder.clone());
                return false;
            }
            if self.metadata.contains(path)
                || (*created && self.metadata.iter().any(|p| p.starts_with(path)))
            {
                git_changed = true;
                return false;
            }
            if s.right.is_some() {
                return false;
            }
            let Ok(relative) = path.strip_prefix(&s.root) else {
                return false;
            };
            if relative.starts_with(".git")
                || path.starts_with(&self.git_dir)
                || path.starts_with(&self.common)
                || (!*created && self.ignored.contains(path))
            {
                return false;
            }
            if path.ends_with(".gitignore") {
                self.resubscribe = true;
                return true;
            }
            let Some(name) = crate::files::display(relative) else {
                return true;
            };
            if s.path_key(&name, false).is_some() {
                // A tracked file can become a directory in a single batch.
                self.resubscribe |= *created && path.is_dir();
                return true;
            }
            let Ok(info) = path.symlink_metadata() else {
                // A deleted directory may contain known files. A temporary
                // editor file already gone by debounce time cannot.
                let prefix = format!("{name}/");
                let i = s.files.partition_point(|p| p < &prefix);
                return s.files.get(i).is_some_and(|p| p.starts_with(&prefix));
            };
            // Windows reports directory modifications for writes inside them.
            // Only structural events can affect a whole subtree.
            if !*created && info.is_dir() {
                return false;
            }
            self.resubscribe |= info.is_dir();
            unknown.push(name.into_owned());
            true
        });
        if !unknown.is_empty() {
            let ignored = git::ignored(
                &s.root,
                unknown.iter().map(|name| crate::files::relative(name)),
                self.cancel,
            )
            .unwrap_or_default();
            for name in unknown {
                let name = crate::files::native(&name);
                if !ignored.contains(name.as_encoded_bytes()) {
                    continue;
                }
                let path = s.root.join(name);
                paths.remove(&path);
                // A constantly appended log should cost one ignore check.
                if self.ignored.len() < 4096 {
                    self.ignored.insert(path);
                }
            }
        }
        self.resubscribe |= !moved.is_empty();
        paths.extend(moved.into_iter().map(|folder| (folder, false)));
        // Content edits and ordinary file creates leave subscriptions intact.
        self.resubscribe |= git_changed;
        // Index replacement can change an unchanged file too. Git doesn't
        // supply a list of the paths whose stage-zero blobs just changed.
        if git_changed && s.indexed() {
            return Some(Changes::All);
        }
        (git_changed || !paths.is_empty()).then_some(Changes::Paths(paths))
    }
}

// The system tells about a change when it likes, which puts off the answer.
#[cfg(test)]
fn next(observer: &mut Observer) -> Changes {
    let start = Instant::now();
    loop {
        if let Some(changes) = observer.due() {
            return changes;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_folder_that_was_deleted_is_watched_again() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("a");
    let mut observer = Observer::new().unwrap();
    observer.subscribe([folder.clone()].into()).unwrap();
    assert!(observer.due().is_none());
    std::fs::create_dir(&folder).unwrap();
    // Nothing is read before whoever creates it had time to fill it.
    assert!(observer.due().is_none());
    assert!(matches!(next(&mut observer), Changes::All));
    assert!(observer.dirs.contains(&folder) && observer.missing.is_empty());
}

#[test]
fn an_edit_between_reading_and_watching_a_folder_is_noticed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "first").unwrap();
    std::thread::sleep(2 * TICK);
    let read = SystemTime::now();
    let follow = || {
        let mut observer = Observer::new().unwrap();
        observer.follow([dir.path().into()].into(), read).unwrap();
        observer
    };
    let mut observer = follow();
    std::thread::sleep(Duration::from_millis(250));
    assert!(!matches!(observer.due(), Some(Changes::All)));
    std::fs::write(&file, "second").unwrap();
    assert!(matches!(next(&mut follow()), Changes::All));
}
