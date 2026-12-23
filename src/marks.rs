//! Marks belong to an exact diff in one comparison. Keep just the last
//! version marked for each path, so reverting a change restores it. The
//! window that owns the place saves them as they are made.
use crate::{
    git::{Change, Snapshot},
    location::Location,
    pages::Source,
    watch::Changes,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
};

// Only hashes reach the disk. Nobody expects a viewer to keep parts of
// the files they looked at.
#[derive(Serialize, Deserialize)]
struct Mark {
    change: u64,
    disk: Option<u64>,
    #[serde(skip)]
    check: u64,
}

fn identity(change: &Change) -> u64 {
    let mut hash = DefaultHasher::new();
    change.hash(&mut hash);
    hash.finish()
}

#[derive(Default)]
pub struct Marks {
    pub active: HashSet<String>,
    saved: HashMap<String, Mark>,
    serial: u64,
    // Known once the saved marks have been read.
    file: Option<PathBuf>,
    unsaved: bool,
}

pub struct Check {
    id: u64,
    files: Vec<(String, Option<u64>)>,
}

pub fn dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet/marks")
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
    // Another window may have had this place in the meantime. What it
    // saved replaces ours, but don't blink where they agree.
    pub fn read(&mut self, dir: &Path, location: &Location) -> Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        let file = dir.join(format!("{}.json", location.view_key()));
        let data = fs::read(&file);
        self.file = Some(file);
        let mut old = std::mem::take(&mut self.saved);
        self.saved = match data {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
            Err(e) => return Err(e.into()),
        };
        for (path, mark) in &mut self.saved {
            match old.remove(path) {
                Some(m) if m.change == mark.change && m.disk == mark.disk => *mark = m,
                _ => {
                    self.active.remove(path);
                }
            }
        }
        self.active.retain(|path| self.saved.contains_key(path));
        Ok(())
    }

    pub fn save(&mut self) -> Result<()> {
        let Some(path) = self.file.as_deref().filter(|_| self.unsaved) else {
            return Ok(());
        };
        self.unsaved = false;
        if self.saved.is_empty() {
            return match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        let dir = path.parent().unwrap();
        if !path.exists() {
            fs::create_dir_all(dir)?;
            trim(dir)?;
        }
        let file = tempfile::NamedTempFile::new_in(dir)?;
        let mut out = io::BufWriter::new(file.as_file());
        serde_json::to_writer(&mut out, &self.saved)?;
        io::Write::flush(&mut out)?;
        drop(out);
        file.persist(path)?;
        Ok(())
    }

    // Leave the file to whichever window has the place next.
    pub fn release(&mut self) {
        self.file = None;
    }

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
        self.unsaved = true;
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
                change: identity(change),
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
            let change = s.changes.get(p);
            let Some(change) = change.filter(|c| identity(c) == m.change) else {
                self.active.remove(p);
                m.check = 0;
                return true;
            };
            if s.right.is_some() || change.kind == 'D' {
                self.active.insert(p.clone());
            } else if m.check == 0 || changes.touches(&s.root.join(crate::files::relative(p))) {
                if m.disk.is_none() {
                    self.active.remove(p);
                    self.unsaved = true;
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
                    self.unsaved = true;
                }
            }
        }
        changed
    }
}

// Comparisons come and go. Keep the ones reviewed most recently.
fn trim(dir: &Path) -> Result<()> {
    const KEEP: usize = 500;
    let mut files = vec![];
    for entry in fs::read_dir(dir)?.flatten() {
        if let Ok(time) = entry.metadata().and_then(|m| m.modified()) {
            files.push((time, entry.path()));
        }
    }
    files.sort();
    for (_, path) in files.iter().rev().skip(KEEP - 1) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

#[test]
fn another_window_continues_with_the_saved_marks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let change = |blobs: &str| Change {
        kind: 'M',
        blobs: blobs.into(),
        ..Default::default()
    };
    let snapshot = |a: &str| Snapshot {
        right: Some("head".into()),
        changes: [("a".into(), change(a)), ("b".into(), change("2"))].into(),
        ..Default::default()
    };
    let view = |base: &str| {
        let cmp = crate::git::Compare {
            base: base.into(),
            target: "topic".into(),
        };
        Location::local("shop".into(), Some(cmp))
    };
    let open = |marks: &mut Marks, base: &str, s: &Snapshot| -> Result<()> {
        marks.read(dir, &view(base))?;
        marks.refresh(s, &Changes::All);
        Ok(())
    };
    let s = snapshot("1");
    let mut first = Marks::default();
    open(&mut first, "main", &s)?;
    first.set(&s, "a", true, None);
    first.set(&s, "b", true, None);
    first.save()?;
    first.release();

    let mut other = Marks::default();
    open(&mut other, "v1", &s)?;
    assert!(other.active.is_empty());
    let mut second = Marks::default();
    open(&mut second, "main", &snapshot("changed"))?;
    assert!(second.changed("a") && second.active.contains("b"));
    second.set(&s, "b", false, None);
    second.save()?;

    open(&mut first, "main", &s)?;
    assert_eq!(first.active, ["a".to_owned()].into());
    first.set(&s, "a", false, None);
    first.save()?;
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    Ok(())
}
