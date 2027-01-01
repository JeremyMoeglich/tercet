//! Running Git in a worktree or, once that is gone, in its repository.

mod compare;
pub use compare::*;
mod diff;
use diff::*;
mod foreign;
pub use foreign::trust;
mod grep;
pub use grep::Grep;
mod kept;
pub use kept::Kept;
mod objects;
pub use objects::*;
pub mod patch;
mod scan;
pub use scan::*;
mod snapshot;
pub use snapshot::*;
mod worktree;
pub use worktree::*;

use crate::files::{git_paths, native};
use crate::process;
use anyhow::{Result, anyhow};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{ChildStdout, Command, ExitStatus},
    sync::Mutex,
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
    // A hosted review is read from a bare repository, which has no `.git`.
    let bare = || root.join("HEAD").is_file() && root.join("objects").is_dir();
    matches!(root.join(".git").try_exists(), Ok(false)) && !bare()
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
    let mut c = bare(root);
    foreign::ignore(&mut c, root);
    c.args([
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "diff.autoRefreshIndex=true",
    ]);
    c
}

// Git in this repository, with all that is configured for it.
fn bare(root: &Path) -> Command {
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
