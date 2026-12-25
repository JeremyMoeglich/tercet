use super::*;
use crate::watch::{MAX_DIRS, Observer};
use std::{collections::HashSet, path::Path, time::SystemTime};

pub(super) enum Task {
    List(Ticket, Instant, Listing),
    File(Option<Open>),
    Clear,
}

pub(super) struct Open {
    pub root: PathBuf,
    pub file: PathBuf,
    // A comparison has its own watcher, which doesn't follow links.
    pub scanned: bool,
    // Before the file is read.
    pub at: SystemTime,
}

impl Open {
    // Replacing an ancestor need not generate an event in the leaf
    // folder. Keep the chain even when Changes hides this directory.
    fn folders(self) -> HashSet<PathBuf> {
        let mut dirs = HashSet::new();
        let target = crate::files::destination(&self.file);
        if (target.is_some() || !self.scanned)
            && let Ok(path) = self.file.strip_prefix(&self.root)
        {
            let _ = crate::files::inspect(&self.root, path, |dir| {
                dirs.insert(dir.to_owned());
            });
        }
        dirs.extend(target.and_then(|file| Some(file.parent()?.to_owned())));
        dirs
    }
}

fn subscribe(
    watcher: &mut Option<Observer>,
    dirs: &HashSet<PathBuf>,
    open: &HashSet<PathBuf>,
    since: SystemTime,
) -> anyhow::Result<()> {
    if dirs.is_empty() && open.is_empty() {
        *watcher = None;
        return Ok(());
    }
    let watch = match watcher {
        Some(watch) => watch,
        None => watcher.insert(Observer::new()?),
    };
    watch.follow(dirs.union(open).cloned().collect(), since)
}

// Watch the open file's parent even if the user collapsed its folder or
// switched back to Changes. Keep subscriptions and traversal off the UI.
pub(super) fn start(current: Generation, emit: Emit) -> Sender<Task> {
    let (send, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut observer: Option<Observer> = None;
        let mut dirs = HashSet::new();
        let mut open = HashSet::new();
        let mut limited = false;
        loop {
            let task = if let Some(watch) = &mut observer {
                if let Some(changes) = watch.due() {
                    emit(None, Event::Disk(changes));
                }
                match rx.recv_timeout(Duration::from_millis(120)) {
                    Ok(task) => task,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            } else {
                let Ok(task) = rx.recv() else { return };
                task
            };
            let mut listed = None;
            let mut since = SystemTime::now();
            let id = current.current();
            match task {
                Task::Clear => {
                    dirs.clear();
                    limited = false;
                }
                Task::File(file) => {
                    let old = std::mem::take(&mut open);
                    since = file.as_ref().map_or(since, |file| file.at);
                    open = file.map(Open::folders).unwrap_or_default();
                    if old.is_subset(&dirs) && open.is_subset(&dirs) {
                        continue;
                    }
                }
                Task::List(id, queued, f) => {
                    let cancel = || id.stale();
                    if cancel() {
                        continue;
                    }
                    if !f.filter.query.is_empty() && matches!(f.files, Files::Folder(_)) {
                        // Only filesystem walks need a typing delay. Count time
                        // already spent cancelling the previous walk.
                        thread::sleep(Duration::from_millis(38).saturating_sub(queued.elapsed()));
                        if cancel() {
                            continue;
                        }
                    }
                    let mut visited = HashSet::new();
                    let mut full = false;
                    // New matches can appear even in directories where the
                    // current filter found nothing.
                    let visit = |dir: &Path| {
                        if visited.len() < MAX_DIRS {
                            visited.insert(dir.to_owned());
                        } else {
                            full = true;
                        }
                    };
                    let list = caught(|| list(&f, cancel, visit));
                    let (tree, rows, groups) = list.unwrap_or_else(|e| {
                        let mut tree = Tree::default();
                        tree.warning = Some(e.to_string());
                        (tree, vec![], vec![])
                    });
                    if cancel() {
                        continue;
                    }
                    limited = full;
                    dirs = visited;
                    listed = Some((id, tree, rows, groups));
                }
            }
            if let Some((id, tree, rows, groups)) = listed {
                // Files and live updates should work even if Git stalls.
                emit(Some(&id), Event::Filtered(tree, rows));
                if !groups.is_empty() {
                    let emit = emit.clone();
                    thread::spawn(move || {
                        let cancel = || id.stale();
                        for group in groups {
                            if cancel() {
                                return;
                            }
                            let dim = group.ignored(cancel);
                            if !dim.is_empty() {
                                emit(Some(&id), Event::Ignored(dim));
                            }
                        }
                    });
                }
            }
            let error = subscribe(&mut observer, &dirs, &open, since)
                .err()
                .map(|e| e.to_string())
                .or_else(|| limited.then(|| format!("Watching up to {MAX_DIRS} folders")));
            emit(Some(&id), Event::DiskWatch(error));
        }
    });
    send
}

fn list(
    f: &Listing,
    cancel: impl Fn() -> bool,
    visit: impl FnMut(&Path),
) -> (Tree, Vec<crate::tree::Row>, Vec<Repository>) {
    let tree = match &f.files {
        Files::Comparison(s) => f
            .filter
            .build(s, &f.reviewed, &f.remaining, &f.repeats, f.order),
        Files::Folder(root) => f.filter.folder(root, &f.expansion, cancel, visit),
    };
    let rows = tree.rows(&f.expansion, f.filter.all);
    let groups = match &f.files {
        Files::Folder(root) => repositories(root.clone(), &rows),
        _ => vec![],
    };
    (tree, rows, groups)
}

// A check-ignore batch containing a submodule's files aborts the whole
// query. Keep the directory entry with its parent and check its contents
// in the nested repository. Only the filesystem decides which rows exist.
#[derive(Default)]
struct Repository {
    dir: PathBuf,
    prefix: usize,
    paths: Vec<(usize, Arc<str>)>,
}

impl Repository {
    fn ignored(mut self, cancel: impl Fn() -> bool) -> Vec<(usize, Arc<str>)> {
        let names = self
            .paths
            .iter()
            .map(|(_, p)| crate::files::relative(&p[self.prefix..]));
        let ignored = git::ignored(&self.dir, names, cancel).unwrap_or_default();
        if ignored.is_empty() {
            return vec![];
        }
        self.paths.retain(|(_, p)| {
            let name = crate::files::relative(&p[self.prefix..]);
            ignored.contains(name.as_os_str().as_encoded_bytes())
        });
        self.paths
    }
}

fn repositories(root: PathBuf, rows: &[crate::tree::Row]) -> Vec<Repository> {
    let mut groups = vec![Repository {
        dir: root.clone(),
        ..Default::default()
    }];
    let mut parents = vec![0];
    // All files has one row per directory, without compressed paths.
    for (i, row) in rows.iter().enumerate() {
        parents.truncate(row.indent + 1);
        let parent = parents[row.indent];
        if row.open {
            let dir = root.join(crate::files::relative(&row.path));
            if dir.join(".git").exists() {
                parents.push(groups.len());
                groups.push(Repository {
                    dir,
                    prefix: row.path.len() + 1,
                    paths: vec![],
                });
            } else {
                parents.push(parent);
            }
        }
        groups[parent].paths.push((i, row.path.clone()));
    }
    if !root.ancestors().any(|p| p.join(".git").exists()) {
        groups.swap_remove(0);
    }
    groups.retain(|g| !g.paths.is_empty());
    groups
}
