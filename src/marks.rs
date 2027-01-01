//! Marks belong to an exact diff in one comparison. Keep just the last
//! version marked for each path, so reverting a change restores it. The
//! window that owns the place saves them as they are made.
use crate::{
    git::{Change, Compare, Snapshot},
    history::Commit,
    location::Location,
    pages::Source,
    repeats::Repeats,
    watch::Changes,
};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

// What a file says stays in memory. Even a hash of it would let someone try
// out passwords until one fits. Only Git's object IDs and the time and size of
// files reach the disk, hashed.
#[derive(Clone, Serialize, Deserialize)]
struct Mark {
    change: u64,
    /// When the file was last written. This is all that a mark knows of it
    /// after a restart.
    stamp: Option<u64>,
    // Older versions saved this.
    #[serde(rename = "disk", skip_serializing)]
    contents: Option<u64>,
    #[serde(skip)]
    check: u64,
}

/// A file on disk at one moment.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Seen {
    stamp: Option<u64>,
    contents: Option<u64>,
}

impl Seen {
    fn look(s: &Snapshot, path: &str, cancel: &dyn Fn() -> bool) -> Self {
        let stamp = stamp(s, path, cancel);
        let contents = digest(s, path, cancel);
        // Something else may be writing it right now.
        if stamp.is_none() || self::stamp(s, path, cancel) != stamp {
            return Self::default();
        }
        Self { stamp, contents }
    }
}

// Like the version that is read, this is about the file a link leads to. It
// counts when the link itself changes as well.
fn stamp(s: &Snapshot, path: &str, cancel: &dyn Fn() -> bool) -> Option<u64> {
    let root = s.folder(false).unwrap_or(&s.root);
    let file = root.join(crate::files::relative(path));
    let entry = file.symlink_metadata().ok()?;
    if entry.is_dir() {
        // A submodule is at a commit.
        return digest(s, path, cancel);
    }
    let target = entry.is_symlink().then(|| file.metadata().ok()).flatten();
    let mut hash = DefaultHasher::new();
    for file in [Some(entry), target].into_iter().flatten() {
        file.len().hash(&mut hash);
        file.modified().ok()?.hash(&mut hash);
        // Programs can set the other time to what they like.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (file.ctime(), file.ctime_nsec()).hash(&mut hash);
        }
    }
    Some(hash.finish())
}

fn markable<'a>(s: &'a Snapshot, path: &str) -> Option<&'a Change> {
    s.changes.get(path).filter(|c| c.conflict.is_none())
}

fn identity(change: &Change) -> u64 {
    let mut hash = DefaultHasher::new();
    change.hash(&mut hash);
    hash.finish()
}

// Knowing how many files there were tells which commits in a list are done
// without comparing each of them again.
#[derive(Serialize, Deserialize)]
struct Saved<M> {
    total: usize,
    marks: M,
}

impl Saved<HashMap<String, Mark>> {
    fn read(file: &Path) -> Result<Option<Self>> {
        let data = match fs::read(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            data => data?,
        };
        // Tercet 0.4 saved only the marks.
        let saved = serde_json::from_slice(&data)
            .or_else(|_| serde_json::from_slice(&data).map(|marks| Saved { total: 0, marks }))?;
        Ok(Some(saved))
    }
}

fn file(dir: &Path, location: &Location) -> PathBuf {
    dir.join(format!("{}.json", location.view_key()))
}

/// Which commits have a mark on every file. Nothing in a commit changes, so
/// its marks can't be out of date.
pub fn reviewed(dir: &Path, location: &Location, commits: &[Commit]) -> HashSet<String> {
    let ids = commits.iter().map(|c| &c.id);
    ids.filter(|id| {
        location
            .commit(id)
            .and_then(|commit| Saved::read(&file(dir, &commit)).ok()?)
            .is_some_and(|saved| saved.total > 0 && saved.marks.len() >= saved.total)
    })
    .cloned()
    .collect()
}

#[derive(Clone, Default)]
pub struct Marks {
    pub active: HashSet<String>,
    saved: HashMap<String, Mark>,
    total: usize,
    serial: u64,
    read: bool,
    /// A commit never changes, so its marks need only the names.
    fixed: bool,
    // Unknown until the saved marks have been read. If they can't be, they
    // stay as they are and new marks last as long as the window.
    file: Option<PathBuf>,
    unsaved: bool,
    // The files being compared with their marks again.
    checking: Option<u64>,
}

pub struct Check {
    id: u64,
    files: Vec<(String, Seen)>,
}

pub fn dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet/marks")
}

// Above the limit, any write invalidates the mark.
const LIMIT: u64 = 8 << 20;

/// What a mark on a file with these contents remembers of them.
pub fn version(bytes: &[u8]) -> Option<u64> {
    (bytes.len() as u64 <= LIMIT).then(|| crate::files::raw_version(bytes))
}

// Never expand compressed data for a review mark.
fn digest(s: &Snapshot, path: &str, cancel: &dyn Fn() -> bool) -> Option<u64> {
    let mut src = Source::version(s, false, path, cancel).ok()?;
    let whole =
        src.size <= LIMIT && src.buffer_up_to(LIMIT).is_ok() && src.prefix.len() as u64 == src.size;
    whole.then(|| version(&src.prefix)).flatten()
}

impl Check {
    pub fn run(mut self, s: &Snapshot, cancel: &dyn Fn() -> bool) -> Self {
        for (path, found) in &mut self.files {
            if cancel() {
                break;
            }
            *found = Seen::look(s, path, cancel);
        }
        self
    }
}

impl Marks {
    // Another window may have had this place in the meantime. What it
    // saved replaces ours, but don't blink where they agree.
    pub fn read(&mut self, dir: &Path, location: &Location) -> Result<()> {
        if std::mem::replace(&mut self.read, true) {
            return Ok(());
        }
        let file = file(dir, location);
        let saved =
            Saved::read(&file).with_context(|| format!("Cannot read {}", file.display()))?;
        self.file = Some(file);
        self.fixed = location.one_commit().is_some();
        let saved = saved.map(|s| s.marks).unwrap_or_default();
        let mut old = std::mem::replace(&mut self.saved, saved);
        for (path, mark) in &mut self.saved {
            self.unsaved |= mark.contents.is_some();
            if self.fixed {
                self.unsaved |= std::mem::take(&mut mark.change) != 0;
            }
            match old.remove(path) {
                Some(m) if m.change == mark.change && m.stamp == mark.stamp => *mark = m,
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
        let saved = Saved {
            total: self.total,
            marks: &self.saved,
        };
        serde_json::to_writer(&mut out, &saved)?;
        io::Write::flush(&mut out)?;
        drop(out);
        file.persist(path)?;
        Ok(())
    }

    /// Mark the files of a commit that holds exactly the changes marked here.
    pub fn follow(&self, dir: &Path, commit: &Location, s: &Snapshot) -> Result<()> {
        let mut next = Self::default();
        next.read(dir, commit)?;
        next.refresh(s, &Changes::All);
        for (path, mark) in &self.saved {
            let Some(change) = markable(s, path) else {
                continue;
            };
            // Staged changes already name what gets committed.
            let same = identity(change) == mark.change
                || identity(&change.clone().uncommitted()) == mark.change
                    && mark.contents.is_some()
                    && mark.contents == digest(s, path, &|| false);
            if same {
                let path = path.as_str().into();
                next.set(s, &[path], true, None, &Repeats::default());
            }
        }
        next.save()
    }

    /// The same for each of these commits that has any of the marked files.
    pub fn follow_all(
        &self,
        dir: &Path,
        location: &Location,
        root: &Path,
        commits: &[Commit],
    ) -> Result<()> {
        for commit in commits.iter().filter(|c| self.any(&c.paths)) {
            let Some(to) = location.commit(&commit.id) else {
                continue;
            };
            crate::git::index(root, &Compare::commit(commit.id.clone()))
                .and_then(|s| self.follow(dir, &to, &s))
                .map_err(|e| anyhow!("Could not keep review marks for a commit · {e:#}"))?;
        }
        Ok(())
    }

    /// What the computer that keeps them says. Those that are revised had one.
    pub fn hear(&mut self, active: BTreeSet<String>, revised: BTreeSet<String>) {
        let mark = Mark {
            change: 0,
            stamp: None,
            contents: None,
            check: 0,
        };
        let marked = active.iter().chain(&revised);
        self.saved = marked.map(|path| (path.clone(), mark.clone())).collect();
        self.active = active.into_iter().collect();
        self.read = true;
        self.checking = None;
    }

    /// A comparison on another computer. Its marks follow in a moment.
    pub fn follow_there(&mut self, s: &Snapshot) {
        self.total = s.changes.values().filter(|c| c.conflict.is_none()).count();
        self.active.retain(|path| s.changes.contains_key(path));
        if !self.read {
            self.checking = Some(0);
        }
    }

    /// They are not coming.
    pub fn stop_waiting(&mut self) {
        self.checking.take_if(|id| *id == 0);
    }

    /// Show what the other computer is about to confirm.
    pub fn expect(&mut self, paths: &[Arc<str>], on: bool) {
        for path in paths.iter().map(|path| path.to_string()) {
            if on {
                self.active.insert(path);
            } else {
                self.active.remove(&path);
                self.saved.remove(&path);
            }
        }
    }

    /// The other computer was not reached.
    pub fn take_back(&mut self, paths: &[Arc<str>], on: bool) {
        for path in paths {
            if on {
                self.active.remove(&**path);
            } else {
                self.active.insert(path.to_string());
            }
        }
    }

    // Leave the file to whichever window has the place next.
    pub fn release(&mut self) {
        self.file = None;
        self.read = false;
    }

    /// Whether some marks may still turn out to hold.
    pub fn checking(&self) -> bool {
        self.checking.is_some()
    }

    pub fn any(&self, paths: &[String]) -> bool {
        paths.iter().any(|path| self.saved.contains_key(path))
    }

    pub fn complete(&self) -> bool {
        self.active.len() >= self.total
    }

    pub fn matches(&self, path: &str, version: u64) -> bool {
        self.saved
            .get(path)
            .is_some_and(|m| m.check != 0 && m.contents == Some(version))
    }

    pub fn changed(&self, path: &str) -> bool {
        !self.active.contains(path) && self.saved.contains_key(path)
    }

    /// Whether every file is marked, apart from conflicts, which are
    /// resolved instead. None if there is nothing to mark.
    pub fn reviewed(&self, s: &Snapshot, files: &[Arc<str>]) -> Option<bool> {
        let mut any = false;
        for path in files {
            if self.active.contains(path.as_ref()) {
                any = true;
            } else if markable(s, path).is_some() {
                return Some(false);
            }
        }
        any.then_some(true)
    }

    // Text on screen has a fingerprint of exactly what was read. A repeated
    // edit has one of what was compared. Either may have changed since, so look
    // at all of the files off the UI.
    pub fn set(
        &mut self,
        s: &Snapshot,
        files: &[Arc<str>],
        on: bool,
        read: Option<(&str, u64)>,
        compared: &Repeats,
    ) -> Option<Check> {
        self.unsaved = true;
        self.serial += 1;
        let mut unseen = vec![];
        for path in files {
            let Some(change) = markable(s, path) else {
                continue;
            };
            let path = path.to_string();
            if !on {
                self.active.remove(&path);
                self.saved.remove(&path);
                continue;
            }
            let read = read.filter(|(open, _)| *open == path).map(|(_, v)| v);
            // What was read when it was marked still counts.
            if read.is_none() && self.active.contains(&path) {
                continue;
            }
            if s.right.is_none() && change.kind != 'D' {
                unseen.push((path.clone(), Seen::default()));
            }
            let contents = read.or_else(|| compared.version(&path));
            self.active.insert(path.clone());
            self.saved.insert(
                path,
                Mark {
                    change: if self.fixed { 0 } else { identity(change) },
                    stamp: None,
                    contents,
                    check: self.serial,
                },
            );
        }
        (!unseen.is_empty()).then_some(Check {
            id: self.serial,
            files: unseen,
        })
    }

    pub fn refresh(&mut self, s: &Snapshot, changes: &Changes) -> Option<Check> {
        self.serial += 1;
        self.total = s.changes.values().filter(|c| c.conflict.is_none()).count();
        let mut files = vec![];
        let fixed = self.fixed;
        self.saved.retain(|p, m| {
            let change = s.changes.get(p);
            let Some(change) = change.filter(|c| fixed || identity(c) == m.change) else {
                self.active.remove(p);
                m.check = 0;
                return true;
            };
            if s.right.is_some() || change.kind == 'D' {
                self.active.insert(p.clone());
            } else {
                let fresh =
                    m.check != 0 && !changes.touches(&s.root.join(crate::files::relative(p)));
                if !fresh && m.stamp.is_none() && m.contents.is_none() {
                    self.active.remove(p);
                    self.unsaved = true;
                    return false;
                }
                // This refresh may have cut short the first look at a file.
                if !fresh || m.stamp.is_none() {
                    m.check = self.serial;
                    files.push((p.clone(), Seen::default()));
                }
            }
            true
        });
        let check = (!files.is_empty()).then_some(Check {
            id: self.serial,
            files,
        });
        // A few more edits don't end the check of everything else.
        if check.is_some() || matches!(changes, Changes::All) {
            self.checking = check.as_ref().map(|c| c.id);
        }
        check
    }

    /// Look at the files that were only just marked. Nobody is left to do it
    /// once the reader goes elsewhere, and their marks wouldn't hold.
    pub fn finish(&mut self, s: &Snapshot) {
        if s.right.is_some() {
            return;
        }
        for (path, m) in &mut self.saved {
            if m.check == 0 || m.stamp.is_some() {
                continue;
            }
            if s.changes.get(path).is_none_or(|c| c.kind == 'D') {
                continue;
            }
            // Only what somebody has read has to be the same still.
            m.stamp = if m.contents.is_some() {
                let seen = Seen::look(s, path, &|| false);
                seen.stamp.filter(|_| seen.contents == m.contents)
            } else {
                stamp(s, path, &|| false)
            };
            self.unsaved |= m.stamp.is_some();
        }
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
        if m.contents == Some(version) {
            m.stamp = None;
            self.active.insert(path.to_owned())
        } else {
            self.active.remove(path)
        }
    }

    pub fn checked(&mut self, check: Check) -> bool {
        self.checking.take_if(|id| *id == check.id);
        let mut changed = false;
        for (path, seen) in check.files {
            let Some(m) = self.saved.get_mut(&path).filter(|m| m.check == check.id) else {
                continue;
            };
            let same = match (m.contents, m.stamp) {
                (None, None) => true,
                (None, stamp) => seen.stamp == stamp,
                (contents, _) => seen.contents == contents,
            };
            if same {
                self.unsaved |= m.stamp != seen.stamp;
                (m.stamp, m.contents) = (seen.stamp, seen.contents);
                changed |= self.active.insert(path);
            } else {
                changed |= self.active.remove(&path);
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
    let none = Repeats::default();
    let mut first = Marks::default();
    open(&mut first, "main", &s)?;
    first.set(&s, &["a".into(), "b".into()], true, None, &none);
    first.save()?;
    first.release();

    let mut other = Marks::default();
    open(&mut other, "v1", &s)?;
    assert!(other.active.is_empty());
    let mut second = Marks::default();
    open(&mut second, "main", &snapshot("changed"))?;
    assert!(second.changed("a") && second.active.contains("b"));
    second.set(&s, &["b".into()], false, None, &none);
    second.save()?;

    open(&mut first, "main", &s)?;
    assert_eq!(first.active, ["a".to_owned()].into());
    first.set(&s, &["a".into()], false, None, &none);
    first.save()?;
    assert_eq!(fs::read_dir(dir)?.count(), 0);

    // A damaged file may still be worth something to its owner.
    first.release();
    let damaged = file(dir, &view("main"));
    fs::write(&damaged, "{bad")?;
    assert!(open(&mut first, "main", &s).is_err());
    open(&mut first, "main", &s)?;
    first.set(&s, &["a".into()], true, None, &none);
    first.save()?;
    assert!(first.active.contains("a"));
    assert_eq!(fs::read(damaged)?, b"{bad");
    Ok(())
}

#[test]
fn a_folder_is_marked_in_one_go_and_keeps_its_marks_when_the_check_is_cut_short() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let files: Vec<Arc<str>> = ["a", "b", "clash"].map(Into::into).into();
    let mut s = Snapshot {
        root: root.into(),
        ..Default::default()
    };
    let modified = Change {
        kind: 'M',
        ..Default::default()
    };
    for path in &files {
        fs::write(root.join(&**path), path.as_bytes())?;
        s.changes.insert(path.to_string(), modified.clone());
    }
    s.changes.get_mut("clash").unwrap().conflict = Some(crate::git::Conflict::Unresolved);

    let none = Repeats::default();
    let mut marks = Marks::default();
    assert_eq!(marks.reviewed(&s, &files), Some(false));
    let version = crate::files::raw_version(b"a");
    let check = marks.set(&s, &files[..1], true, Some(("a", version)), &none);
    marks.checked(check.unwrap().run(&s, &|| false));
    let check = marks.set(&s, &files, true, None, &none).unwrap();
    assert_eq!(check.files, [("b".to_owned(), Seen::default())]);
    assert_eq!(marks.reviewed(&s, &files), Some(true));
    assert_eq!(marks.reviewed(&s, &files[2..]), None);

    // A refresh cancels that check. Only the next one learns about b.
    let quiet = || Changes::Paths(Default::default());
    let check = marks.refresh(&s, &quiet()).unwrap();
    assert!(marks.checking());
    marks.checked(check.run(&s, &|| false));
    assert!(!marks.checking());
    assert!(marks.refresh(&s, &quiet()).is_none());
    fs::write(root.join("b"), "other")?;
    let check = marks.refresh(&s, &Changes::All).unwrap();
    assert!(marks.checked(check.run(&s, &|| false)));
    assert_eq!(marks.reviewed(&s, &files), Some(false));
    assert!(marks.changed("b"));

    marks.set(&s, &files, false, None, &none);
    assert!(marks.active.is_empty() && !marks.changed("b"));

    // A group was compared just before one of its files changed again.
    let compared = |path: &str| Some(crate::files::raw_version(path.as_bytes()));
    let edits = ["a", "b", "c", "d"].map(|path| {
        let sides: [&[u8]; 2] = [b"old_name", b"new_name"];
        crate::repeats::File::new(path, &modified, sides, compared(path))
    });
    let repeats = Repeats::find(&edits, &crate::repeats::Repeated::new(&edits));
    let check = marks.set(&s, &files[..2], true, None, &repeats).unwrap();
    assert!(marks.checked(check.run(&s, &|| false)));
    assert!(marks.active.contains("a") && marks.changed("b"));
    Ok(())
}

#[test]
fn a_mark_holds_even_if_the_reader_leaves_right_away() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let mut s = Snapshot {
        root: root.path().into(),
        ..Default::default()
    };
    let large = "x".repeat(LIMIT as usize + 1);
    for path in ["a", "b", "large", "unseen", "gone"] {
        let text = if path == "large" { &large } else { path };
        let change = Change {
            kind: if path == "gone" { 'D' } else { 'M' },
            ..Default::default()
        };
        if change.kind != 'D' {
            fs::write(root.path().join(path), text)?;
        }
        s.changes.insert(path.into(), change);
    }
    let place = Location::worktree(root.path().into());
    let files: Vec<Arc<str>> = s.changes.keys().map(|p| p.as_str().into()).collect();
    let none = Repeats::default();
    let mut marks = Marks::default();
    marks.read(dir.path(), &place)?;
    marks.refresh(&s, &Changes::All);
    assert!(marks.set(&s, &files, true, None, &none).is_some());
    // What the reader saw of this one is no longer what it says.
    let read = Some(("unseen", crate::files::raw_version(b"before")));
    marks.set(&s, &["unseen".into()], true, read, &none);
    marks.finish(&s);
    marks.save()?;

    let reopen = || -> Result<Marks> {
        let mut marks = Marks::default();
        marks.read(dir.path(), &place)?;
        let check = marks.refresh(&s, &Changes::All).unwrap();
        marks.checked(check.run(&s, &|| false));
        Ok(marks)
    };
    let all = ["a", "b", "gone", "large"].map(Into::into);
    assert_eq!(reopen()?.active, all.into());
    fs::write(root.path().join("b"), "c")?;
    let mut marks = reopen()?;
    assert_eq!(marks.active, ["a", "gone", "large"].map(Into::into).into());
    assert!(marks.changed("b"));

    // Written again with the same contents. This window still knows them.
    fs::write(root.path().join("a"), "a")?;
    let check = marks.refresh(&s, &Changes::All).unwrap();
    marks.checked(check.run(&s, &|| false));
    marks.save()?;
    assert!(reopen()?.active.contains("a"));
    Ok(())
}

#[test]
fn nothing_saved_helps_to_guess_what_a_file_says() -> Result<()> {
    let [dir, root] = [tempfile::tempdir()?, tempfile::tempdir()?];
    let secret = root.path().join(".env");
    fs::write(&secret, "PIN=1234")?;
    let change = Change {
        kind: 'A',
        ..Default::default()
    };
    let s = Snapshot {
        root: root.path().into(),
        changes: [(".env".into(), change.clone())].into(),
        ..Default::default()
    };
    let place = Location::worktree(root.path().into());
    let saved = file(dir.path(), &place);
    let version = crate::files::raw_version(b"PIN=1234");
    let old = serde_json::json!({
        "total": 1,
        "marks": {".env": {"change": identity(&change), "disk": version}},
    });
    fs::create_dir_all(dir.path())?;
    fs::write(&saved, old.to_string())?;
    // A mark by an older version still counts, and its hash goes away.
    for _ in 0..2 {
        let mut marks = Marks::default();
        marks.read(dir.path(), &place)?;
        let check = marks.refresh(&s, &Changes::All).unwrap();
        assert!(marks.checked(check.run(&s, &|| false)));
        assert!(marks.active.contains(".env"));
        marks.save()?;
        let text = fs::read_to_string(&saved)?;
        assert!(!text.contains(&version.to_string()), "{text}");
    }
    Ok(())
}

#[test]
fn a_commit_is_reviewed_once_every_file_is_marked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let s = Snapshot {
        right: Some("1".into()),
        changes: ["a", "b"].map(|p| (p.into(), Change::default())).into(),
        ..Default::default()
    };
    let project = Location::worktree("shop".into());
    let commit = project.commit("1").unwrap();
    let commits = ["1", "2"].map(|id| Commit {
        id: id.into(),
        ..Default::default()
    });
    let done = || reviewed(dir, &project, &commits);
    let none = Repeats::default();
    let mut marks = Marks::default();
    marks.read(dir, &commit)?;
    marks.refresh(&s, &Changes::All);
    marks.set(&s, &["a".into()], true, None, &none);
    marks.save()?;
    assert!(!marks.complete() && done().is_empty());
    marks.set(&s, &["b".into()], true, None, &none);
    marks.save()?;
    assert!(marks.complete());
    assert_eq!(done(), ["1".to_owned()].into());

    // Tercet 0.4 saved only the marks. They are kept.
    fs::write(file(dir, &commit), serde_json::to_vec(&marks.saved)?)?;
    assert!(done().is_empty());
    let mut marks = Marks::default();
    marks.read(dir, &commit)?;
    marks.refresh(&s, &Changes::All);
    assert!(marks.complete());
    Ok(())
}

#[test]
fn marks_follow_their_changes_into_a_commit() -> Result<()> {
    use crate::git::{Compare, INDEX, Local, index};
    use tercet_repo::fixtures::{commit, init, run};
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let none = Repeats::default();
    for layer in [Local::All, Local::Staged] {
        let repo = init();
        let root = repo.path();
        let write = |path: &str, text: &str| fs::write(root.join(path), text);
        for path in ["same", "gone", "later"] {
            write(path, "old\n")?;
        }
        commit(root);
        write("same", "new\n")?;
        write("later", "new\n")?;
        write("added", "new\n")?;
        fs::remove_file(root.join("gone"))?;
        run(root, &["add", "-A"]);
        let cmp = layer.comparison();
        let staged = cmp.target == INDEX;
        let s = index(root, &cmp)?;
        let files: Vec<Arc<str>> = s.changes.keys().map(|p| p.as_str().into()).collect();
        let mut marks = Marks::default();
        marks.refresh(&s, &Changes::All);
        let check = marks.set(&s, &files, true, None, &none);
        assert_eq!(check.is_none(), staged);
        if let Some(check) = check {
            marks.checked(check.run(&s, &|| false));
        }
        write("later", "newer\n")?;
        commit(root);
        let cmp = Compare::commit(crate::git::resolve(root, "HEAD")?);
        let place = Location::local(root.into(), Some(cmp.clone()));
        let s = index(root, &cmp)?;
        marks.follow(dir, &place, &s)?;
        let mut marks = Marks::default();
        marks.read(dir, &place)?;
        marks.refresh(&s, &Changes::All);
        assert_eq!(
            marks.active,
            ["added", "gone", "same"].map(Into::into).into()
        );
        assert!(!marks.complete());
    }
    Ok(())
}
