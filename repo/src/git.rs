mod grep;
pub use grep::Grep;
pub mod patch;
mod worktree;
pub use worktree::*;

use crate::files::{git_paths, native};
use crate::process;
use crate::scratch::Scratch;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
};

// Where the commits of each linked worktree are kept. Deleting its folder
// leaves them there, along with its branch.
static HOMES: Mutex<BTreeMap<PathBuf, PathBuf>> = Mutex::new(BTreeMap::new());

fn remember_home(root: &Path) -> Option<()> {
    let link = fs::read_to_string(root.join(".git")).ok()?;
    let dir = root.join(link.strip_prefix("gitdir: ")?.trim_end());
    let common = fs::read_to_string(dir.join("commondir")).ok()?;
    let home = dunce::canonicalize(dir.join(common.trim_end())).ok()?;
    HOMES.lock().unwrap().insert(root.into(), home);
    Some(())
}

/// Whether this is no longer a worktree. A build that was still running can
/// leave a folder behind, where Git would answer for a repository around it.
pub fn gone(root: &Path) -> bool {
    matches!(root.join(".git").try_exists(), Ok(false))
}

// What to ask instead of a worktree that is gone.
fn home(root: &Path) -> Option<PathBuf> {
    let home = HOMES.lock().unwrap().get(root).cloned();
    home.filter(|_| gone(root))
}

/// Whether the commits to compare are still there without their worktree.
pub fn outlives(root: &Path, compare: &Compare) -> bool {
    compare.shared() && home(root).is_some()
}

pub(crate) fn git(root: &Path) -> Command {
    let mut c = crate::command("git");
    // A hook, alias or parent shell may have selected a different repository.
    // Always use the scope's checkout, index and object store. Keep the
    // user's Git configuration, including credentials and transport settings.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
    ] {
        c.env_remove(name);
    }
    let home = home(root);
    if home.is_some() {
        // This index belongs to another worktree, and reading attributes
        // takes some worktree even if they come from a commit.
        c.env("GIT_INDEX_FILE", root.join(".git/index"));
        c.env("GIT_WORK_TREE", ".");
    }
    c.current_dir(home.as_deref().unwrap_or(root))
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "diff.autoRefreshIndex=true",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    c
}

#[derive(Debug)]
struct Failed(ExitStatus, String);

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // An option this Git doesn't know is followed by a page of help.
        let (reason, _) = self.1.split_once("\nusage:").unwrap_or((&self.1, ""));
        match reason.trim() {
            "" => write!(f, "Git failed ({})", self.0),
            reason => f.write_str(reason),
        }
    }
}

/// Run Git and report a failure in its own words. The reader returns true to
/// stop before Git is done, for example at a result limit or hunk boundary.
pub(crate) fn stream<T: Send>(
    command: &mut Command,
    input: Option<Vec<u8>>,
    cancel: impl Fn() -> bool,
    read: impl FnOnce(ChildStdout) -> Result<(T, bool)> + Send,
) -> Result<T> {
    let (value, stopped, status, stderr) = process::pipe(command, input, cancel, read)?;
    if stopped || status.success() {
        return Ok(value);
    }
    let reason = String::from_utf8_lossy(&stderr).into_owned();
    Err(anyhow!(Failed(status, reason)))
}

// These are local Git records, not a size-limited server response.
pub(crate) fn run(command: &mut Command, cancel: impl Fn() -> bool) -> Result<Vec<u8>> {
    stream(command, None, cancel, process::all(u64::MAX))
}

pub(crate) fn feed(
    command: &mut Command,
    input: Vec<u8>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<u8>> {
    stream(command, Some(input), cancel, process::all(u64::MAX))
}

/// Some commands exit with 1 to say no, or that they found nothing. They may
/// still warn about a folder they could not open.
fn found<T>(result: Result<T>) -> Result<Option<T>> {
    let no = |f: &Failed| f.0.code() == Some(1);
    match result {
        Err(e) if e.downcast_ref().is_some_and(no) => Ok(None),
        result => result.map(Some),
    }
}

pub(crate) fn empty_tree(root: &Path) -> Result<String> {
    line(root, &["hash-object", "-t", "tree", "--stdin"])
}

pub fn repository(path: &Path) -> Result<PathBuf> {
    Ok(line(path, &["rev-parse", "--show-toplevel"])?.into())
}

// A repository stays one when Git can't read it, for example because it
// belongs to another user. Opening it then shows Git's explanation. The
// insides of a .git folder and bare repositories have no files to compare.
pub fn enclosing(path: &Path) -> Option<PathBuf> {
    if let Ok(root) = repository(path) {
        return Some(root);
    }
    if line(path, &["rev-parse", "--git-dir"]).is_ok() {
        return None;
    }
    path.ancestors()
        .find(|dir| {
            let git = dir.join(".git");
            git.is_file() || git.join("HEAD").exists()
        })
        .map(Path::to_owned)
}

// A repository checked out at a path inside this one, whether or not it
// was ever added as a submodule.
pub fn nested(root: &Path, path: &str) -> bool {
    let path = crate::files::relative(path);
    crate::files::entry_type(root, &path).is_some_and(|ty| ty.is_dir())
        && root.join(path).join(".git").exists()
}

pub(crate) fn line(root: &Path, args: &[&str]) -> Result<String> {
    output_line(git(root).args(args))
}

fn output_line(cmd: &mut Command) -> Result<String> {
    Ok(String::from_utf8(run(cmd, || false)?)?
        .trim_end_matches('\n')
        .to_owned())
}

fn fields(data: &[u8]) -> impl Iterator<Item = &str> {
    data.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::str::from_utf8(s).ok())
}

// Git's stage-zero blob syntax is :0:path. A colon cannot occur in a
// ref name, so it fits the two existing endpoint slots without ambiguity.
pub const INDEX: &str = ":0";
pub const PARENT: &str = ":parent";
const BRANCH: &str = ":branch";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Local {
    All,
    Staged,
    Unstaged,
}

impl Local {
    pub fn comparison(self) -> Compare {
        let (base, target) = match self {
            Self::All => ("HEAD", ""),
            Self::Staged => ("HEAD", INDEX),
            Self::Unstaged => (INDEX, ""),
        };
        Compare {
            base: base.into(),
            target: target.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Compare {
    // A target alone browses its tree. A base alone compares against disk.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
}
impl Compare {
    pub fn branch() -> Self {
        Self::since(BRANCH)
    }

    // The menu of every worktree lists these.
    pub fn standard(&self) -> bool {
        self.auto_worktree()
            || [Local::All, Local::Staged, Local::Unstaged]
                .iter()
                .any(|layer| layer.comparison() == *self)
    }

    pub fn through(target: String) -> Self {
        Self {
            target,
            ..Self::branch()
        }
    }

    pub fn automatic(&self) -> bool {
        self.base == BRANCH
    }

    pub fn auto_worktree(&self) -> bool {
        self.automatic() && self.live()
    }

    pub fn since(base: &str) -> Self {
        Self {
            base: base.into(),
            target: String::new(),
        }
    }

    pub fn snapshot(target: String) -> Self {
        Self {
            base: String::new(),
            target,
        }
    }
    pub fn snapshot_only(&self) -> bool {
        self.base.is_empty() && !self.live()
    }

    pub fn commit(target: String) -> Self {
        Self {
            base: PARENT.into(),
            target,
        }
    }

    pub fn label(&self) -> String {
        match (self.base.as_str(), self.target.as_str()) {
            (BRANCH, "") => "Branch changes".into(),
            ("HEAD", INDEX) => "Staged changes".into(),
            (INDEX, "") => "Unstaged changes".into(),
            ("HEAD", "") => "Uncommitted changes".into(),
            (BRANCH | "", target) if branch_ref(target) => self.branch_label(),
            (BRANCH, target) => format!("Through {}", ref_label(target)),
            ("", target) => format!("Snapshot · {}", ref_label(target)),
            (PARENT, target) => format!("Commit {}", ref_label(target)),
            (base, "") if branch_ref(base) => format!("Branch changes since {}", ref_label(base)),
            (base, target) if branch_ref(base) && branch_ref(target) => {
                format!("{} since {}", self.branch_label(), ref_label(base))
            }
            (base, target) if branch_ref(base) => {
                format!("{} branch point → {}", ref_label(base), ref_label(target))
            }
            (base, target) => format!("{} → {}", ref_label(base), ref_label(target)),
        }
    }

    pub fn branch_label(&self) -> String {
        let kind = if self.target.starts_with("refs/remotes/") {
            "Last fetched"
        } else {
            "Local"
        };
        format!("{kind} · {}", ref_label(&self.target))
    }

    pub fn live(&self) -> bool {
        self.target.is_empty()
    }

    // Conservatively keep HEAD, the index, revision expressions and
    // checkout-specific refs with the worktree that can resolve them.
    pub fn shared(&self) -> bool {
        let shared = |r: &str| oid(r) || branch_ref(r) || r.starts_with("refs/tags/");
        shared(&self.target)
            && (self.snapshot_only()
                || matches!(self.base.as_str(), PARENT | BRANCH)
                || shared(&self.base))
    }

    // Every comparison goes by its full names, so that the same one is
    // recognized however it was typed. Keep a branch distinct from a commit
    // at its tip, including when a tag has the same short name. HEAD and
    // revision expressions stay exact.
    pub fn qualified(mut self, root: &Path) -> Result<Self> {
        for rev in [&mut self.base, &mut self.target] {
            // Keep the suffix intact, but watch the underlying branch for
            // expressions such as topic~2 or topic^.
            let prefix = rev.split(['~', '^']).next().unwrap();
            if matches!(prefix, "" | "HEAD" | "@" | INDEX | PARENT | BRANCH)
                || prefix.starts_with("refs/")
                || oid(prefix)
            {
                continue;
            }
            let name = line(
                root,
                &[
                    "rev-parse",
                    "--symbolic-full-name",
                    "--verify",
                    "--end-of-options",
                    prefix,
                ],
            )
            .with_context(|| Unresolved(prefix.to_owned()))?;
            if branch_ref(&name) || name.starts_with("refs/tags/") {
                rev.replace_range(..prefix.len(), &name);
            }
        }
        Ok(self)
    }

    // Validate a prospective picker change before replacing the current review.
    // CLI snapshot comparisons may intentionally be reversed or identical.
    pub fn check(&self, root: &Path) -> Result<()> {
        let op = Operation::read(root, &|| false);
        self.endpoints(root, true, None, &op, &|| false).map(|_| ())
    }

    fn endpoints(
        &self,
        root: &Path,
        check: bool,
        head: Option<&str>,
        operation: &Operation,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(String, Option<String>)> {
        if self.base.is_empty() {
            ensure!(
                !self.live() && self.target != INDEX,
                "Choose a revision for this snapshot"
            );
            let id = resolve(root, &self.target)?;
            return Ok((id.clone(), Some(id)));
        }
        if self.base == INDEX {
            ensure!(self.live(), "Compare staged files with the working tree");
            return Ok((INDEX.into(), None));
        }
        let right = match self.target.as_str() {
            "" => None,
            INDEX => Some(INDEX.to_owned()),
            rev => Some(resolve(root, rev)?),
        };
        if self.base == PARENT {
            let commit = right
                .as_deref()
                .filter(|r| *r != INDEX)
                .context("Choose a commit")?;
            let base = match parents(root, commit)?.split_ascii_whitespace().next() {
                Some(first) => resolve(root, first).context(
                    "First parent unavailable · Fetch more history to compare this commit",
                )?,
                None => empty_tree(root)?,
            };
            return Ok((base, right));
        }
        let left = match (self.base.as_str(), head) {
            ("HEAD", Some(id)) => Ok(id.to_owned()),
            _ => resolve(root, &self.base),
        };
        if left.is_err() {
            if (self.live() || self.target == INDEX) && self.base == "HEAD" {
                return Ok((empty_tree(root)?, right));
            }
            // A root commit has no parent. Its diff starts at Git's empty tree.
            if oid(&self.base) && self.base == empty_tree(root)? {
                return Ok((self.base.clone(), right));
            }
        }
        let mut left = left?;
        let target = right.as_deref().filter(|r| *r != INDEX).unwrap_or("HEAD");
        if branch_ref(&self.base) {
            left = operation
                .fork(root, &left, target, cancel)
                .context("No shared history with this branch")?;
        } else if check {
            ensure!(
                is_ancestor(root, &left, target, cancel)?,
                "The start must be an ancestor of the end commit"
            );
        }
        if check {
            ensure!(
                right.as_ref() != Some(&left),
                "Choose a target after the start of the range"
            );
        }
        Ok((left, right))
    }
}

fn is_ancestor(root: &Path, old: &str, new: &str, cancel: &dyn Fn() -> bool) -> Result<bool> {
    let args = ["merge-base", "--is-ancestor", old, new];
    Ok(found(run(git(root).args(args), cancel))?.is_some())
}

// A shallow boundary looks like a root to rev-list and log. The object
// header still records its actual parents, even if they aren't on disk.
pub(crate) fn parents(root: &Path, commit: &str) -> Result<String> {
    let bytes = run(git(root).args(["cat-file", "commit", commit]), || false)?;
    parent_ids(&bytes)
}

fn parent_ids(bytes: &[u8]) -> Result<String> {
    let mut ids = String::new();
    for line in bytes.split(|&b| b == b'\n').skip(1) {
        let Some(id) = line.strip_prefix(b"parent ") else {
            break;
        };
        if !ids.is_empty() {
            ids.push(' ');
        }
        ids.push_str(std::str::from_utf8(id)?);
    }
    Ok(ids)
}

pub fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn branch_ref(name: &str) -> bool {
    (name.starts_with("refs/heads/") || name.starts_with("refs/remotes/"))
        && !name.contains(['^', '~', ':'])
        && !name.contains("@{")
}

pub fn ref_label(name: &str) -> &str {
    match name {
        INDEX => return "Staged",
        PARENT => return "First parent",
        BRANCH => return "Branch point",
        "" => return "Working tree",
        _ => {}
    }
    for prefix in ["refs/heads/", "refs/remotes/", "refs/tags/"] {
        if let Some(short) = name.strip_prefix(prefix) {
            return short;
        }
    }
    if oid(name) {
        return &name[..9];
    }
    name
}

#[derive(Debug)]
pub struct Unresolved(pub String);

impl std::fmt::Display for Unresolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Can't resolve {:?} to a commit", self.0)
    }
}

pub fn resolve(root: &Path, rev: &str) -> Result<String> {
    if matches!(rev.split(['~', '^', '@']).next(), Some("" | "HEAD")) && home(root).is_some() {
        bail!(Unresolved(rev.to_owned()));
    }
    // A search such as :/fix takes everything after it as its text, and
    // finds only commits.
    let peel = if rev.starts_with(":/") {
        ""
    } else {
        "^{commit}"
    };
    line(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}{peel}"),
        ],
    )
    .map_err(|e| match e.is::<process::NotStarted>() {
        true => e,
        false => e.context(Unresolved(rev.to_owned())),
    })
}

// Read both from one Git process. A named branch at the same commit
// is still a different checkout.
fn head_ref(root: &Path) -> Option<(String, String)> {
    if home(root).is_some() {
        return None;
    }
    let raw = run(
        git(root).args(["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"]),
        || false,
    )
    .ok()?;
    let info = String::from_utf8_lossy(&raw);
    let (id, name) = info.trim_end_matches('\n').split_once('\n')?;
    oid(id).then(|| (id.to_owned(), name.to_owned()))
}

pub fn detached_head(root: &Path) -> Option<String> {
    let (id, name) = head_ref(root)?;
    (name == "HEAD").then_some(id)
}

pub const SYMLINK: u16 = 0o120000;
pub const GITLINK: u16 = 0o160000;

#[derive(Default, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Change {
    pub kind: char,
    pub old: Option<String>,
    pub modes: [u16; 2],
    pub similarity: Option<u8>,
    // Full IDs of the Git objects in diff order. A missing side or a
    // working file has no object. Keep both IDs in one allocation.
    pub blobs: Box<str>,
    pub conflict: Option<Conflict>,
    pub deferred: bool,
    // A repository that was never added to this one.
    pub nested: bool,
}

impl Change {
    /// Whether the file is what it was in another place.
    pub fn moved(&self) -> bool {
        self.similarity == Some(100) && self.modes[0] == self.modes[1]
    }

    /// The same change before it was committed. A file on disk has no object.
    pub fn uncommitted(&self) -> Self {
        let old = self.blobs.split(' ').next().filter(|_| self.kind != 'A');
        Self {
            blobs: old.unwrap_or_default().into(),
            ..self.clone()
        }
    }

    // What a submodule went through, as a comparison inside it. On disk that
    // includes its uncommitted edits. A new one has no earlier commit.
    pub fn submodule(&self, live: bool) -> Option<Compare> {
        if self.conflict.is_some() {
            return None;
        }
        let [old, new] = self.modes.map(|mode| mode == GITLINK);
        let ids = || self.blobs.split_ascii_whitespace();
        let base = ids().next().filter(|_| old);
        let target = ids().next_back().filter(|_| new && !live);
        (base.is_some() || target.is_some()).then(|| Compare {
            base: base.unwrap_or_default().into(),
            target: target.unwrap_or_default().into(),
        })
    }

    // Conflicts are index state. The diff against the chosen base may
    // independently be an addition, modification, deletion or even empty.
    pub fn status(&self) -> char {
        if self.conflict.is_some() {
            'U'
        } else {
            self.kind
        }
    }

    pub fn has_patch(&self, hunk: bool) -> bool {
        // A type change is two patches (delete and create). Taking a
        // hunk from just one of them can delete the file outright.
        self.kind != 'U'
            && !self.nested
            && !(hunk && (self.kind == 'T' || self.modes.contains(&GITLINK)))
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub plus: usize,
    pub minus: usize,
}
pub type Stats = HashMap<String, Counts>;

/// The older side of a comparison. A folder is read as it is on disk now and
/// belongs to no repository, so nothing about it can be asked of Git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Left {
    Revision(String),
    Folder(PathBuf),
}

impl Default for Left {
    fn default() -> Self {
        Self::Revision(String::new())
    }
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub remote: Option<Box<crate::remote::Fetched>>,
    pub root: PathBuf,
    pub left: Left,
    // None is the root as it is on disk now.
    pub right: Option<String>,
    pub head: Option<String>,
    pub branch: String,
    pub operation: String,
    pub automatic: Option<Automatic>,
    /// What this shows, if it is one commit compared with its parent.
    pub commit: Option<crate::history::Commit>,
    // These have an index version different from both HEAD and disk.
    pub partial: std::collections::BTreeSet<String>,
    pub changes: BTreeMap<String, Change>,
    pub files: Vec<String>,
    pub bulk: bool,
    // Only identical files were paired as renames.
    pub exact: bool,
    pub statuses: BTreeMap<char, usize>,
    pub deferred: usize,
}

impl Snapshot {
    /// Whether HEAD is a branch rather than a commit.
    pub fn attached(&self) -> bool {
        let detached = |id: &String| self.branch == worktree::detached(id);
        !self.head.as_ref().is_some_and(detached)
    }

    /// None if this side is read from disk.
    pub fn revision(&self, base: bool) -> Option<&str> {
        match &self.left {
            _ if !base => self.right.as_deref(),
            Left::Revision(rev) => Some(rev),
            Left::Folder(_) => None,
        }
    }

    /// The folder this side is read from. Only a side without a revision is.
    pub fn folder(&self, base: bool) -> Option<&Path> {
        match &self.left {
            _ if !base => self.right.is_none().then_some(self.root.as_path()),
            Left::Revision(_) => None,
            Left::Folder(folder) => Some(folder),
        }
    }

    /// Whether both sides are versions of one repository.
    pub fn in_git(&self) -> bool {
        matches!(self.left, Left::Revision(_))
    }

    pub fn path_on_side<'a>(&'a self, key: &'a str, base: bool) -> &'a str {
        if base && let Some(old) = self.changes.get(key).and_then(|c| c.old.as_deref()) {
            return old;
        }
        key
    }

    // Blame and --follow have to start from a committed name. An index
    // rename can be invisible in an unstaged diff, and an older base can
    // show a name that has already changed again by HEAD.
    pub fn history_path(
        &self,
        key: &str,
        base: bool,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<String>> {
        let rev = self.revision(base);
        let left = self.revision(true);
        let name = self.path_on_side(key, base || left == Some(INDEX));
        if rev.is_some_and(|r| r != INDEX) {
            return Ok(Some(name.into()));
        }
        let Some(head) = self.head.as_deref() else {
            return Ok(None);
        };
        if size(&self.root, Some(head), name).is_ok() {
            return Ok(Some(name.into()));
        }
        if left == Some(head)
            && let Some(old) = self.changes.get(key).and_then(|c| c.old.clone())
        {
            return Ok(Some(old));
        }
        let indexed = rev == Some(INDEX) || size(&self.root, Some(INDEX), name).is_ok();
        let mut cmd = diff(
            &self.root,
            head,
            indexed.then_some(INDEX),
            self.exact,
            &["--raw", "--diff-filter=R"],
        );
        let _index = if indexed {
            None
        } else {
            let (dir, _) = worktree_index(&self.root, &[&name.to_owned()], cancel)?;
            use_index(&mut cmd, &dir);
            Some(dir)
        };
        let mut renamed = raw(&run(&mut cmd, cancel)?, indexed)?;
        Ok(renamed.remove(name).and_then(|c| c.old))
    }

    // File lists and documents use the right-hand key, even for renames.
    pub fn path_key<'a>(&'a self, path: &'a str, base: bool) -> Option<&'a str> {
        let present = || {
            self.files
                .binary_search_by(|p| p.as_str().cmp(path))
                .is_ok()
        };
        if !base {
            return present().then_some(path);
        }
        let same = self
            .changes
            .get(path)
            .map_or_else(present, |c| c.kind != 'A' && c.old.is_none());
        same.then_some(path).or_else(|| {
            self.changes.iter().find_map(|(key, change)| {
                (change.old.as_deref() == Some(path)).then_some(key.as_str())
            })
        })
    }

    /// Whether the right-hand side has files in this folder.
    pub fn has_folder(&self, dir: &str) -> bool {
        let inside = format!("{dir}/");
        let start = self.files.partition_point(|p| *p < inside);
        (self.files.get(start)).is_some_and(|p| p.starts_with(&inside))
    }

    // Tracked files whose working copy isn't the version on the right. This
    // leaves out deliberate conversions, such as line endings.
    pub fn unlike_disk(&self, cancel: &dyn Fn() -> bool) -> Result<HashSet<String>> {
        let Some(right) = &self.right else {
            return Ok(HashSet::new());
        };
        let format = ["--name-only", "--no-renames", "--ignore-submodules=all"];
        let mut cmd = diff(&self.root, right, None, true, &format);
        let (index, _) = worktree_index(&self.root, &[], cancel)?;
        use_index(&mut cmd, &index);
        Ok(paths(run(&mut cmd, cancel)?)?.into_iter().collect())
    }

    pub fn indexed(&self) -> bool {
        [true, false]
            .map(|base| self.revision(base))
            .contains(&Some(INDEX))
    }
}

const COUNT_LIMIT: usize = 5000;

pub struct Index {
    pub snapshot: Arc<Snapshot>,
    temp: Option<Scratch>,
}
impl Index {
    pub fn committed(snapshot: Arc<Snapshot>) -> Self {
        debug_assert!(snapshot.right.as_deref().is_some_and(oid));
        snapshot.into()
    }
}

impl From<Arc<Snapshot>> for Index {
    fn from(snapshot: Arc<Snapshot>) -> Self {
        Self {
            snapshot,
            temp: None,
        }
    }
}

impl std::ops::Deref for Index {
    type Target = Snapshot;
    fn deref(&self) -> &Snapshot {
        &self.snapshot
    }
}

fn raw(data: &[u8], has_target: bool) -> Result<BTreeMap<String, Change>> {
    let mut out = BTreeMap::new();
    let names = git_paths(data)?;
    let mut parts = names.split_terminator('\0');
    while let Some(header) = parts.next() {
        let mut fields = header.trim_start_matches(':').splitn(3, ' ');
        let mut mode = || {
            u16::from_str_radix(fields.next().context("Missing file mode")?, 8)
                .context("Invalid file mode")
        };
        let modes = [mode()?, mode()?];
        let (ids, status) = fields
            .next()
            .and_then(|s| s.rsplit_once(' '))
            .context("Missing diff status")?;
        let (before, after) = ids.split_once(' ').context("Missing diff object")?;
        let kind = status.chars().next().context("Empty diff status")?;
        let mut path = parts.next().context("Missing diff path")?;
        let mut old = None;
        if matches!(kind, 'R' | 'C') {
            old = Some(path.to_owned());
            path = parts.next().context("Missing rename path")?;
        }
        let blobs = match (has_target, kind) {
            (false, 'A') => "",
            (true, 'A') => after,
            (false, _) | (_, 'D') => before,
            _ => ids,
        };
        out.insert(
            path.to_owned(),
            Change {
                kind,
                old,
                modes,
                blobs: blobs.into(),
                similarity: matches!(kind, 'R' | 'C')
                    .then(|| status[1..].parse().ok())
                    .flatten(),
                conflict: (kind == 'U').then_some(Conflict::Unresolved),
                deferred: false,
                nested: false,
            },
        );
    }
    Ok(out)
}

// All diff consumers, including patch export, must use the same pair.
fn diff_sides(c: &mut Command, left: &str, right: Option<&str>) {
    if left == INDEX || right == Some(INDEX) {
        c.arg("--ita-invisible-in-index");
    }
    if right == Some(INDEX) {
        c.args(["--cached", left]);
    } else if left != INDEX {
        c.arg(left).args(right);
    }
    c.arg("--");
}

fn diff(root: &Path, left: &str, right: Option<&str>, exact: bool, format: &[&str]) -> Command {
    let mut c = git(root);
    c.args([
        // Counting the lines of a huge file isn't worth the wait.
        "-c",
        "core.bigFileThreshold=4m",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
        if exact { "-M100%" } else { "-M" },
        "-l250",
        "--no-abbrev",
    ])
    .args(format);
    diff_sides(&mut c, left, right);
    c
}

fn nul<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend_from_slice(native(path).as_encoded_bytes());
        bytes.push(0);
    }
    bytes
}

// check-ignore rejects --literal-pathspecs. Prefix native names with ./.
pub fn ignored<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = std::borrow::Cow<'a, Path>>,
    cancel: impl Fn() -> bool,
) -> Result<HashSet<Vec<u8>>> {
    let mut names = Vec::new();
    for path in paths {
        names.extend_from_slice(b"./");
        names.extend_from_slice(path.as_os_str().as_encoded_bytes());
        names.push(0);
    }
    if names.is_empty() {
        return Ok(HashSet::new());
    }
    let mut command = git(root);
    command.args(["--no-literal-pathspecs", "check-ignore", "--stdin", "-z"]);
    Ok(found(feed(&mut command, names, cancel))?
        .unwrap_or_default()
        .split(|&b| b == 0)
        .filter_map(|s| s.strip_prefix(b"./").map(<[u8]>::to_vec))
        .collect())
}

fn generated(
    cancel: &dyn Fn() -> bool,
    root: &Path,
    right: Option<&str>,
    changes: &mut BTreeMap<String, Change>,
) -> Result<()> {
    let paths = nul(changes
        .iter()
        .filter(|(_, c)| !c.deferred)
        .map(|(p, _)| p.as_str()));
    if paths.is_empty() {
        return Ok(());
    }
    let mut c = git(root);
    c.arg("check-attr");
    if right == Some(INDEX) {
        c.arg("--cached");
    } else if let Some(hash) = right {
        c.arg(format!("--source={hash}"));
    }
    let data = feed(
        c.args(["--stdin", "-z", "linguist-generated", "generated"]),
        paths,
        cancel,
    )?;
    let names = git_paths(&data)?;
    let mut it = names.split_terminator('\0');
    while let (Some(name), Some(_), Some(value)) = (it.next(), it.next(), it.next()) {
        if matches!(value, "set" | "true" | "1")
            && let Some(ch) = changes.get_mut(name)
        {
            ch.deferred = true;
        }
    }
    Ok(())
}

// Git emits a tagged cached entry for each index stage and an R record
// for a missing working file. In particular a staged addition can disappear
// without producing *any* diff against the base.
fn paths(listing: Vec<u8>) -> Result<Vec<String>> {
    Ok(git_paths(&listing)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

/// The tracked and untracked files of a folder inside a worktree, in order.
/// An ignored file is missing and a nested repository is one entry.
pub fn listed(root: &Path, untracked: bool, cancel: impl Fn() -> bool) -> Result<Vec<String>> {
    let mut command = git(root);
    command.args(["ls-files", "-z", "--cached"]);
    if untracked {
        command.args(["--others", "--exclude-standard"]);
    }
    let mut files = paths(run(&mut command, cancel)?)?;
    files.sort();
    files.dedup();
    Ok(files)
}

pub(crate) fn git_dir(root: &Path, cancel: &dyn Fn() -> bool) -> Result<PathBuf> {
    let dir = root.join(".git");
    if dir.is_dir() {
        return Ok(dir);
    }
    let path = run(git(root).args(["rev-parse", "--git-dir"]), cancel)?;
    Ok(root.join(native(git_paths(&path)?.trim_end_matches('\n'))))
}

fn use_index(command: &mut Command, dir: &Scratch) {
    command.env("GIT_INDEX_FILE", dir.path().join("index"));
}

// Even with --no-optional-locks, git diff can refresh the index after
// a file was rewritten with identical contents. Disabling refresh reports
// spurious changes. Let raw, stats and patch reads refresh a private copy.
// Returns whether the new paths could be added to it.
fn worktree_index(
    root: &Path,
    new: &[&String],
    cancel: &dyn Fn() -> bool,
) -> Result<(Scratch, bool)> {
    let dir = Scratch::new()?;
    let git_dir = git_dir(root, cancel)?;
    let src = git_dir.join("index");
    let dst = dir.path().join("index");
    if src.try_exists()? {
        // Git rechecks same-size edits as new as the index. A fresh copy
        // timestamp makes those entries look safely older than the index.
        let mut original = fs::File::open(src)?;
        let mut copy = fs::File::create(&dst)?;
        std::io::copy(&mut original, &mut copy)?;
        copy.set_modified(original.metadata()?.modified()?)?;
    }
    // Intent-to-add includes new paths in rename detection without
    // staging their contents.
    if new.is_empty() {
        return Ok((dir, true));
    }
    // Git saves an empty object along with them. Keep it out of the
    // repository, which may also be read-only.
    let shared = fs::read_to_string(git_dir.join("commondir")).unwrap_or_default();
    let objects = dir.path().join("objects");
    fs::create_dir_all(objects.join("info"))?;
    fs::write(
        objects.join("info/alternates"),
        git_dir
            .join(shared.trim_end())
            .join("objects")
            .as_os_str()
            .as_encoded_bytes(),
    )?;
    let mut add = git(root);
    use_index(&mut add, &dir);
    add.env("GIT_OBJECT_DIRECTORY", objects);
    add.args([
        "-c",
        "core.splitIndex=false",
        "add",
        "-N",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ]);
    let added = insist(cancel, || {
        let there = |p: &&str| root.join(native(p)).symlink_metadata().is_ok();
        let paths = nul(new.iter().map(|p| p.as_str()).filter(there));
        feed(&mut add, paths, cancel)
    });
    Ok((dir, added.is_ok()))
}

// Git gives up on every file if one goes away while it is looking.
fn insist<T>(cancel: &dyn Fn() -> bool, mut read: impl FnMut() -> Result<T>) -> Result<T> {
    let mut result = read();
    for _ in 0..3 {
        if result.is_ok() || cancel() {
            break;
        }
        result = read();
    }
    result
}

// Git gives up on every file of a batch when it cannot open one of them.
fn readable(root: &Path, path: &str) -> Option<u64> {
    let path = root.join(native(path));
    let info = fs::symlink_metadata(&path).ok()?;
    (!info.is_file() || fs::File::open(path).is_ok()).then_some(info.len())
}

struct Diff {
    changes: BTreeMap<String, Change>,
    exact: bool,
    bulk: bool,
    temp: Option<Scratch>,
}

// The comparison and the worktree picker both count what this returns.
fn changes(
    root: &Path,
    left: &str,
    right: Option<&str>,
    state: &worktree::Status,
    cancel: &dyn Fn() -> bool,
) -> Result<Diff> {
    let mut temp = None;
    let mut unlisted: Vec<&String> = vec![];
    let mut bulk = false;
    if right.is_none() {
        let (new, unreadable): (Vec<_>, Vec<_>) = if state.new.len() > 4096 {
            bulk = true;
            (vec![], state.new.iter().collect())
        } else {
            state.new.iter().partition(|p| readable(root, p).is_some())
        };
        let (dir, listed) = worktree_index(root, &new, cancel)?;
        unlisted = unreadable;
        if !listed {
            bulk = true;
            unlisted.extend(new);
        }
        temp = Some(dir);
    }
    let list = |exact| {
        let mut cmd = diff(root, left, right, exact, &["--raw"]);
        if let Some(dir) = &temp {
            use_index(&mut cmd, dir);
        }
        raw(&run(&mut cmd, cancel)?, right.is_some())
    };
    // Similar files are found by reading them. A partial clone may lack
    // old contents, but it always has their IDs.
    let (mut changes, exact) = match list(false) {
        Ok(changes) => (changes, false),
        Err(e) if cancel() => return Err(e),
        Err(_) => (list(true)?, true),
    };
    for path in unlisted {
        changes
            .entry(path.clone())
            .and_modify(|ch| ch.kind = 'M')
            .or_insert(Change {
                kind: 'A',
                ..Default::default()
            });
    }
    for path in &state.nested {
        changes.entry(path.clone()).or_insert(Change {
            kind: 'A',
            modes: [0, GITLINK],
            nested: true,
            ..Default::default()
        });
    }
    for (path, reason) in &state.unmerged {
        let ch = changes.entry(path.clone()).or_insert_with(|| Change {
            kind: 'U',
            ..Default::default()
        });
        ch.conflict = Some(*reason);
        if left == INDEX {
            ch.kind = 'U';
        }
    }
    Ok(Diff {
        changes,
        exact,
        bulk,
        temp,
    })
}

pub fn index(root: &Path, compare: &Compare) -> Result<Index> {
    scan(root, compare, &|| false)
}

pub fn scan(root: &Path, compare: &Compare, cancel: &(dyn Fn() -> bool + Sync)) -> Result<Index> {
    ensure!(
        !gone(root) || outlives(root, compare),
        "Not a Git worktree · {}",
        root.display()
    );
    remember_home(root);
    // Git status provides both layers, missing files and untracked paths
    // in a single traversal. Read the tracked names straight from the index.
    std::thread::scope(|scope| {
        let tracked = compare.live().then(|| {
            scope.spawn(|| {
                let listing = run(git(root).args(["ls-files", "-z", "-t", "--cached"]), cancel)?;
                // A sparse checkout keeps index entries for the files it
                // leaves out. Git tags them S.
                let present = |path| root.join(native(path)).symlink_metadata().is_ok();
                anyhow::Ok(
                    git_paths(&listing)?
                        .split_terminator('\0')
                        .filter_map(|row| row.split_once(' '))
                        .filter(|&(tag, path)| tag != "S" || present(path))
                        .map(|(_, path)| path.to_owned())
                        .collect::<Vec<_>>(),
                )
            })
        });
        let state = compare
            .live()
            .then(|| scope.spawn(|| worktree::status(root, cancel)));
        let operation = if compare.live() || compare.target == INDEX {
            Operation::read(root, cancel)
        } else {
            Operation::default()
        };
        let (head, branch) = if compare.shared() && !compare.automatic() {
            Default::default()
        } else {
            // A new repository has a branch name but no commit yet.
            let (id, name) = head_ref(root).unzip();
            let name = operation
                .rebasing
                .clone()
                .or(name)
                .or_else(|| line(root, &["symbolic-ref", "-q", "HEAD"]).ok())
                .filter(|n| n != "HEAD");
            let label = match (&name, &id) {
                (Some(name), _) => ref_label(name).to_owned(),
                (None, Some(id)) => worktree::detached(id),
                (None, None) => String::new(),
            };
            (id, label)
        };
        let (automatic, left, right) = if compare.automatic() {
            // Resolve the branch once. The fork, diff and list of files all
            // refer to this commit even if the ref moves during the scan.
            let right = (!compare.live())
                .then(|| resolve(root, &compare.target))
                .transpose()?;
            let (base, id) = Mainline::read(root, cancel).resolve(
                root,
                &operation,
                right.as_deref().map(|id| (compare.target.as_str(), id)),
                cancel,
            );
            // With no usable fork, show the selected branch as a snapshot.
            // A live worktree falls back to Uncommitted changes instead.
            let left = match id.or_else(|| right.clone()).or_else(|| head.clone()) {
                Some(id) => id,
                None => {
                    base.view
                        .endpoints(root, false, None, &operation, cancel)?
                        .0
                }
            };
            (Some(base), left, right)
        } else {
            let (left, right) =
                compare.endpoints(root, false, head.as_deref(), &operation, cancel)?;
            (None, left, right)
        };
        let state = state
            .map(|s| s.join().unwrap())
            .transpose()?
            .unwrap_or_default();
        let mut files = if right.as_deref() == Some(INDEX) {
            // Stage zero, excluding intent-to-add placeholders and unresolved
            // paths. ls-files lists both even though neither has staged content.
            paths(run(
                git(root).args([
                    "diff",
                    "--cached",
                    "--ita-invisible-in-index",
                    "--no-renames",
                    "--diff-filter=A",
                    "--name-only",
                    "-z",
                    &empty_tree(root)?,
                    "--",
                ]),
                cancel,
            )?)?
        } else if let Some(r) = &right {
            paths(run(
                git(root).args(["ls-tree", "-r", "--name-only", "-z", r]),
                cancel,
            )?)?
        } else {
            [state.new.as_slice(), &state.nested].concat()
        };
        let Diff {
            mut changes,
            exact,
            bulk,
            temp,
        } = changes(root, &left, right.as_deref(), &state, cancel)?;
        if let Some(tracked) = tracked {
            files.extend(tracked.join().unwrap()?);
            if !state.missing.is_empty() {
                files.retain(|p| !state.missing.contains(p));
            }
        }
        let commit = right
            .as_deref()
            .filter(|_| compare.base == PARENT)
            .map(|id| crate::history::Commit::read(root, id, cancel))
            .transpose()?;
        ensure!(!cancel(), "Cancelled");
        // The untracked paths and index entries are each already sorted.
        files.sort();
        files.dedup();
        // A whole generated extension can account for almost the entire
        // comparison. Don't pipe those paths through check-attr at all.
        if changes.len() > COUNT_LIMIT {
            let mut freq = HashMap::new();
            for p in changes.keys() {
                *freq
                    .entry(Path::new(p).extension().unwrap_or_default())
                    .or_insert(0usize) += 1;
            }
            let common: HashSet<_> = freq
                .into_iter()
                .filter(|(_, n)| *n > 1000)
                .map(|(ext, _)| ext.to_owned())
                .collect();
            for (p, c) in &mut changes {
                c.deferred = common.contains(Path::new(p).extension().unwrap_or_default());
            }
        }
        generated(cancel, root, right.as_deref(), &mut changes)?;
        let mut statuses = BTreeMap::new();
        let mut deferred = 0;
        for change in changes.values() {
            *statuses.entry(change.status()).or_default() += 1;
            deferred += usize::from(change.deferred);
        }
        Ok(Index {
            snapshot: Arc::new(Snapshot {
                remote: None,
                root: root.into(),
                left: Left::Revision(left),
                right,
                head,
                branch,
                operation: operation.label,
                automatic,
                commit,
                partial: state.partial,
                changes,
                files,
                bulk,
                exact,
                statuses,
                deferred,
            }),
            temp,
        })
    })
}

fn batch_header(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut header = Vec::new();
    reader.read_until(0, &mut header)?;
    ensure!(header.pop() == Some(0), "Git batch reader stopped");
    Ok(header)
}

fn batch_bytes(reader: &mut impl Read, size: u64) -> Result<Vec<u8>> {
    let mut bytes = vec![0; size as usize + 1];
    reader.read_exact(&mut bytes)?;
    ensure!(bytes.pop() == Some(0), "Missing Git object terminator");
    Ok(bytes)
}

// One child per comparison. Ask for metadata first so a very large blob
// can be skipped without reading its contents or desynchronizing the pipe.
pub struct Objects {
    process: Child,
    output: BufReader<ChildStdout>,
}
impl Objects {
    pub fn new(root: &Path) -> Result<Self> {
        let mut process = process::spawn(
            git(root)
                .args(["cat-file", "-Z", "--batch-command"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )?;
        let output = BufReader::new(process.stdout.take().unwrap());
        Ok(Self { process, output })
    }
    fn header(&mut self, command: &str, object: &str) -> Result<Vec<u8>> {
        let stdin = self.process.stdin.as_mut().unwrap();
        write!(stdin, "{command} ")?;
        stdin.write_all(native(object).as_encoded_bytes())?;
        stdin.write_all(&[0])?;
        batch_header(&mut self.output)
    }
    pub fn read(&mut self, rev: &str, path: &str, max: u64) -> Result<Option<Vec<u8>>> {
        self.object(&format!("{rev}:{path}"), "blob", max)
    }
    pub fn has_parents(&mut self, commit: &str) -> Result<bool> {
        let Some(bytes) = self.object(commit, "commit", 1 << 20)? else {
            return Ok(false);
        };
        for parent in parent_ids(&bytes)?.split_ascii_whitespace() {
            let info = self.header("info", parent)?;
            if info.split(|&c| c == b' ').nth(1) != Some(b"commit") {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn object(&mut self, object: &str, kind: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let header = self.header("info", object)?;
        let mut info = std::str::from_utf8(&header)?.split(' ');
        let oid = info.next().context("Missing object id")?;
        if info.next() != Some(kind) {
            return Ok(None);
        }
        let size: u64 = info.next().context("Missing size")?.parse()?;
        if size > max {
            return Ok(None);
        }
        ensure!(
            self.header("contents", oid)? == header,
            "Git object changed"
        );
        batch_bytes(&mut self.output, size).map(Some)
    }
}
impl Drop for Objects {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

// The mode and object ID of one path, on several lines if it is unmerged.
fn record(root: &Path, rev: Option<&str>, path: &str) -> Result<String> {
    let format = "--format=%(objectmode) %(objectname)";
    let mut cmd = git(root);
    if let Some(rev) = rev.filter(|r| *r != INDEX) {
        cmd.args(["ls-tree", format, rev, "--"]);
    } else {
        cmd.args(["ls-files", format, "--"]);
    }
    output_line(cmd.arg(native(path)))
}

/// Where a symbolic link leads in this revision.
pub fn link(root: &Path, rev: &str, path: &str) -> Option<String> {
    let record = record(root, Some(rev), path).ok()?;
    let id = record.strip_prefix("120000 ")?;
    let text = run(git(root).args(["cat-file", "blob", id]), || false).ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

// A gitlink is a commit ID, not a blob in the parent repository. Ask
// the parent for the recorded pointer even if the submodule is absent.
// A nested repository without a commit has no pointer yet.
pub fn gitlink(root: &Path, rev: Option<&str>, path: &str) -> Result<Option<String>> {
    let nested = rev.is_none() && nested(root, path);
    let record = record(root, rev, path)?;
    let path = native(path);
    // Git has no record of a repository that was never added. An unmerged
    // index lists up to three objects. None of those stages reliably
    // identifies the submodule checkout on disk.
    if nested && (record.is_empty() || record.contains('\n')) {
        let dir = root.join(&path);
        return match resolve(&dir, "HEAD") {
            Err(_) if line(&dir, &["symbolic-ref", "-q", "HEAD"]).is_ok() => Ok(None),
            id => id.map(Some),
        };
    }
    let id = record
        .strip_prefix("160000 ")
        .context("Not a Git submodule")?;
    ensure!(
        !id.contains('\n'),
        "No checked-out submodule for this conflict"
    );
    if rev.is_none() {
        let patch = output_line(
            git(root)
                .args([
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--submodule=short",
                    "--ignore-submodules=none",
                    "--",
                ])
                .arg(path),
        )?;
        if let Some(new) = patch
            .lines()
            .find_map(|l| l.strip_prefix("+Subproject commit "))
        {
            return Ok(Some(new.into()));
        }
    }
    Ok(Some(id.into()))
}

pub enum Blob {
    Bytes(Vec<u8>),
    Large(LargeBlob),
}

pub struct LargeBlob {
    id: String,
    pub size: u64,
}

impl LargeBlob {
    // Defer opening the stream so bounded readers can reject a large
    // object without spawning a second process.
    pub fn open(self, root: &Path) -> Result<BlobReader> {
        let mut command = git(root);
        command.args(["cat-file", "blob", &self.id]);
        process::spawn(command.stdout(Stdio::piped())).map(BlobReader)
    }
}

pub struct BlobReader(Child);
impl Read for BlobReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.0.stdout.as_mut().unwrap().read(buf)?;
        if n == 0 && !self.0.wait()?.success() {
            return Err(std::io::Error::other("Git failed to read blob"));
        }
        Ok(n)
    }
}
impl Drop for BlobReader {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Git reports a path that never existed and contents that a partial clone
// left on the server the same way. Only the first has no ID.
fn absent(root: &Path, rev: &str, path: &str) -> anyhow::Error {
    let name = native(&format!("{rev}:{path}")).into_owned();
    let id = output_line(git(root).args(["rev-parse", "--verify", "-q"]).arg(name));
    let Some(id) = id.ok().filter(|id| oid(id)) else {
        return anyhow!("File not found in Git");
    };
    let promisor = line(
        root,
        &[
            "config",
            "--name-only",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ],
    );
    match promisor.ok().as_deref().and_then(|name| {
        let name = name.lines().next()?;
        name.strip_prefix("remote.")?.strip_suffix(".promisor")
    }) {
        Some(remote) => anyhow!(
            "This partial clone hasn't downloaded these contents. To get them, run\ngit fetch {remote} {id}"
        ),
        None => anyhow!("These contents are missing from the clone · {id}"),
    }
}

// One lookup provides both the size and contents. In particular, re-staging
// a path cannot pair one blob's size with another blob's contents. Large
// inputs continue through the pager by immutable object ID.
pub fn blob(
    root: &Path,
    rev: &str,
    path: &str,
    limit: u64,
    cancel: impl Fn() -> bool,
) -> Result<Blob> {
    let request = nul(std::iter::once(format!("{rev}:{path}").as_str()));
    let mut command = git(root);
    command.args(["cat-file", "-Z", "--batch"]);
    let blob = stream(&mut command, Some(request), cancel, |out| {
        let mut reader = BufReader::new(out);
        if reader.fill_buf()?.is_empty() {
            return Ok((None, false));
        }
        let header = batch_header(&mut reader)?;
        let (id, size) = std::str::from_utf8(&header)?
            .split_once(" blob ")
            .filter(|(id, _)| oid(id))
            .ok_or_else(|| absent(root, rev, path))?;
        let size: u64 = size.parse()?;
        if size > limit {
            let id = id.into();
            return Ok((Some(Blob::Large(LargeBlob { id, size })), true));
        }
        let bytes = batch_bytes(&mut reader, size)?;
        Ok((Some(Blob::Bytes(bytes)), false))
    })?;
    blob.context("Git returned no contents")
}

fn cat_file(root: &Path, mode: &str, rev: &str, path: &str) -> Command {
    let mut cmd = git(root);
    cmd.args(["cat-file", mode])
        .arg(native(&format!("{rev}:{path}")));
    cmd
}

fn size(root: &Path, rev: Option<&str>, path: &str) -> Result<u64> {
    if let Some(hash) = rev {
        Ok(output_line(&mut cat_file(root, "-s", hash, path))?.parse()?)
    } else {
        Ok(fs::symlink_metadata(root.join(native(path)))?.len())
    }
}

pub fn contents(root: &Path, rev: Option<&str>, path: &str) -> Result<Vec<u8>> {
    if let Some(hash) = rev {
        return run(&mut cat_file(root, "blob", hash, path), || false);
    }
    let file = root.join(native(path));
    let meta = fs::symlink_metadata(&file)?;
    if meta.is_symlink() {
        return Ok(fs::read_link(file)?.as_os_str().as_encoded_bytes().to_vec());
    }
    if !meta.is_file() {
        bail!("Not a regular file (directory or submodule)")
    }
    Ok(fs::read(file)?)
}

// Do not ask Git to decompress giant blobs just to fill in the sidebar.
fn bounded<'a>(
    s: &Index,
    paths: &[&'a str],
    left: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<HashSet<&'a str>> {
    let mut keep = HashSet::new();
    let rev = s.revision(left);
    let mut names = vec![];
    let mut queries = vec![];
    for &p in paths {
        ensure!(!cancel(), "Cancelled");
        let change = &s.changes[p];
        if (left && change.kind == 'A') || (!left && change.kind == 'D') {
            keep.insert(p);
            continue;
        }
        if let Some(rev) = rev {
            names.push(p);
            // Use the raw diff's object ID directly. Resolving each
            // rev:path separately walks the same Git trees thousands of times.
            let mut ids = change.blobs.split_ascii_whitespace();
            if let Some(id) = if left { ids.next() } else { ids.next_back() } {
                queries.extend_from_slice(id.as_bytes());
            } else {
                let path = if left {
                    change.old.as_deref().unwrap_or(p)
                } else {
                    p
                };
                write!(queries, "{rev}:")?;
                queries.extend_from_slice(native(path).as_encoded_bytes());
            }
            queries.push(0);
        } else if readable(&s.root, p).is_some_and(|n| n <= 4 * 1024 * 1024) {
            keep.insert(p);
        }
    }
    if !names.is_empty() {
        let data = feed(
            git(&s.root).args(["cat-file", "-Z", "--buffer", "--batch-check=%(objectsize)"]),
            queries,
            cancel,
        )?;
        for (p, n) in names.into_iter().zip(fields(&data)) {
            if n.parse::<u64>().is_ok_and(|n| n <= 4 * 1024 * 1024) {
                keep.insert(p);
            }
        }
    }
    Ok(keep)
}

pub fn stats(s: &Index) -> Result<Stats> {
    scan_stats(s, &|| false)
}

pub fn scan_stats(s: &Index, cancel: &dyn Fn() -> bool) -> Result<Stats> {
    let mut paths: Vec<_> = s
        .changes
        .iter()
        .filter(|(_, ch)| !ch.deferred && ch.kind != 'U' && !ch.modes.contains(&GITLINK))
        .map(|(p, _)| p.as_str())
        .collect();
    if paths.len() > COUNT_LIMIT {
        return Ok(Stats::new());
    }
    for left in [false, true] {
        let keep = bounded(s, &paths, left, cancel)?;
        paths.retain(|p| keep.contains(*p));
    }
    let mut stats = Stats::new();
    // Passing hundreds of pathspecs makes Git test each index entry
    // against each path. Omit them when every change passed the limits.
    // For a small working diff, named paths avoid a second full stat walk.
    let all = paths.len() == s.changes.len() && (s.right.is_some() || paths.len() >= 128);
    let mut remaining = paths.as_slice();
    while !remaining.is_empty() {
        let mut c = diff(
            &s.root,
            s.revision(true).context("Not a Git comparison")?,
            s.right.as_deref(),
            s.exact,
            &["--numstat"],
        );
        if let Some(dir) = &s.temp {
            use_index(&mut c, dir);
        }
        let count = if all {
            remaining.len()
        } else {
            // Bound Windows command lines as well as the number of paths.
            let mut bytes = 0;
            let mut count = 0;
            for &p in remaining.iter().take(512) {
                let old = &s.changes[p].old;
                bytes += p.len() + old.as_ref().map_or(0, String::len) + 6;
                if count > 0 && bytes > 24000 {
                    break;
                }
                c.arg(native(p)).args(old.as_deref().map(native));
                count += 1;
            }
            count
        };
        let (chunk, rest) = remaining.split_at(count);
        remaining = rest;
        let out = if s.right.is_none() {
            insist(cancel, || run(&mut c, cancel))
        } else {
            run(&mut c, cancel)
        };
        for (path, counts) in numstat(&out?)? {
            // The checkout might have gained new changes since the scan.
            if let Some(counts) = counts
                && paths.binary_search(&path.as_str()).is_ok()
            {
                stats.insert(path, counts);
            }
        }
        // Bulk imports and files Git didn't count still need line counts.
        if s.right.is_none() {
            for &p in chunk {
                ensure!(!cancel(), "Cancelled");
                if !stats.contains_key(p)
                    && s.changes[p].kind == 'A'
                    && let Ok(data) = contents(&s.root, None, p)
                    && !data.contains(&0)
                {
                    let plus = data.iter().filter(|&&b| b == b'\n').count()
                        + usize::from(!data.is_empty() && !data.ends_with(b"\n"));
                    stats.insert(p.into(), Counts { plus, minus: 0 });
                }
            }
        }
    }
    Ok(stats)
}

// Binary files have no counts.
fn numstat(data: &[u8]) -> Result<Vec<(String, Option<Counts>)>> {
    let names = git_paths(data)?;
    let mut it = names.split_terminator('\0');
    let mut out = vec![];
    while let Some(record) = it.next() {
        let mut fields = record.splitn(3, '\t');
        let plus = fields.next().unwrap().parse().ok();
        let minus = fields.next().context("Malformed numstat")?.parse().ok();
        let mut path = fields.next().context("Malformed numstat path")?;
        if path.is_empty() {
            it.next();
            path = it.next().context("Missing rename target")?;
        }
        let counts = plus.zip(minus).map(|(plus, minus)| Counts { plus, minus });
        out.push((path.to_owned(), counts));
    }
    Ok(out)
}

/// What changed between two commits, without the rest of a scan.
pub fn touched(
    root: &Path,
    left: &str,
    right: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<(String, Option<Counts>)>> {
    let mut c = diff(root, left, Some(right), false, &["--numstat"]);
    numstat(&run(&mut c, cancel)?)
}
