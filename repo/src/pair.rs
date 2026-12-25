//! Two files or two folders that no repository relates. The scan gives an
//! ordinary snapshot whose left side is a folder on disk instead of a
//! revision, so everything that reads a comparison can read this one.
use crate::{
    files::{self, Walk, relative},
    git::{self, Change, Counts, Left, Snapshot, Stats},
    watch::{Changes, Observer, include_empty},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

/// What Git names instead of a file that one side doesn't have.
pub const ABSENT: &str = if cfg!(windows) { "nul" } else { "/dev/null" };

#[derive(Clone, Debug, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub before: PathBuf,
    pub after: PathBuf,
    /// Otherwise both are files, or one is ABSENT.
    pub folders: bool,
}

impl Pair {
    /// The file to show for two files.
    pub fn file(&self) -> Option<&Path> {
        let sides = [&self.after, &self.before];
        let mut files = sides.into_iter().filter(|_| !self.folders);
        files.find(|p| !absent(p)).map(PathBuf::as_path)
    }

    /// The folder that names on one side start from.
    fn folder(&self, base: bool) -> &Path {
        let path = if base { &self.before } else { &self.after };
        if self.folders {
            return path;
        }
        let file = if absent(path) { self.file() } else { None };
        file.unwrap_or(path).parent().unwrap_or(Path::new(""))
    }

    pub fn root(&self) -> &Path {
        self.folder(false)
    }

    /// The first side that is no longer what was opened.
    pub fn missing(&self) -> Option<&Path> {
        [&self.before, &self.after]
            .into_iter()
            .find(|p| {
                !if self.folders {
                    p.is_dir()
                } else {
                    p.is_file() || absent(p)
                }
            })
            .map(PathBuf::as_path)
    }

    /// The last parts of both paths, as many as it takes to tell them apart.
    pub fn names(&self) -> [Cow<'_, str>; 2] {
        let paths = [&self.before, &self.after];
        if paths.iter().any(|p| absent(p)) {
            return paths.map(|p| match p.file_name() {
                Some(name) if !absent(p) => name.to_string_lossy(),
                _ => "No file".into(),
            });
        }
        let [a, b] = paths.map(|p| p.ancestors().take_while(|p| p.file_name().is_some()));
        let same = a.zip(b).take_while(|(a, b)| a.file_name() == b.file_name());
        // Equal paths have no part that differs.
        let depth = if self.before == self.after {
            0
        } else {
            same.count()
        };
        paths.map(|p| {
            let start = p.ancestors().nth(depth + 1);
            let name = start.and_then(|start| p.strip_prefix(start).ok());
            name.unwrap_or(p).to_string_lossy()
        })
    }
}

fn absent(path: &Path) -> bool {
    path == Path::new(ABSENT)
}

// What a file looked like when it was compared. A link counts as the file it
// leads to, as in diff. One that leads to no file is compared by its target.
#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
    link: bool,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let entry = path.symlink_metadata().ok()?;
    let link = entry.is_symlink();
    let file = if link { path.metadata() } else { Ok(entry) };
    match file {
        Ok(file) if file.is_file() => Some(Stamp {
            size: file.len(),
            modified: file.modified().ok(),
            link: false,
        }),
        _ if link => Some(Stamp {
            size: fs::read_link(path).ok()?.as_os_str().len() as u64,
            modified: None,
            link,
        }),
        _ => None,
    }
}

type Files = BTreeMap<String, Stamp>;

struct Known {
    stamps: [Option<Stamp>; 2],
    // A second write can keep the size and, for a moment, the time.
    settled: bool,
    same: bool,
    // None until counted. A binary file has no counts.
    counts: Option<Option<Counts>>,
}

/// Repeats one comparison without reading what hasn't changed since.
pub struct Scanner {
    pair: Pair,
    known: HashMap<String, Known>,
    // Every folder to watch, the repositories among them, and folders of
    // theirs that Git doesn't list because they are empty.
    dirs: HashSet<PathBuf>,
    repositories: HashSet<PathBuf>,
    empty: HashSet<PathBuf>,
    observer: Option<Observer>,
    // A folder can change after it is listed and before it is watched.
    recheck: bool,
    /// Folders that could not be read.
    pub unlisted: Option<String>,
}

impl Scanner {
    pub fn new(pair: Pair) -> Self {
        Self {
            pair,
            known: HashMap::new(),
            dirs: HashSet::new(),
            repositories: HashSet::new(),
            empty: HashSet::new(),
            observer: None,
            recheck: false,
            unlisted: None,
        }
    }

    /// None if nothing is different from the last time. Otherwise adds what is
    /// to the changes that were noticed.
    pub fn scan(
        &mut self,
        noticed: &mut Changes,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<Arc<Snapshot>>> {
        let started = SystemTime::now();
        let listed = self.list(cancel);
        ensure!(!cancel(), "Cancelled");
        let [before, after] = listed?;
        let mut pairs = vec![];
        for (name, old) in self.partners(&before, &after) {
            let stamps = [before.get(old).copied(), after.get(name).copied()];
            pairs.push((old, name, stamps));
        }
        // A database is written through a file beside it.
        let quiet = matches!(noticed, Changes::Paths(paths) if paths.is_empty());
        let mut fresh = self.known.len() != pairs.len() || !self.pair.folders && !quiet;
        for &(old, name, stamps) in &pairs {
            if self.recall(name, stamps).is_none() {
                fresh = true;
                if let Changes::Paths(paths) = noticed {
                    paths.entry(self.path(true, old)).or_default();
                    paths.entry(self.path(false, name)).or_default();
                }
            }
        }
        if !fresh {
            return Ok(None);
        }
        let same = self.compare(&pairs, cancel);
        ensure!(!cancel(), "Cancelled");
        let settled = |stamp: &Option<Stamp>| {
            let modified = stamp.and_then(|s| s.modified);
            modified.is_none_or(|at| at + Duration::from_secs(2) < started)
        };
        let mut known = HashMap::with_capacity(pairs.len());
        let mut changes = BTreeMap::new();
        for ((old, name, stamps), same) in pairs.into_iter().zip(same) {
            if !same {
                changes.insert(name.to_owned(), change(old, name, stamps));
            }
            let counts = self.recall(name, stamps).and_then(|k| k.counts);
            let entry = Known {
                stamps,
                settled: stamps.iter().all(settled),
                same,
                counts,
            };
            known.insert(name.to_owned(), entry);
        }
        self.known = known;
        if self.pair.folders {
            self.pair_renames(&mut changes, &before, &after, cancel);
        }
        let mut statuses = BTreeMap::new();
        for change in changes.values() {
            *statuses.entry(change.kind).or_default() += 1;
        }
        Ok(Some(Arc::new(Snapshot {
            root: self.pair.root().to_owned(),
            left: Left::Folder(self.pair.folder(true).to_owned()),
            changes,
            files: after.into_keys().collect(),
            exact: true,
            statuses,
            ..Snapshot::default()
        })))
    }

    // Names on the right and what each is compared with. A name that is
    // only on the left stands for itself.
    fn partners<'a>(&self, before: &'a Files, after: &'a Files) -> BTreeMap<&'a str, &'a str> {
        if !self.pair.folders
            && let (Some(old), Some(new)) = (before.keys().next(), after.keys().next())
        {
            return BTreeMap::from([(new.as_str(), old.as_str())]);
        }
        let names = before.keys().chain(after.keys());
        names.map(|name| (name.as_str(), name.as_str())).collect()
    }

    fn list(&mut self, cancel: &(dyn Fn() -> bool + Sync)) -> Result<[Files; 2]> {
        // A side that is deleted and written again comes back in here.
        let parents = [&self.pair.before, &self.pair.after]
            .into_iter()
            .filter(|p| !absent(p))
            .filter_map(|p| p.parent())
            .map(Path::to_owned);
        self.dirs = parents.collect();
        self.repositories.clear();
        self.unlisted = None;
        if !self.pair.folders {
            let sides = [&self.pair.before, &self.pair.after];
            let mut files = sides.map(|_| Files::new());
            for (path, files) in sides.into_iter().zip(&mut files) {
                if !absent(path)
                    && let Some(stamp) = stamp(path)
                {
                    let name = path.file_name().map(Path::new).and_then(files::display);
                    files.insert(name.context("Invalid file name")?.into_owned(), stamp);
                }
            }
            ensure!(
                files.iter().any(|side| !side.is_empty()),
                "Neither file is there any more"
            );
            return Ok(files);
        }
        let mut lists = [&self.pair.before, &self.pair.after].map(|root| List {
            root,
            files: Files::new(),
            dirs: HashSet::new(),
            repositories: HashSet::new(),
            warning: None,
        });
        let [a, b] = &mut lists;
        std::thread::scope(|scope| {
            let left = scope.spawn(|| a.read(cancel));
            let right = b.read(cancel);
            left.join().unwrap().and(right)
        })?;
        Ok(lists.map(|list| {
            self.dirs.extend(list.dirs);
            self.repositories.extend(list.repositories);
            self.unlisted = self.unlisted.take().or(list.warning);
            list.files
        }))
    }

    fn recall(&self, name: &str, stamps: [Option<Stamp>; 2]) -> Option<&Known> {
        let known = self.known.get(name)?;
        (known.settled && known.stamps == stamps).then_some(known)
    }

    fn compare(
        &self,
        pairs: &[(&str, &str, [Option<Stamp>; 2])],
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Vec<bool> {
        parallel(pairs, cancel, |&(old, name, stamps)| {
            if let Some(known) = self.recall(name, stamps) {
                return known.same;
            }
            let [Some(a), Some(b)] = stamps else {
                return false;
            };
            a.size == b.size && a.link == b.link && self.equal(old, name, a, cancel)
        })
    }

    fn path(&self, base: bool, name: &str) -> PathBuf {
        self.pair.folder(base).join(relative(name))
    }

    // A file that can't be read is listed, and opening it shows the reason.
    fn equal(&self, old: &str, new: &str, stamp: Stamp, cancel: &dyn Fn() -> bool) -> bool {
        let Stamp { size, link, .. } = stamp;
        let paths = [self.path(true, old), self.path(false, new)];
        let [a, b] = &paths;
        if link {
            return fs::read_link(a).is_ok_and(|a| fs::read_link(b).is_ok_and(|b| a == b));
        }
        same_bytes(a, b, size, cancel).unwrap_or(false)
    }

    // An identical file that moved. An edited one is found block by block
    // with other moved code.
    fn pair_renames(
        &self,
        changes: &mut BTreeMap<String, Change>,
        before: &Files,
        after: &Files,
        cancel: &dyn Fn() -> bool,
    ) {
        // Generated files can have the same size by the thousand.
        const NEAR: usize = 256;
        const TRIES: usize = 8;
        let same_name = |a: &str, b: &str| a.rsplit('/').next() == b.rsplit('/').next();
        let mut gone: HashMap<u64, Vec<&str>> = HashMap::new();
        for (name, stamp) in before {
            if stamp.size != 0 && !stamp.link && !after.contains_key(name) {
                gone.entry(stamp.size).or_default().push(name);
            }
        }
        for (name, stamp) in after {
            if cancel() {
                return;
            }
            let Some(old) = gone.get_mut(&stamp.size).filter(|_| !stamp.link) else {
                continue;
            };
            if before.contains_key(name) {
                continue;
            }
            let mut order: Vec<_> = (0..old.len().min(NEAR)).collect();
            order.sort_by_key(|&i| !same_name(old[i], name));
            let mut order = order.into_iter().take(TRIES);
            if let Some(i) = order.find(|&i| self.equal(old[i], name, *stamp, cancel)) {
                let old = old.swap_remove(i);
                changes.remove(old);
                let change = changes.get_mut(name).expect("a new file is a change");
                change.kind = 'R';
                change.old = Some(old.to_owned());
                change.similarity = Some(100);
            }
        }
    }

    /// Count changed lines with the caller's diff. Binary and very large
    /// files have no counts, like in a comparison Git makes.
    pub fn count(
        &mut self,
        s: &Snapshot,
        diff: impl Fn(&[u8], &[u8]) -> Counts + Sync,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Stats {
        let changes: Vec<_> = s.changes.iter().collect();
        let counts = parallel(&changes, cancel, |&(name, change)| {
            if change.kind == 'R' {
                return Some(Counts::default());
            }
            let known = self.known.get(name).and_then(|k| k.counts);
            if let Some(counts) = known {
                return counts;
            }
            if change.modes != [0; 2] {
                return None;
            }
            let old = change.old.as_deref().unwrap_or(name);
            let read = |base, name, gone| match gone {
                true => Some(vec![]),
                false => text(&self.path(base, name)),
            };
            let before = read(true, old, change.kind == 'A')?;
            let after = read(false, name, change.kind == 'D')?;
            Some(diff(&before, &after))
        });
        if cancel() {
            return Stats::new();
        }
        for (&(name, _), counts) in changes.iter().zip(&counts) {
            if let Some(known) = self.known.get_mut(name) {
                known.counts = Some(*counts);
            }
        }
        let names = changes.iter().map(|(name, _)| (*name).clone());
        names
            .zip(counts)
            .filter_map(|(name, counts)| Some((name, counts?)))
            .collect()
    }

    /// Follow the folders of the last scan.
    pub fn watch(&mut self, structural: bool, cancel: &dyn Fn() -> bool) -> Result<()> {
        let observer = match &mut self.observer {
            Some(observer) => observer,
            None => self.observer.insert(Observer::new()?),
        };
        let mut dirs = &self.dirs | &self.empty;
        let grown = !observer.watches(&dirs);
        self.recheck = false;
        observer.subscribe(dirs.clone())?;
        if structural && !self.repositories.is_empty() {
            for root in &self.repositories {
                let inside = self.dirs.iter().filter(|dir| dir.starts_with(root));
                let inside = inside.cloned().collect();
                include_empty(root, &mut dirs, inside, cancel)?;
            }
            self.empty = &dirs - &self.dirs;
            observer.subscribe(dirs)?;
        }
        self.recheck = grown;
        Ok(())
    }

    pub fn due(&mut self) -> Option<Changes> {
        if std::mem::take(&mut self.recheck) {
            return Some(Changes::Paths(HashMap::new()));
        }
        let changes = self.observer.as_mut()?.due()?;
        let sides = [&self.pair.before, &self.pair.after];
        if !self.pair.folders {
            return sides.iter().any(|p| changes.touches(p)).then_some(changes);
        }
        let Changes::Paths(mut paths) = changes else {
            return Some(Changes::All);
        };
        paths.retain(|path, structural| {
            sides.iter().any(|root| {
                let Ok(inside) = path.strip_prefix(root) else {
                    return *structural && root.starts_with(path);
                };
                // A log that Git ignores can grow all the time.
                let known = |name: Cow<str>| self.known.contains_key(name.as_ref());
                !inside.components().any(|c| c.as_os_str() == ".git")
                    && (*structural || files::display(inside).is_some_and(known))
            })
        });
        (!paths.is_empty()).then_some(Changes::Paths(paths))
    }
}

fn change(old: &str, name: &str, stamps: [Option<Stamp>; 2]) -> Change {
    let modes = stamps.map(|s| {
        if s.is_some_and(|s| s.link) {
            git::SYMLINK
        } else {
            0
        }
    });
    Change {
        kind: match stamps {
            [None, _] => 'A',
            [_, None] => 'D',
            _ if modes[0] != modes[1] => 'T',
            _ => 'M',
        },
        old: (old != name).then(|| old.to_owned()),
        modes,
        // Stands in for the ID of the contents that were reviewed. The file
        // on the right has its own check.
        blobs: stamps[0]
            .map(|s| {
                let at = s
                    .modified
                    .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
                format!("{} {}", s.size, at.unwrap_or_default().as_nanos())
            })
            .unwrap_or_default()
            .into(),
        ..Change::default()
    }
}

// The files of one folder. In a repository Git decides which belong to it.
struct List<'a> {
    root: &'a Path,
    files: Files,
    dirs: HashSet<PathBuf>,
    repositories: HashSet<PathBuf>,
    warning: Option<String>,
}

impl List<'_> {
    fn read(&mut self, cancel: &(dyn Fn() -> bool + Sync)) -> Result<()> {
        fs::read_dir(self.root).with_context(|| self.root.display().to_string())?;
        // Each is empty or ends with a slash.
        let mut pending = vec![String::new()];
        while let Some(prefix) = pending.pop() {
            ensure!(!cancel(), "Cancelled");
            let dir = self.root.join(relative(&prefix));
            self.dirs.insert(dir.clone());
            if dir.join(".git").exists()
                && let Ok(names) = git::listed(&dir, true, cancel)
            {
                self.repositories.insert(dir);
                for name in names {
                    self.add(format!("{prefix}{name}"), &mut pending);
                }
                continue;
            }
            let warning = files::walk(&dir, cancel, |name, ty, path| {
                if path.file_name().is_some_and(|name| name == ".git") {
                    return Walk::Skip;
                }
                if ty.is_dir() && !path.join(".git").exists() {
                    self.dirs.insert(path.to_owned());
                    return Walk::Descend;
                }
                self.add(format!("{prefix}{name}"), &mut pending);
                Walk::Skip
            });
            self.warning = self.warning.take().or(warning);
        }
        Ok(())
    }

    // Git can still name a file that is gone, and names a repository inside
    // this one like a file.
    fn add(&mut self, mut name: String, pending: &mut Vec<String>) {
        let path = self.root.join(relative(&name));
        if let Some(stamp) = stamp(&path) {
            if let Some(dir) = path.parent()
                && !self.dirs.contains(dir)
            {
                let dirs = dir.ancestors().take_while(|dir| dir.starts_with(self.root));
                self.dirs.extend(dirs.map(Path::to_owned));
            }
            self.files.insert(name, stamp);
        } else if path.is_dir() && !path.is_symlink() {
            if !name.ends_with('/') {
                name.push('/');
            }
            pending.push(name);
        }
    }
}

// Both had this size when they were listed.
fn same_bytes(a: &Path, b: &Path, size: u64, cancel: &dyn Fn() -> bool) -> io::Result<bool> {
    let mut files = [fs::File::open(a)?, fs::File::open(b)?];
    let mut chunks = [(); 2].map(|_| vec![0; size.min(1 << 17) as usize]);
    let mut left = size;
    while left > 0 && !cancel() {
        let n = left.min(1 << 17) as usize;
        for (file, chunk) in files.iter_mut().zip(&mut chunks) {
            file.read_exact(&mut chunk[..n])?;
        }
        if chunks[0][..n] != chunks[1][..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(left == 0)
}

fn text(path: &Path) -> Option<Vec<u8>> {
    const LIMIT: u64 = 4 << 20;
    let mut data = vec![];
    let file = fs::File::open(path).ok()?;
    file.take(LIMIT + 1).read_to_end(&mut data).ok()?;
    let text = data.len() as u64 <= LIMIT && !data[..data.len().min(8000)].contains(&0);
    text.then_some(data)
}

// Results in the order of the items, or none at all if cancelled.
fn parallel<T: Sync, R: Send>(
    items: &[T],
    cancel: &(dyn Fn() -> bool + Sync),
    run: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = vec![];
        while !cancel() {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(i) else { break };
            done.push((i, run(item)));
        }
        done
    };
    let mut done = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads.min(items.len()))
            .map(|_| scope.spawn(work))
            .collect();
        let mut done = work();
        done.extend(others.into_iter().flat_map(|t| t.join().unwrap()));
        done
    });
    if done.len() < items.len() {
        return vec![];
    }
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{init, run};

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    fn kinds(s: &Snapshot) -> String {
        let changes = s.changes.iter();
        let kinds: Vec<_> = changes
            .map(|(name, c)| format!("{} {name}", c.kind))
            .collect();
        kinds.join(", ")
    }

    #[test]
    fn a_folder_is_compared_without_what_git_ignores_and_again_as_it_changes() -> Result<()> {
        // One side is a repository, as with a copy of a project.
        let (before, after) = (tempfile::tempdir()?, init());
        let (a, b) = (before.path(), after.path());
        write(
            a,
            &[
                ("same", "1\n"),
                ("edit", "a\nb\n"),
                ("gone", "x\n"),
                ("old/moved", "file\n"),
            ],
        );
        write(
            b,
            &[
                ("same", "1\n"),
                ("edit", "a\nc\n"),
                ("new/moved", "file\n"),
                ("nested/f", "2"),
            ],
        );
        write(b, &[(".gitignore", "target\n"), ("target/out", "3")]);
        run(&b.join("nested"), &["init"]);
        let mut scanner = Scanner::new(Pair {
            before: a.into(),
            after: b.into(),
            folders: true,
        });
        let run = |scanner: &mut Scanner, noticed| -> Result<_> {
            let mut noticed = Changes::Paths(noticed);
            let s = scanner.scan(&mut noticed, &|| false)?;
            Ok((s.unwrap(), noticed))
        };
        let (s, _) = run(&mut scanner, HashMap::new())?;
        assert_eq!(
            kinds(&s),
            "A .gitignore, M edit, D gone, A nested/f, R new/moved"
        );
        assert_eq!(s.changes["new/moved"].old.as_deref(), Some("old/moved"));
        // Neither side can be taken for a revision.
        assert_eq!([true, false].map(|base| s.revision(base)), [None; 2]);
        assert_eq!([true, false].map(|base| s.folder(base)), [Some(a), Some(b)]);
        let lines = |old: &[u8], new: &[u8]| Counts {
            minus: old.len(),
            plus: new.len(),
        };
        let stats = scanner.count(&s, lines, &|| false);
        assert_eq!((stats["gone"].minus, stats["gone"].plus), (2, 0));
        assert_eq!((stats["edit"].minus, stats["edit"].plus), (4, 4));

        // The same size and time is not enough to skip a recent write.
        write(b, &[("same", "2\n"), ("edit", "a\nb\n")]);
        write(a, &[(".gitignore", "target\n")]);
        let (next, noticed) = run(&mut scanner, HashMap::new())?;
        assert!(noticed.affects(&s, &next, "same"));
        let s = next;
        assert_eq!(kinds(&s), "D gone, A nested/f, R new/moved, M same");
        Ok(())
    }

    #[test]
    fn two_files_keep_their_names_and_can_be_missing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(root, &[("a/x.old", "1"), ("b/x", "2")]);
        let scan = |before: &Path, after: &Path| {
            let pair = Pair {
                before: before.into(),
                after: after.into(),
                folders: false,
            };
            let names = pair.names().map(|name| name.into_owned());
            let s = Scanner::new(pair).scan(&mut Changes::All, &|| false)?;
            anyhow::Ok((names, s.unwrap()))
        };
        let [old, new, absent] = [root.join("a/x.old"), root.join("b/x"), ABSENT.into()];
        let (names, s) = scan(&old, &new)?;
        assert_eq!(names, ["x.old", "x"]);
        assert_eq!(
            (kinds(&s), s.path_on_side("x", true)),
            ("M x".into(), "x.old")
        );
        // Git names a missing side like this for a file it added or deleted.
        assert_eq!(kinds(&scan(&absent, &new)?.1), "A x");
        let (_, s) = scan(&old, &absent)?;
        assert_eq!(kinds(&s), "D x.old");
        assert_eq!(s.folder(true), old.parent());
        let (names, s) = scan(&new, &new)?;
        assert_eq!(
            (names, kinds(&s)),
            (["x".into(), "x".into()], String::new())
        );
        let same = root.join("a/x");
        fs::write(&same, "2")?;
        assert_eq!(scan(&same, &new)?.0, ["a/x", "b/x"]);
        Ok(())
    }
}
