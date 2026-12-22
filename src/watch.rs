use crate::git::{self, Compare, Snapshot};
use anyhow::{Context, Result};
use notify::{EventKind, PathOp, RecommendedWatcher, Watcher, event::ModifyKind};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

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
            Self::Paths(paths) => file.ancestors().any(|p| paths.contains_key(p)),
        }
    }

    pub fn affects(&self, before: &Snapshot, after: &Snapshot, path: &str) -> bool {
        before.left != after.left
            || before.right != after.right
            || before.changes.get(path) != after.changes.get(path)
            || self.touches(&after.root.join(path))
    }
}

struct Batch {
    first: Instant,
    last: Instant,
    changes: Changes,
}

// Shared debounce and non-recursive subscription management. The Git
// watcher decides which events affect a comparison. The browser has its
// own subscriptions and refreshes ignored files like any other file.
pub struct Observer {
    inner: RecommendedWatcher,
    dirs: HashSet<PathBuf>,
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
            changes,
        })
    }

    pub fn subscribe(&mut self, mut dirs: HashSet<PathBuf>) -> Result<()> {
        let mut batch = self
            .dirs
            .difference(&dirs)
            .map(PathOp::unwatch)
            .chain(dirs.difference(&self.dirs).map(PathOp::watch_non_recursive))
            .collect::<Vec<_>>();
        let mut failure = None;
        while !batch.is_empty() {
            match self.inner.update_paths(batch) {
                Ok(()) => break,
                Err(err) => {
                    // Keep the working subscriptions. Retry missing paths on
                    // the next real change instead of polling the whole repo.
                    match err.origin {
                        Some(PathOp::Watch(path, _)) => {
                            dirs.remove(&path);
                            failure = Some(err.source);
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
        let mut batch = self.changes.lock().unwrap();
        let pending = batch.as_ref()?;
        if pending.first.elapsed() < Duration::from_secs(2)
            && pending.last.elapsed() < Duration::from_millis(240)
        {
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

pub struct Watch {
    observer: Observer,
    git_dir: PathBuf,
    common: PathBuf,
    metadata: HashSet<PathBuf>,
    ignored: HashSet<PathBuf>,
}

impl Watch {
    pub fn sync(watch: &mut Option<Self>, s: &Snapshot, cmp: &Compare) -> Result<()> {
        // Fixed commit pairs never need a watcher. Revision expressions
        // such as HEAD~2 still follow their underlying reference.
        let refs = [&cmp.base, &cmp.target].map(|rev| {
            let name = rev.split(['~', '^']).next().unwrap();
            match name {
                "" if cmp.snapshot_only() => None,
                "" | "HEAD" | "@" | git::INDEX => Some("HEAD"),
                name if name.starts_with("refs/") => Some(name),
                _ => None,
            }
        });
        if refs == [None, None] {
            return Ok(());
        }
        let watch = match watch {
            Some(watch) => watch,
            None => watch.insert(Self::new(&s.root)?),
        };
        watch.update(s, refs)
    }

    fn new(root: &Path) -> Result<Self> {
        let dirs = git::line(root, &["rev-parse", "--git-dir", "--git-common-dir"])?;
        let (git_dir, common) = dirs.split_once('\n').context("Missing Git directory")?;
        Ok(Self {
            observer: Observer::new()?,
            git_dir: root.join(git_dir),
            common: root.join(common),
            metadata: HashSet::new(),
            ignored: HashSet::new(),
        })
    }

    fn update(&mut self, s: &Snapshot, refs: [Option<&str>; 2]) -> Result<()> {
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
        for name in refs.into_iter().flatten() {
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
            self.metadata.insert(self.git_dir.join("index"));
        }
        if s.right.is_none() {
            dirs.insert(s.root.clone());
            // Subscribe only to directories containing project files. A recursive
            // root watch also receives every build artifact and Git object write.
            for p in &s.files {
                for parent in Path::new(p).ancestors().skip(1) {
                    if !dirs.insert(s.root.join(parent)) {
                        break;
                    }
                }
            }
        }
        for file in &self.metadata {
            // Packed branches can lack a loose refs directory.
            if let Some(parent) = file.ancestors().skip(1).find(|p| p.is_dir()) {
                dirs.insert(parent.to_owned());
            }
        }
        self.observer.subscribe(dirs)
    }

    pub fn due(&mut self, s: &Snapshot) -> Option<Changes> {
        let changes = self.observer.due()?;
        self.relevant(s, changes)
    }

    pub(crate) fn relevant(&mut self, s: &Snapshot, changes: Changes) -> Option<Changes> {
        let Changes::Paths(mut paths) = changes else {
            return Some(Changes::All);
        };
        let mut git_changed = false;
        let mut unknown = Vec::new();
        paths.retain(|path, created| {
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
            let Some(name) = relative.to_str() else {
                return true;
            };
            #[cfg(windows)]
            let name = &name.replace('\\', "/");
            if s.files.binary_search_by(|p| p.as_str().cmp(name)).is_ok() {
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
            unknown.push(name.to_owned());
            true
        });
        if !unknown.is_empty() {
            let ignored = git::ignored(
                &s.root,
                unknown.iter().map(|path| Path::new(path).into()),
                || false,
            );
            for name in unknown {
                if !ignored.contains(name.as_bytes()) {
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
        // Index replacement can change an unchanged file too. Git doesn't
        // supply a list of the paths whose stage-zero blobs just changed.
        if git_changed && s.indexed() {
            return Some(Changes::All);
        }
        (git_changed || !paths.is_empty()).then_some(Changes::Paths(paths))
    }
}
