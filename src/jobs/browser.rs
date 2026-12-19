use super::*;
use crate::watch::Observer;
use std::collections::HashSet;

const MAX_DIRS: usize = 2048;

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
            let task = if let Some(watch) = &observer {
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
                    if !f.filter.query.is_empty() {
                        thread::sleep(Duration::from_millis(55));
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
                    dirs = visited;
                    listed = Some((f.id, tree, rows));
                }
            }
            let result = subscribe(&mut observer, &dirs, &parent);
            if let Some((id, mut tree, rows)) = listed {
                if let Err(e) = result {
                    tree.warning.get_or_insert_with(|| {
                        format!("Live updates limited ({e}). Refresh with Ctrl+R.")
                    });
                }
                emit(Event::Filtered(id, tree, rows));
            } else if let Err(e) = result {
                eprintln!("Folder updates limited ({e})");
            }
        }
    });
    send
}
