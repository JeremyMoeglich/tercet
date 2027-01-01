//! Listing a very large comparison again after a few of its files changed.
//!
//! What two commits differ in never changes, so that list is kept, and the
//! files that differ from HEAD are laid over it. Nothing here depends on the
//! list before, so what a scan saw while files changed is gone with the next.
use super::{
    Change, GITLINK, INDEX, RENAMES, SYMLINK, diff, feed, git, nul, paths, raw, run, use_index,
    worktree,
};
use crate::files::{git_paths, native};
use crate::scratch::Scratch;
use anyhow::{Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};

/// What a scan leaves for the next one of the same comparison.
#[derive(Default)]
pub struct Kept {
    /// Below this a full scan is quick, and any two files can be a rename.
    pub(super) large: bool,
    committed: Option<Committed>,
    #[cfg(test)]
    used: usize,
}

struct Committed {
    left: String,
    head: String,
    // Unlike those of a snapshot these name the new objects too.
    changes: BTreeMap<String, Change>,
}

// Git then pairs only files with the same contents, and after that similar
// ones whose name is unique among the rest of either side.
pub(super) fn large(changes: &BTreeMap<String, Change>) -> bool {
    let count = |kind| changes.values().filter(|c| c.kind == kind).count();
    count('A') * count('D') > RENAMES * RENAMES
}

// Reading files up to this size takes no time.
const LARGE: u64 = 1 << 20;

// Whether to name these in a command. Windows bounds its length.
fn few(paths: &[&str]) -> bool {
    paths.len() <= 512 && paths.iter().map(|p| p.len() + 3).sum::<usize>() <= 24000
}

impl Kept {
    /// Remember whether the next scan can start from the commits.
    pub(super) fn full_scan(&mut self, changes: &BTreeMap<String, Change>, exact: bool) {
        self.large = !exact && large(changes);
        self.committed = self.committed.take().filter(|_| self.large);
    }

    /// None if it takes a full scan. The head is the one Git compared with to
    /// find the files that differ from it.
    pub(super) fn changes(
        &mut self,
        root: &Path,
        left: &str,
        head: Option<&str>,
        state: &worktree::Status,
        index: &Scratch,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<BTreeMap<String, Change>>> {
        // The index differs from itself over time, unlike a commit.
        let fixed = left != INDEX && state.unmerged.is_empty();
        let Some(head) = head.filter(|_| self.large && fixed) else {
            return Ok(None);
        };
        let old = self.committed.take().filter(|c| c.left == left);
        let list = || {
            let committed = match old {
                Some(c) if c.head == head => c,
                Some(c) => c.moved(root, head, cancel)?,
                None => Committed::read(root, left, head, cancel)?,
            };
            let committed = self.committed.insert(committed);
            let sides = Sides {
                root,
                left,
                right: None,
                index: Some(index),
                cancel,
            };
            sides.overlay(&committed.changes, &state.dirty)
        };
        let changes = match list() {
            Err(e) if cancel() => return Err(e),
            // A file can vanish at any moment. A full scan has its own ways.
            result => result.unwrap_or(None),
        };
        #[cfg(test)]
        {
            self.used += usize::from(changes.is_some());
        }
        let on_disk = |(path, change): (_, Change)| (path, change.uncommitted());
        Ok(changes.map(|list| list.into_iter().map(on_disk).collect()))
    }
}

impl Committed {
    fn read(root: &Path, left: &str, head: &str, cancel: &dyn Fn() -> bool) -> Result<Self> {
        let mut cmd = diff(root, left, Some(head), false, &["--raw"]);
        Ok(Self {
            left: left.into(),
            head: head.into(),
            changes: raw(&run(&mut cmd, cancel)?, true)?,
        })
    }

    fn moved(mut self, root: &Path, head: &str, cancel: &dyn Fn() -> bool) -> Result<Self> {
        let format = ["--name-only", "--no-renames"];
        let mut cmd = diff(root, &self.head, Some(head), false, &format);
        let changed = paths(run(&mut cmd, cancel)?)?.into_iter().collect();
        let sides = Sides {
            root,
            left: &self.left,
            right: Some(head),
            index: None,
            cancel,
        };
        let Some(changes) = sides.overlay(&self.changes, &changed)? else {
            return Self::read(root, &self.left, head, cancel);
        };
        self.changes = changes;
        self.head = head.into();
        Ok(self)
    }
}

/// A file that only one side has.
#[derive(Clone, Copy)]
struct File<'a> {
    path: &'a str,
    id: &'a str,
    deleted: bool,
    paired: bool,
}

impl<'a> File<'a> {
    fn of((path, change): (&'a String, &'a Change)) -> impl Iterator<Item = Self> {
        let old = match change.kind {
            'D' => Some(path),
            _ => change.old.as_ref(),
        };
        let new = (change.kind == 'A' || change.old.is_some()).then_some(path);
        let paired = old.is_some() && new.is_some();
        let mut ids = change.blobs.split_ascii_whitespace();
        let mut file = move |path: &'a String, deleted| File {
            path,
            id: ids.next().unwrap_or_default(),
            deleted,
            paired,
        };
        let old = old.map(|path| file(path, true));
        let new = new.map(|path| file(path, false));
        old.into_iter().chain(new)
    }

    fn name(&self) -> &'a str {
        self.path.rsplit('/').next().unwrap()
    }
}

// How many deleted and added files have something in common, and how many of
// those are certain to be left when Git gets to the names.
#[derive(Default)]
struct Shared {
    all: [usize; 2],
    left: [usize; 2],
}

type Common<'a> = HashMap<&'a str, Shared>;

/// The files that could be paired differently now, sorted, and the names Git
/// may pair them by. These share their contents or name with one that is, all
/// the way from the changed ones, which are those before and the fresh ones.
fn related<'a>(
    now: &[File<'a>],
    before: &[File<'a>],
    fresh: impl Iterator<Item = File<'a>>,
) -> (Vec<File<'a>>, Common<'a>) {
    let mut near: HashSet<_> = fresh.map(|f| f.path).collect();
    loop {
        let mut ids = Common::new();
        let mut names = Common::new();
        let around = now.iter().filter(|f| near.contains(f.path));
        for f in around.chain(before) {
            ids.entry(f.id).or_default();
            names.entry(f.name()).or_default();
        }
        ids.remove("");
        for (i, f) in now.iter().chain(before).enumerate() {
            let side = usize::from(f.deleted);
            if let Some(shared) = ids.get_mut(f.id) {
                shared.all[side] += 1;
            }
            if let Some(shared) = names.get_mut(f.name()) {
                let left = i < now.len() && !f.paired && !near.contains(f.path);
                shared.all[side] += 1;
                shared.left[side] += usize::from(left);
            }
        }
        for common in [&mut ids, &mut names] {
            common.retain(|_, s| !s.all.contains(&0) && s.left.iter().all(|&n| n < 2));
        }
        let found = |f: &&File| ids.contains_key(f.id) || names.contains_key(f.name());
        let mut found: Vec<_> = now.iter().filter(found).copied().collect();
        let count = near.len();
        near.extend(found.iter().map(|f| f.path));
        if near.len() == count {
            found.sort_unstable_by_key(|f| f.path);
            return (found, names);
        }
    }
}

/// The right side is a commit, or the disk along with an index that lists its
/// new files.
struct Sides<'a> {
    root: &'a Path,
    left: &'a str,
    right: Option<&'a str>,
    index: Option<&'a Scratch>,
    cancel: &'a dyn Fn() -> bool,
}

impl Sides<'_> {
    fn list(&self, renames: &str, paths: &[&str]) -> Result<BTreeMap<String, Change>> {
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let format = ["--raw", "-l1000", renames];
        let mut cmd = diff(self.root, self.left, self.right, false, &format);
        if let Some(index) = self.index {
            use_index(&mut cmd, index);
        }
        // Naming more files than this is slower than listing all.
        if few(paths) {
            cmd.args(paths.iter().map(|p| native(p)));
        }
        let mut list = raw(&run(&mut cmd, self.cancel)?, true)?;
        // A name also stands for what is below a folder.
        list.retain(|p, _| paths.binary_search(&p.as_str()).is_ok());
        Ok(list)
    }

    /// Update a list whose files are the same except for these. None if Git
    /// might pair other files than the ones looked at.
    fn overlay(
        &self,
        list: &BTreeMap<String, Change>,
        changed: &HashSet<String>,
    ) -> Result<Option<BTreeMap<String, Change>>> {
        if !large(list) {
            return Ok(None);
        }
        let mut paths: Vec<_> = changed.iter().map(String::as_str).collect();
        paths.sort_unstable();
        let mut fresh = self.list("--no-renames", &paths)?;
        if self.right.is_none() {
            let listed = list.iter().chain(&fresh).flat_map(File::of);
            let deleted: HashSet<_> = listed.filter(|f| f.deleted).map(|f| f.id).collect();
            let skip = unlike(self.root, &fresh, deleted, self.cancel)?;
            identify(self.root, &mut fresh, &skip, self.cancel)?;
        }
        let (before, same): (Vec<_>, Vec<_>) = list
            .iter()
            .flat_map(File::of)
            .partition(|f| changed.contains(f.path));
        let now: Vec<_> = fresh.iter().flat_map(File::of).chain(same).collect();
        let (near, names) = related(&now, &before, fresh.iter().flat_map(File::of));
        let Some(paired) = self.pair(&near, &names)? else {
            return Ok(None);
        };
        let near: HashSet<_> = near.iter().map(|f| f.path).collect();
        let same = |path: &str| !changed.contains(path) && !near.contains(path);
        let same = list
            .iter()
            .filter(|(p, c)| same(p) && c.old.as_deref().is_none_or(same));
        let alone = fresh.iter().filter(|(p, _)| !near.contains(p.as_str()));
        let result: BTreeMap<_, _> = same
            .chain(alone)
            .map(|(p, c)| (p.clone(), c.clone()))
            .chain(paired)
            .collect();
        Ok(large(&result).then_some(result))
    }

    // Among so few files Git also pairs those that differ in name. It is up to
    // a full scan then, and also if a file has changed since it was listed.
    fn pair(&self, near: &[File], names: &Common) -> Result<Option<BTreeMap<String, Change>>> {
        let paths: Vec<_> = near.iter().map(|f| f.path).collect();
        if !few(&paths) {
            return Ok(None);
        }
        // This is how similar files of the same name have to be.
        let paired = self.list("-M75%", &paths)?;
        let find = |f: File| Some(near[paths.binary_search(&f.path).ok()?]);
        let mut left = HashMap::<_, [usize; 2]>::new();
        let mut similar = vec![];
        let mut seen = 0;
        for change in &paired {
            let Some(files) = File::of(change).map(find).collect::<Option<Vec<_>>>() else {
                return Ok(None);
            };
            seen += files.len();
            if let [old, new] = files[..] {
                if old.id == new.id && !old.id.is_empty() {
                    continue;
                }
                if old.name() != new.name() || !names.contains_key(old.name()) {
                    return Ok(None);
                }
                similar.push(old.name());
            }
            for f in files {
                left.entry(f.name()).or_default()[usize::from(f.deleted)] += 1;
            }
        }
        let certain = seen == near.len() && similar.iter().all(|name| left[name] == [1, 1]);
        Ok(certain.then_some(paired))
    }
}

// Git doesn't name the contents of a file that isn't as in the index.
fn unnamed(change: &Change) -> bool {
    change.kind == 'A' && change.blobs.bytes().all(|b| b == b'0')
}

/// The new files that are too large to read each time, and whose size already
/// tells that they have the contents of no deleted file.
fn unlike(
    root: &Path,
    changes: &BTreeMap<String, Change>,
    deleted: HashSet<&str>,
    cancel: &dyn Fn() -> bool,
) -> Result<HashSet<String>> {
    let large = |(path, change): (&String, &Change)| {
        let size = fs::symlink_metadata(root.join(native(path))).ok()?.len();
        (unnamed(change) && change.modes[1] != GITLINK && size > LARGE)
            .then(|| (path.clone(), size))
    };
    let mut large: HashMap<_, _> = changes.iter().filter_map(large).collect();
    if large.is_empty() {
        return Ok(HashSet::new());
    }
    // These can turn a file into one of any size. Other rules only drop
    // carriage returns.
    let mut cmd = git(root);
    cmd.args(["check-attr", "--stdin", "-z"]);
    cmd.args(["filter", "ident", "working-tree-encoding"]);
    let rules = feed(&mut cmd, nul(large.keys().map(String::as_str)), cancel)?;
    let rules = git_paths(&rules)?;
    let mut rules = rules.split_terminator('\0');
    while let (Some(path), Some(_), Some(value)) = (rules.next(), rules.next(), rules.next()) {
        if !matches!(value, "unspecified" | "unset") {
            large.remove(path);
        }
    }
    let mut cmd = git(root);
    cmd.args(["cat-file", "--buffer", "--batch-check=%(objectsize)"]);
    let ids: Vec<_> = deleted.into_iter().collect();
    let sizes = feed(&mut cmd, ids.join("\n").into(), cancel)?;
    let sizes = std::str::from_utf8(&sizes)?.lines().map(str::parse);
    // Some may not be here, like the commit of a submodule.
    let Ok(sizes) = sizes.collect::<Result<BTreeSet<u64>, _>>() else {
        return Ok(HashSet::new());
    };
    large.retain(|_, size| sizes.range(*size / 2..=*size).next().is_none());
    Ok(large.into_keys().collect())
}

// Find out the names of their contents, without storing anything.
fn identify(
    root: &Path,
    changes: &mut BTreeMap<String, Change>,
    skip: &HashSet<String>,
    cancel: &dyn Fn() -> bool,
) -> Result<()> {
    let mut files = vec![];
    for (path, change) in changes.iter_mut().filter(|(_, c)| unnamed(c)) {
        change.blobs = Default::default();
        match change.modes[1] {
            GITLINK => bail!("Another commit than in the index"),
            SYMLINK => {
                let target = fs::read_link(root.join(native(path)))?;
                let target = target.as_os_str().as_encoded_bytes().to_vec();
                let id = feed(git(root).args(["hash-object", "--stdin"]), target, cancel)?;
                change.blobs = std::str::from_utf8(&id)?.trim_end().into();
            }
            _ if skip.contains(path) => {}
            _ => files.push((path, change)),
        }
    }
    for some in files.chunks_mut(100) {
        let mut cmd = git(root);
        cmd.args(["hash-object", "--"])
            .args(some.iter().map(|(p, _)| native(p)));
        let ids = run(&mut cmd, cancel)?;
        let ids: Vec<_> = std::str::from_utf8(&ids)?.lines().collect();
        ensure!(ids.len() == some.len(), "Missing object names");
        for ((_, change), id) in some.iter_mut().zip(ids) {
            change.blobs = id.into();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Compare, index, scan};
    use super::*;
    use crate::fixtures;

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as usize % n
        }
    }

    // Few enough versions that files often have the same contents or nearly.
    fn text(file: usize, version: usize) -> String {
        let line = |i| match i < version * 3 {
            true => format!("changed {version} in {file} at {i}\n"),
            false => format!("line {i} of file {file}\n"),
        };
        (0..20).map(line).collect()
    }

    // Git compares what is on disk where this rule is new.
    const CONVERTED: &str = "*.rs text eol=crlf\n";

    /// Files whose contents and names some others share.
    fn place(random: &mut Random) -> String {
        let dir = ["old", "new", "new/deep", "both", "src"][random.below(5)];
        match random.below(5) {
            0 => format!("{dir}/mod.rs"),
            1 => format!("{dir}/rare{}.rs", random.below(4)),
            _ => format!("{dir}/f{}", random.below(330)),
        }
    }

    fn step(root: &Path, random: &mut Random) -> String {
        let within = |dir: &Path, args: &[&str]| {
            // Many of these fail, for example without anything to commit.
            let name = ["-c", "user.name=T", "-c", "user.email=t@example.org"];
            let _ = super::git(dir).args(name).args(args).output();
            args.join(" ")
        };
        let git = |args: &[&str]| within(root, args);
        let path = place(random);
        let full = root.join(&path);
        let write = |path: &Path, data: String| {
            let _ = fs::create_dir_all(path.parent().unwrap());
            let _ = fs::write(path, data);
        };
        match random.below(38) {
            0..8 => {
                let (file, version) = (random.below(330), random.below(5));
                write(&full, text(file, version));
                format!("write {path} {file} {version}")
            }
            8..11 => {
                // Git finds these by name for as long as they are similar.
                let path = format!("new/rare{}.rs", random.below(4));
                let data = text(500 + random.below(4), 0);
                let lines = data.replacen("line", "word", random.below(9));
                write(&root.join(&path), lines);
                format!("edit {path}")
            }
            11..14 => {
                let _ = fs::remove_file(&full);
                format!("remove {path}")
            }
            14..17 => {
                let to = root.join(place(random));
                let _ = fs::create_dir_all(to.parent().unwrap());
                let _ = fs::rename(&full, &to);
                format!("move {path} to {}", to.display())
            }
            17 => git(&["add", "-A"]),
            18 => git(&["add", &path]),
            19 => git(&["add", "-N", "."]),
            20 => git(&["commit", "-qam", "edited"]),
            21 => git(&["commit", "-qm", "staged"]),
            22 => git(&[
                "reset",
                "-q",
                ["--soft", "--mixed", "--hard"][random.below(3)],
                "HEAD~1",
            ]),
            23 => git(&["reset", "-q", "--", &path]),
            24 => git(&["stash", "push", "-qu"]),
            25 => git(&["stash", "pop", "-q"]),
            26 => git(&["checkout", "-q", "main", "--", &path]),
            27 => git(&[
                "checkout",
                "-qf",
                ["work", "side", "HEAD~1"][random.below(3)],
            ]),
            28 => git(&["rm", "-q", "--cached", &path]),
            29 => {
                write(&root.join("ignored/file"), text(1, 1));
                write(&root.join(format!("{path}.log")), text(2, 2));
                let rules = ["ignored\n", "ignored\n*.log\n", "ignored\nnew/deep\n"];
                write(&root.join(".gitignore"), rules[random.below(3)].into());
                "ignore".into()
            }
            30 if random.below(3) == 0 => {
                // The folder gives way to a file.
                let _ = fs::remove_dir_all(root.join("new/deep"));
                write(&root.join("new/deep"), text(random.below(330), 0));
                "folder to file".into()
            }
            30 => {
                let _ = fs::remove_file(root.join("new/deep"));
                "file to folder".into()
            }
            31 => {
                let _ = fs::remove_file(&full);
                #[cfg(unix)]
                let _ = std::os::unix::fs::symlink("mod.rs", &full);
                format!("link {path}")
            }
            32 => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&full, fs::Permissions::from_mode(0o755));
                }
                format!("executable {path}")
            }
            33 => {
                let rule = ["", "f1* generated\n"][random.below(2)];
                write(&root.join(".gitattributes"), format!("{CONVERTED}{rule}"));
                write(&full, text(random.below(330), 0).replace('\n', "\r\n"));
                format!("attributes {path}")
            }
            34 => {
                let _ = fs::create_dir(root.join("inner"));
                let inner = root.join("inner");
                write(&inner.join("file"), text(random.below(9), 0));
                let actions: [&[&str]; 3] = [&["init"], &["add", "."], &["commit", "-qm", "inner"]];
                for args in &actions[..random.below(4)] {
                    within(&inner, args);
                }
                "repository".into()
            }
            35 => git(&["add", "inner"]),
            36 => git(&["cherry-pick", "side"]),
            _ => git(&["merge", "-q", "side"]),
        }
    }

    /// A branch where one folder was replaced with another.
    fn large_repository() -> Result<tempfile::TempDir> {
        let dir = fixtures::init();
        let root = dir.path();
        fs::write(root.join(".gitattributes"), CONVERTED)?;
        for folder in ["old", "new", "new/deep", "both", "src"] {
            fs::create_dir_all(root.join(folder))?;
        }
        for i in 0..330 {
            // Some of the files are the same as others.
            fs::write(
                root.join(format!("old/f{i}")),
                text(if i < 80 { i / 2 } else { i }, 0),
            )?;
            fs::write(root.join(format!("both/f{i}")), text(i, 1))?;
        }
        for folder in ["old", "src"] {
            fs::write(root.join(format!("{folder}/mod.rs")), text(400, 0))?;
        }
        for i in 0..4 {
            fs::write(root.join(format!("old/rare{i}.rs")), text(500 + i, 0))?;
        }
        fixtures::commit(root);
        fixtures::run(root, &["switch", "-qc", "side"]);
        fs::write(root.join("both/f7"), "side\n")?;
        fs::write(root.join("src/f1"), text(1, 4))?;
        fixtures::commit(root);
        fixtures::run(root, &["switch", "-qc", "work", "main"]);
        fs::remove_dir_all(root.join("old"))?;
        for i in 0..330 {
            fs::write(root.join(format!("new/f{i}")), text(1000 + i, 0))?;
        }
        for i in 0..40 {
            fs::write(root.join(format!("new/deep/f{i}")), text(i, 0))?;
            fs::write(root.join(format!("both/f{i}")), text(i, 2))?;
        }
        for i in 0..4 {
            fs::write(root.join(format!("new/rare{i}.rs")), text(500 + i, i))?;
        }
        fixtures::commit(root);
        fixtures::run(root, &["tag", "start"]);
        Ok(dir)
    }

    #[test]
    fn a_repeated_scan_lists_the_same_as_a_full_one() -> Result<()> {
        // To look for longer, set more steps or another seed.
        let number = |name| std::env::var(name).ok()?.parse().ok();
        let mut random = Random(
            number("TERCET_SEED")
                .unwrap_or(6usize)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15) as u64,
        );
        let dir = large_repository()?;
        let root = dir.path();
        let compare = Compare::since("main");
        let mut kept = Kept::default();
        let mut log = vec![];
        let steps = number("TERCET_STEPS").unwrap_or(20);
        for i in 0..steps {
            for _ in 0..=random.below(3) {
                log.push(step(root, &mut random));
            }
            let fresh = index(root, &compare)?;
            let again = scan(root, &compare, &mut kept, &|| false)?;
            let context = || format!("step {i} after {:#?}", &log[log.len().saturating_sub(8)..]);
            for (path, change) in &fresh.changes {
                let found = again.changes.get(path);
                assert_eq!(found, Some(change), "{path} {}", context());
            }
            assert_eq!(again.changes.len(), fresh.changes.len(), "{}", context());
            assert_eq!(again.files, fresh.files);
            assert_eq!(again.partial, fresh.partial);
            assert_eq!(again.statuses, fresh.statuses);
            // Stay where it matters.
            if !kept.large || fresh.statuses.contains_key(&'U') && random.below(2) == 0 {
                fixtures::run(root, &["checkout", "-qfB", "work", "start"]);
                log.push("start again".into());
            }
        }
        eprintln!("{} of {steps} scans were quick", kept.used);
        assert!(kept.used > steps / 4);
        Ok(())
    }

    #[test]
    fn a_repeated_scan_names_contents_like_git() -> Result<()> {
        let dir = large_repository()?;
        let root = dir.path();
        let git = |args: &[&str]| fixtures::run(root, args);
        let inner = root.join("inner");
        fs::create_dir(&inner)?;
        fixtures::run(&inner, &["init", "-q"]);
        fs::write(inner.join("file"), "inner\n")?;
        fixtures::commit(&inner);
        fs::write(root.join("windows"), "one\r\ntwo\r\n")?;
        let large = |line: &str| line.repeat(1 << 18);
        fs::write(root.join("large"), large("large\n"))?;
        git(&["switch", "-q", "main"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "more"]);
        git(&["checkout", "-q", "work"]);
        git(&["merge", "-q", "-m", "merge", "main"]);
        fs::write(root.join(".gitattributes"), "* text=auto\n")?;
        git(&["commit", "-qam", "rules"]);

        let compare = Compare::since("main");
        let mut kept = Kept::default();
        scan(root, &compare, &mut kept, &|| false)?;
        assert!(kept.large);
        git(&["mv", "windows", "both/renamed"]);
        fs::rename(&inner, root.join("both/moved"))?;
        git(&["add", "-A"]);
        fs::remove_file(root.join("large"))?;
        fs::write(root.join("both/large2"), large("large\r\n"))?;
        fs::write(root.join("both/larger"), large("larger than any\n"))?;
        for used in [1, 2] {
            let again = scan(root, &compare, &mut kept, &|| false)?;
            assert_eq!(again.changes["both/renamed"].kind, 'R');
            assert_eq!(again.changes["both/moved"].kind, 'R');
            assert_eq!(again.changes["both/large2"].kind, 'R');
            assert_eq!(again.changes, index(root, &compare)?.changes);
            assert_eq!(kept.used, used);
        }
        Ok(())
    }

    #[test]
    fn unstaged_changes_have_no_commit_to_keep() -> Result<()> {
        let dir = large_repository()?;
        let root = dir.path();
        let git = |args: &[&str]| fixtures::run(root, args);
        fs::remove_dir_all(root.join("new"))?;
        fs::create_dir(root.join("newer"))?;
        for i in 0..300 {
            fs::write(root.join(format!("newer/g{i}")), format!("{i}\n"))?;
        }
        git(&["add", "-N", "newer"]);
        let compare = Compare {
            base: INDEX.into(),
            ..Compare::since("main")
        };
        let mut kept = Kept::default();
        for _ in 0..2 {
            scan(root, &compare, &mut kept, &|| false)?;
        }
        assert!(kept.large);
        git(&["checkout", "--", "new/f1"]);
        let again = scan(root, &compare, &mut kept, &|| false)?;
        assert_eq!(again.changes, index(root, &compare)?.changes);
        Ok(())
    }
}
