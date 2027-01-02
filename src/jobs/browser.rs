use super::*;
use crate::{
    host, ssh,
    tree::{Found, Item, Pace},
    watch::{MAX_DIRS, Observer},
};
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

/// The same for files on another computer, which watches their folders there.
#[derive(Default)]
struct There {
    list: Option<(Ticket, ssh::Watch, Vec<Arc<str>>)>,
    // Those of the list so far.
    ignored: HashSet<String>,
    file: Option<ssh::Watch>,
}

impl There {
    fn active(&self) -> bool {
        self.list.is_some() || self.file.is_some()
    }

    // The window lists and reads again once the reader has connected.
    fn poll(&mut self, emit: &Emit) {
        if let Some((id, watch, rows)) = &mut self.list {
            match watch.next() {
                Ok(Some(ssh::News::Ignored(paths, more))) => {
                    self.ignored.extend(paths);
                    if !more {
                        let ignored = std::mem::take(&mut self.ignored);
                        let rows = std::mem::take(rows).into_iter();
                        let rows = rows.map(|path| {
                            let ignored = ignored.contains(&*path);
                            (path, ignored)
                        });
                        emit(Some(id), Event::Ignored(rows.collect()));
                    }
                }
                Ok(Some(ssh::News::Changed(changes))) => emit(None, Event::Disk(changes)),
                Ok(None) => {}
                Err(e) => {
                    emit(Some(id), Event::DiskWatch(Some(format!("{e:#}"))));
                    self.list = None;
                }
            }
        }
        match self.file.as_mut().map(ssh::Watch::next) {
            Some(Ok(Some(ssh::News::Changed(changes)))) => emit(None, Event::Disk(changes)),
            Some(Err(e)) => {
                emit(None, Event::DiskWatch(Some(format!("{e:#}"))));
                self.file = None;
            }
            _ => {}
        }
    }

    // Whether the files that are listed aren't known here.
    fn lists(f: &Listing) -> bool {
        host::away(f.files.root())
            && match &f.files {
                Files::Folder(_) => true,
                Files::Comparison(s) => f.filter.all && s.unlisted,
            }
    }

    fn list(&mut self, id: Ticket, f: &Listing, emit: &Emit) {
        self.list = None;
        self.ignored.clear();
        let mut pace = Pace::new();
        let mut partly = |items: &[Item]| partly(&mut pace, f, items, &id, emit);
        let found = caught(|| {
            let (query, folds) = (&f.filter.query, &f.expansion);
            ssh::tree(&f.files, query, folds, &|| id.stale(), &mut partly)
        });
        let (found, watch) = match found.flatten() {
            Ok(found) => found,
            Err(e) => return emit(Some(&id), Event::Unlisted(format!("{e:#}"))),
        };
        let tree = f.filter.arrange(found);
        let rows = tree.rows(&f.expansion, f.filter.all);
        let names = rows.iter().map(|row| row.path.clone()).collect();
        emit(Some(&id), Event::Filtered(tree, rows, false));
        emit(Some(&id), Event::DiskWatch(None));
        self.list = watch.map(|watch| (id, watch, names));
    }

    fn file(&mut self, open: Option<&Open>, emit: &Emit) {
        self.file = None;
        // Its comparison is watched as a whole.
        let Some(open) = open.filter(|open| !open.scanned) else {
            return;
        };
        let folders = open.file.ancestors().skip(1);
        let folders = folders.take_while(|dir| dir.starts_with(&open.root));
        match ssh::watch(&open.root, folders.map(Path::to_owned), &|| false) {
            Ok(watch) => {
                self.file = Some(watch);
                emit(None, Event::DiskWatch(None));
            }
            Err(e) => emit(None, Event::DiskWatch(Some(format!("{e:#}")))),
        }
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
        let mut there = There::default();
        loop {
            let task = if observer.is_some() || there.active() {
                if let Some(changes) = observer.as_mut().and_then(Observer::due) {
                    emit(None, Event::Disk(changes));
                }
                there.poll(&emit);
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
                    there.list = None;
                    dirs.clear();
                    limited = false;
                }
                Task::File(file) => {
                    let away = file.as_ref().filter(|file| host::away(&file.root));
                    there.file(away, &emit);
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
                    if There::lists(&f) {
                        there.list(id, &f, &emit);
                        continue;
                    }
                    there.list = None;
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
                    let mut pace = Pace::new();
                    let found = |items: &[Item]| partly(&mut pace, &f, items, &id, &emit);
                    let list = caught(|| list(&f, cancel, visit, found));
                    let (tree, rows, groups) = list.unwrap_or_else(|e| {
                        let mut tree = Tree::default();
                        tree.warning = Some(format!("{e:#}"));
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
                emit(Some(&id), Event::Filtered(tree, rows, false));
                if !groups.is_empty() {
                    let emit = emit.clone();
                    thread::spawn(move || {
                        let cancel = || id.stale();
                        for group in groups {
                            if cancel() {
                                return;
                            }
                            // What it said before holds if it can't say.
                            if let Ok(known) = group.ignored(cancel) {
                                emit(Some(&id), Event::Ignored(known));
                            }
                        }
                    });
                }
            }
            let error = subscribe(&mut observer, &dirs, &open, since)
                .err()
                .map(|e| format!("{e:#}"))
                .or_else(|| limited.then(|| format!("Watching up to {MAX_DIRS} folders")));
            emit(Some(&id), Event::DiskWatch(error));
        }
    });
    send
}

// What a filter has found before it is through.
fn partly(pace: &mut Pace, f: &Listing, items: &[Item], id: &Ticket, emit: &Emit) {
    pace.show(items.len(), |_| {
        let tree = f.filter.arrange(Found {
            items: items.to_vec(),
            warning: None,
        });
        let rows = tree.rows(&f.expansion, f.filter.all);
        emit(Some(id), Event::Filtered(tree, rows, true));
    });
}

fn list(
    f: &Listing,
    cancel: impl Fn() -> bool,
    visit: impl FnMut(&Path),
    found: impl FnMut(&[Item]),
) -> (Tree, Vec<crate::tree::Row>, Vec<Repository>) {
    let tree = match &f.files {
        Files::Comparison(s) => f
            .filter
            .build(s, &f.reviewed, &f.remaining, &f.repeats, f.order),
        Files::Folder(root) => f.filter.folder(root, &f.expansion, cancel, visit, found),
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
    paths: Vec<Arc<str>>,
}

impl Repository {
    fn ignored(self, cancel: impl Fn() -> bool) -> anyhow::Result<Vec<(Arc<str>, bool)>> {
        let name = |path: &Arc<str>| crate::files::relative(&path[self.prefix..]).into_owned();
        let names: Vec<_> = self.paths.iter().map(name).collect();
        let listed = names.iter().map(|name| name.as_path().into());
        let ignored = git::ignored(&self.dir, listed, cancel)?;
        let known = names
            .iter()
            .map(|name| ignored.contains(name.as_os_str().as_encoded_bytes()));
        Ok(self.paths.iter().cloned().zip(known).collect())
    }
}

fn repositories(root: PathBuf, rows: &[crate::tree::Row]) -> Vec<Repository> {
    let mut groups = vec![Repository {
        dir: root.clone(),
        ..Default::default()
    }];
    let mut parents = vec![0];
    // All files has one row per directory, without compressed paths.
    for row in rows {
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
        groups[parent].paths.push(row.path.clone());
    }
    if !root.ancestors().any(|p| p.join(".git").exists()) {
        groups.swap_remove(0);
    }
    groups.retain(|g| !g.paths.is_empty());
    groups
}
