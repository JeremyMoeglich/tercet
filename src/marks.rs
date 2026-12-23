//! Marks belong to an exact diff in one in-memory review. Keep just the
//! last version marked for each path, so reverting a change restores it.
use crate::{
    git::{Change, Snapshot},
    pages::Source,
    watch::Changes,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

struct Mark {
    change: Change,
    disk: Option<u64>,
    check: u64,
}

#[derive(Default)]
pub struct Marks {
    pub active: HashSet<String>,
    saved: HashMap<String, Mark>,
    serial: u64,
}

pub struct Check {
    id: u64,
    files: Vec<(String, Option<u64>)>,
}

impl Check {
    pub fn run(mut self, root: &Path, cancel: &dyn Fn() -> bool) -> Self {
        for (path, digest) in &mut self.files {
            if cancel() {
                break;
            }
            // Never chase a link or expand compressed data for a review
            // mark. Above the limit, a write invalidates the mark.
            const LIMIT: u64 = 8 << 20;
            if let Ok(mut src) = Source::disk(root, path)
                && src.size <= LIMIT
                && src.buffer_up_to(LIMIT).is_ok()
                && src.size <= LIMIT
                && src.prefix.len() as u64 == src.size
            {
                *digest = Some(crate::files::raw_version(&src.prefix));
            }
        }
        self
    }
}

impl Marks {
    pub fn matches(&self, path: &str, version: u64) -> bool {
        self.saved
            .get(path)
            .is_some_and(|m| m.check != 0 && m.disk == Some(version))
    }

    pub fn changed(&self, path: &str) -> bool {
        !self.active.contains(path) && self.saved.contains_key(path)
    }

    pub fn set(&mut self, s: &Snapshot, path: &str, on: bool, disk: Option<u64>) -> Option<Check> {
        let change = s.changes.get(path).filter(|ch| ch.conflict.is_none())?;
        if !on {
            self.active.remove(path);
            self.saved.remove(path);
            return None;
        }
        self.active.insert(path.to_owned());
        self.serial += 1;
        self.saved.insert(
            path.to_owned(),
            Mark {
                change: change.clone(),
                disk,
                check: self.serial,
            },
        );
        // Most text already has a fingerprint of exactly what was read.
        // Capture the others (including unopened sidebar entries) off the UI.
        (s.right.is_none() && change.kind != 'D' && disk.is_none()).then(|| Check {
            id: self.serial,
            files: vec![(path.to_owned(), None)],
        })
    }

    pub fn refresh(&mut self, s: &Snapshot, changes: &Changes) -> Option<Check> {
        self.serial += 1;
        let mut files = vec![];
        self.saved.retain(|p, m| {
            let same = s.changes.get(p) == Some(&m.change);
            if !same {
                self.active.remove(p);
                m.check = 0;
                return true;
            }
            if s.right.is_some() || m.change.kind == 'D' {
                self.active.insert(p.clone());
            } else if m.check == 0 || changes.touches(&s.root.join(crate::files::relative(p))) {
                if m.disk.is_none() {
                    self.active.remove(p);
                    return false;
                }
                m.check = self.serial;
                files.push((p.clone(), None));
            }
            true
        });
        (!files.is_empty()).then_some(Check {
            id: self.serial,
            files,
        })
    }

    // Our own saves are known before the filesystem notification.
    pub fn edited(&mut self, path: &str, version: u64) -> bool {
        let Some(m) = self.saved.get_mut(path) else {
            return false;
        };
        if m.check == 0 {
            return false;
        }
        self.serial += 1;
        m.check = self.serial;
        if m.disk == Some(version) {
            self.active.insert(path.to_owned())
        } else {
            self.active.remove(path)
        }
    }

    pub fn checked(&mut self, check: Check) -> bool {
        let mut changed = false;
        for (path, digest) in check.files {
            if let Some(m) = self.saved.get_mut(&path)
                && m.check == check.id
            {
                if let Some(previous) = m.disk {
                    changed |= if digest == Some(previous) {
                        self.active.insert(path)
                    } else {
                        self.active.remove(&path)
                    };
                } else {
                    m.disk = digest;
                }
            }
        }
        changed
    }
}
