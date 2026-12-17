use crate::git::Snapshot;
use notify::{PathOp, RecommendedWatcher, Watcher};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub struct Watch {
    inner: Option<RecommendedWatcher>,
    dirs: HashSet<PathBuf>,
    changes: Arc<Mutex<Option<(Instant, Instant)>>>,
    fallback: bool,
    last_scan: Instant,
}

impl Watch {
    pub fn new() -> Self {
        // Keep only the timestamps of the first and most recent change.
        // A checkout can generate thousands of native events at once.
        let changes = Arc::new(Mutex::new(None));
        let pending = changes.clone();
        let inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.is_ok_and(|e| e.kind.is_access()) {
                return;
            }
            let now = Instant::now();
            pending.lock().unwrap().get_or_insert((now, now)).1 = now;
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

    pub fn due(&mut self) -> bool {
        let mut changes = self.changes.lock().unwrap();
        if changes.is_some_and(|(first, last)| {
            first.elapsed() >= Duration::from_secs(2)
                || last.elapsed() >= Duration::from_millis(240)
        }) || (self.fallback && self.last_scan.elapsed() >= Duration::from_secs(12))
        {
            *changes = None;
            self.last_scan = Instant::now();
            true
        } else {
            false
        }
    }
}
