use super::*;
use crate::watch::{MAX_DIRS, Observer};
use std::collections::HashSet;

pub(super) enum Task {
    List(Filter),
    Parent(Option<PathBuf>),
    Clear,
}

fn subscribe(
    watcher: &mut Option<Observer>,
    dirs: &HashSet<PathBuf>,
    parent: &Option<PathBuf>,
) -> anyhow::Result<()> {
    if dirs.is_empty() && parent.is_none() {
        *watcher = None;
        return Ok(());
    }
    let watch = match watcher {
        Some(watch) => watch,
        None => watcher.insert(Observer::new()?),
    };
    let mut paths = dirs.clone();
    paths.extend(parent.iter().cloned());
    watch.subscribe(paths)
}

// Watch the open file's parent even if the user collapsed its folder or
// switched back to Changes. Keep subscriptions and traversal off the UI.
pub(super) fn start(
    current: Arc<AtomicU64>,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
) -> Sender<Task> {
    let (send, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut observer: Option<Observer> = None;
        let mut dirs = HashSet::new();
        let mut parent = None;
        loop {
            let task = if let Some(watch) = &mut observer {
                if let Some(changes) = watch.due() {
                    emit(Event::Disk(changes));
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
            match task {
                Task::Clear => {
                    parent = None;
                    dirs.clear();
                }
                Task::Parent(dir) => {
                    let extra = |dir: &PathBuf| !dirs.contains(dir);
                    if parent == dir || (!parent.iter().any(extra) && !dir.iter().any(extra)) {
                        parent = dir;
                        continue;
                    }
                    parent = dir;
                }
                Task::List(f) => {
                    let cancel = || current.load(Ordering::Relaxed) != f.id;
                    if cancel() {
                        continue;
                    }
                    if !f.filter.query.is_empty() && matches!(f.files, Files::Folder(_)) {
                        // Only filesystem walks need a typing delay. Count time
                        // already spent cancelling the previous walk.
                        thread::sleep(Duration::from_millis(38).saturating_sub(f.queued.elapsed()));
                        if cancel() {
                            continue;
                        }
                    }
                    let mut visited = HashSet::new();
                    let mut limited = false;
                    let mut tree = match &f.files {
                        Files::Comparison(s) => {
                            let mut tree = f.filter.build(s, &f.reviewed);
                            if !f.filter.all && f.filter.order == crate::tree::Order::Size {
                                tree.largest_first(&f.stats);
                            }
                            tree
                        }
                        Files::Folder(root) => f.filter.folder(root, &f.expansion, cancel, |dir| {
                            // New matches can appear even in directories where
                            // the current filter found nothing.
                            if visited.len() < MAX_DIRS {
                                visited.insert(dir.to_owned());
                            } else {
                                limited = true;
                            }
                        }),
                    };
                    if cancel() {
                        continue;
                    }
                    if limited {
                        tree.warning.get_or_insert_with(|| {
                            format!(
                                "Live updates limited to {MAX_DIRS} folders. Refresh with Ctrl+R."
                            )
                        });
                    }
                    let rows = tree.rows(&f.expansion, f.filter.all);
                    let groups = match f.files {
                        Files::Folder(root) => repositories(root, &rows),
                        _ => vec![],
                    };
                    dirs = visited;
                    listed = Some((f.id, tree, rows, groups));
                }
            }
            let result = subscribe(&mut observer, &dirs, &parent);
            if let Some((id, mut tree, rows, groups)) = listed {
                if let Err(e) = result {
                    tree.warning.get_or_insert_with(|| {
                        format!("Live updates limited ({e}). Refresh with Ctrl+R.")
                    });
                }
                // Files and live updates should work even if Git stalls.
                emit(Event::Filtered(id, tree, rows));
                if !groups.is_empty() {
                    let (current, emit) = (current.clone(), emit.clone());
                    thread::spawn(move || {
                        let cancel = || current.load(Ordering::Relaxed) != id;
                        for group in groups {
                            if cancel() {
                                return;
                            }
                            let dim = group.ignored(cancel);
                            if !dim.is_empty() {
                                emit(Event::Ignored(id, dim));
                            }
                        }
                    });
                }
            } else if let Err(e) = result {
                eprintln!("Folder updates limited ({e})");
            }
        }
    });
    send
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
            .map(|(_, p)| crate::files::relative(&p[self.prefix..], true));
        let ignored = git::ignored(&self.dir, names, cancel).unwrap_or_default();
        if ignored.is_empty() {
            return vec![];
        }
        self.paths.retain(|(_, p)| {
            let name = crate::files::relative(&p[self.prefix..], true);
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
            let dir = root.join(crate::files::relative(&row.path, true));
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
