use super::*;
use crate::watch::Observer;
use std::collections::HashSet;

pub(super) enum Task {
    List(Filter),
    Parent(Option<PathBuf>),
    Clear,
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
            match task {
                Task::Clear => {
                    parent = None;
                    dirs.clear();
                }
                Task::Parent(dir) => {
                    if parent == dir {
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
                    let mut tree = match &f.files {
                        Files::Comparison(s) => {
                            let mut tree = f.filter.build(s, &f.reviewed);
                            if f.filter.order == crate::tree::Order::Size {
                                tree.largest_first(&f.stats);
                            }
                            tree
                        }
                        Files::Folder(root) => f.filter.folder(root, &f.expansion, cancel),
                    };
                    if cancel() {
                        continue;
                    }
                    let rows = tree.rows(&f.expansion, f.filter.all);
                    dirs.clear();
                    if let Files::Folder(root) = &f.files {
                        dirs.insert(root.clone());
                        for row in rows.iter().filter(|r| r.folder && r.open) {
                            if dirs.len() >= 2048 {
                                tree.warning.get_or_insert_with(|| "Live updates limited to 2,048 expanded folders. Refresh with Ctrl+R.".into());
                                break;
                            }
                            dirs.insert(root.join(crate::files::relative(&row.path, true)));
                        }
                    }
                    emit(Event::Filtered(f.id, tree, rows));
                }
            }
            if dirs.is_empty() && parent.is_none() {
                observer = None;
                continue;
            }
            if observer.is_none() {
                observer = Observer::new().ok();
            }
            if let Some(watch) = &mut observer {
                let mut paths = dirs.clone();
                paths.extend(parent.iter().cloned());
                if let Err(e) = watch.subscribe(paths) {
                    eprintln!("Folder updates limited ({e})");
                }
            }
        }
    });
    send
}
