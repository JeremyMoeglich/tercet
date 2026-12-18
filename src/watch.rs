use crate::git::Snapshot;
use notify::{PathOp, RecommendedWatcher, Watcher};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub enum Changes {
    All,
    Paths(HashMap<PathBuf, bool>),
}

struct Batch {
    first: Instant,
    last: Instant,
    changes: Changes,
}

pub struct Watch {
    inner: Option<RecommendedWatcher>,
    dirs: HashSet<PathBuf>,
    changes: Arc<Mutex<Option<Batch>>>,
    fallback: bool,
    last_scan: Instant,
}

impl Watch {
    pub fn new() -> Self {
        let changes = Arc::new(Mutex::new(None));
        let pending = changes.clone();
        let inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.as_ref().is_ok_and(|e| e.kind.is_access()) {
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
                for path in event.paths {
                    // A checkout can generate millions of events. In that case
                    // let the server reread the project on its next request.
                    if paths.len() >= 4096 {
                        batch.changes = Changes::All;
                        break;
                    }
                    *paths.entry(path).or_default() |= event.kind.is_create();
                }
            }
        })
        .ok();
        Self {
            inner,
            dirs: HashSet::new(),
            changes,
            fallback: false,
            last_scan: Instant::now(),
        }
    }

    pub fn update(&mut self, s: &Snapshot) {
        if s.right.is_some() {
            *self = Self::new();
            return;
        }
        let Some(inner) = &mut self.inner else {
            self.fallback = true;
            return;
        };
        let mut batch = self
            .dirs
            .difference(&s.dirs)
            .map(PathOp::unwatch)
            .chain(
                s.dirs
                    .difference(&self.dirs)
                    .filter(|p| p.is_dir())
                    .map(PathOp::watch_non_recursive),
            )
            .collect::<Vec<_>>();
        while !batch.is_empty() {
            match inner.update_paths(batch) {
                Ok(()) => break,
                Err(err) => {
                    self.fallback = true;
                    batch = err.remaining;
                }
            }
        }
        self.dirs.clone_from(&s.dirs);
    }

    pub fn due(&mut self) -> Option<Changes> {
        let mut batch = self.changes.lock().unwrap();
        if self.fallback && self.last_scan.elapsed() >= Duration::from_secs(12) {
            self.last_scan = Instant::now();
            *batch = None;
            return Some(Changes::All);
        }
        let pending = batch.as_ref()?;
        if pending.first.elapsed() < Duration::from_secs(2)
            && pending.last.elapsed() < Duration::from_millis(240)
        {
            return None;
        }
        self.last_scan = Instant::now();
        batch.take().map(|b| b.changes)
    }
}
