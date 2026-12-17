use crate::git::Snapshot;
use inotify::{Inotify, WatchMask};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub struct Watch {
    inner: Option<Inotify>,
    dirs: HashSet<PathBuf>,
    first: Option<Instant>,
    last: Instant,
    fallback: bool,
}

impl Watch {
    pub fn new() -> Self {
        Self {
            inner: Inotify::init().ok(),
            dirs: HashSet::new(),
            first: None,
            last: Instant::now(),
            fallback: false,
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
        for dir in s.dirs.difference(&self.dirs) {
            if dir.is_dir()
                && inner
                    .watches()
                    .add(
                        dir,
                        WatchMask::CLOSE_WRITE
                            | WatchMask::MOVED_TO
                            | WatchMask::MOVED_FROM
                            | WatchMask::DELETE
                            | WatchMask::CREATE
                            | WatchMask::ATTRIB,
                    )
                    .is_err()
            {
                self.fallback = true;
            }
        }
        self.dirs = s.dirs.clone();
    }
    pub fn due(&mut self) -> bool {
        if self.dirs.is_empty() && !self.fallback {
            return false;
        }
        if let Some(inner) = &mut self.inner {
            let mut buf = [0; 65536];
            while let Ok(events) = inner.read_events(&mut buf) {
                if events.into_iter().next().is_some() {
                    self.last = Instant::now();
                    self.first.get_or_insert(self.last);
                }
            }
        }
        if self.first.is_some_and(|t| {
            t.elapsed() > Duration::from_secs(2) || self.last.elapsed() > Duration::from_millis(240)
        }) || (self.fallback && self.last.elapsed() > Duration::from_secs(12))
        {
            self.first = None;
            self.last = Instant::now();
            true
        } else {
            false
        }
    }
}
