pub mod patch;

use crate::files::{git_paths, native};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, ExitStatus, Output, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

pub fn git(root: &Path) -> Command {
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
    c.current_dir(root)
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    c
}

pub fn run(c: &mut Command, stdin: Option<Vec<u8>>) -> Result<Vec<u8>> {
    c.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let writer = stdin.map(|data| {
        let mut input = child.stdin.take().unwrap();
        std::thread::spawn(move || input.write_all(&data))
    });
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    checked(out)
}

fn check_status(status: ExitStatus, stderr: &[u8]) -> Result<()> {
    if !status.success() {
        let message = String::from_utf8_lossy(stderr);
        let message = message.trim();
        ensure!(!message.is_empty(), "Git failed ({status})");
        bail!("{message}");
    }
    Ok(())
}

fn checked(out: Output) -> Result<Vec<u8>> {
    check_status(out.status, &out.stderr)?;
    Ok(out.stdout)
}

// These are local Git records, not a size-limited server response.
fn scan_output(
    cancel: &dyn Fn() -> bool,
    command: &mut Command,
    stdin: Option<Vec<u8>>,
) -> Result<Vec<u8>> {
    checked(capture(command, stdin, u64::MAX, cancel)?)
}

// A result limit or hunk boundary can stop the reader before Git exits.
// Only grep treats a silent exit with status 1 as an empty result.
pub fn stream<T: Send>(
    command: &mut Command,
    cancel: impl Fn() -> bool,
    allow_no_match: bool,
    read: impl FnOnce(ChildStdout) -> Result<(T, bool)> + Send,
) -> Result<T> {
    let (value, stopped, status, stderr) = pipe(command, None, cancel, read)?;
    if !(stopped || (allow_no_match && status.code() == Some(1) && stderr.is_empty())) {
        check_status(status, &stderr)?;
    }
    Ok(value)
}

// Preserve the input pipe for git blame --contents=-.
pub fn read(command: &mut Command, limit: u64, cancel: impl Fn() -> bool) -> Result<Vec<u8>> {
    checked(collect(command, None, limit, cancel)?)
}

/// Also interrupt provider CLIs and credential helpers, including while
/// waiting for the first byte. Keep their diagnostics private to the caller.
pub fn capture(
    command: &mut Command,
    input: Option<Vec<u8>>,
    limit: u64,
    cancel: impl Fn() -> bool,
) -> Result<Output> {
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    collect(command, input, limit, cancel)
}

fn collect(
    command: &mut Command,
    input: Option<Vec<u8>>,
    limit: u64,
    cancel: impl Fn() -> bool,
) -> Result<Output> {
    let (stdout, _, status, stderr) = pipe(command, input, cancel, |out| {
        let mut bytes = vec![];
        out.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= limit, "Response too large");
        Ok((bytes, false))
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn pipe<T: Send>(
    command: &mut Command,
    input: Option<Vec<u8>>,
    cancel: impl Fn() -> bool,
    read: impl FnOnce(ChildStdout) -> Result<(T, bool)> + Send,
) -> Result<(T, bool, ExitStatus, Vec<u8>)> {
    ensure!(!cancel(), "Cancelled");
    // Git's HTTPS transport and pack helpers inherit its pipes. Cancel
    // them with the parent so readers can finish even during a stalled fetch.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    std::thread::scope(|scope| {
        // EOF on stdout doesn't mean the command or its helpers have exited.
        // Keep cancellation active until all pipes close and the child exits.
        let (tx, rx) = mpsc::channel();
        if let Some(data) = input {
            let writing = tx.clone();
            let mut stdin = child.stdin.take().unwrap();
            scope.spawn(move || {
                let _ = stdin.write_all(&data);
                drop(writing);
            });
        }
        let draining = tx.clone();
        let error = scope.spawn(move || {
            let mut buf = vec![];
            let _ = err.by_ref().take(4096).read_to_end(&mut buf);
            let _ = std::io::copy(&mut err, &mut std::io::sink());
            drop(draining);
            buf
        });
        scope.spawn(move || {
            let _ = tx.send(read(out));
        });
        let mut complete = None;
        let mut delay = Duration::from_micros(25);
        let result = loop {
            if cancel() {
                break Err(anyhow::anyhow!("Cancelled"));
            }
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(Ok((value, false))) => complete = Some(value),
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if child.try_wait()?.is_some() {
                        break complete
                            .map(|value| (value, false))
                            .context("Command reader stopped");
                    }
                    // Rarely, a command closes all its descriptors early.
                    std::thread::sleep(delay);
                    delay = (delay * 4).min(Duration::from_millis(40));
                }
                Err(_) => {}
            }
        };
        if !matches!(result, Ok((_, false))) {
            #[cfg(unix)]
            {
                use rustix::process::{Pid, Signal, kill_process_group};
                let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
            }
            #[cfg(not(unix))]
            let _ = child.kill();
        }
        let status = child.wait()?;
        let (value, stopped) = result?;
        Ok((value, stopped, status, error.join().unwrap_or_default()))
    })
}

pub fn empty_tree(root: &Path) -> Result<String> {
    let out = run(
        git(root).args(["hash-object", "-t", "tree", "--stdin"]),
        Some(vec![]),
    )?;
    Ok(String::from_utf8(out)?.trim().to_owned())
}

pub fn line(root: &Path, args: &[&str]) -> Result<String> {
    output_line(git(root).args(args))
}

fn output_line(cmd: &mut Command) -> Result<String> {
    Ok(String::from_utf8(run(cmd, None)?)?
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

// Query the three candidates together. Prefer the local branch and fall
// back to the remote-tracking default without contacting the server.
pub fn default_branch(root: &Path, cancel: &dyn Fn() -> bool) -> Option<&'static str> {
    let names = [
        "refs/heads/main",
        "refs/heads/master",
        "refs/remotes/origin/HEAD",
    ];
    let refs = scan_output(
        cancel,
        git(root)
            .args(["for-each-ref", "--format=%(refname)"])
            .args(names),
        None,
    )
    .ok()?;
    names
        .into_iter()
        .find(|name| refs.split(|b| *b == b'\n').any(|r| r == name.as_bytes()))
}

// A worktree may have an unborn or unrelated branch, or a shallow
// boundary. Only offer Branch changes when there is a fork to compare.
fn shared(root: &Path, base: &str, cancel: &dyn Fn() -> bool) -> bool {
    scan_output(cancel, git(root).args(["merge-base", base, "HEAD"]), None).is_ok()
}

pub fn working_base(root: &Path, cancel: &dyn Fn() -> bool) -> Option<&'static str> {
    default_branch(root, cancel).filter(|base| shared(root, base, cancel))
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
    pub fn default_for(root: &Path) -> Self {
        Self::since(working_base(root, &|| false).unwrap_or("HEAD"))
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
            ("HEAD", INDEX) => "Staged changes".into(),
            (INDEX, "") => "Unstaged changes".into(),
            ("HEAD", "") => "Uncommitted changes".into(),
            ("", target) if target.starts_with("refs/remotes/") => {
                format!("Last fetched · {}", ref_label(target))
            }
            ("", target) if target.starts_with("refs/heads/") => {
                format!("Local · {}", ref_label(target))
            }
            ("", target) => format!("Snapshot · {}", ref_label(target)),
            (PARENT, target) => format!("Commit {}", ref_label(target)),
            (base, "") if branch_ref(base) => format!("Branch changes since {}", ref_label(base)),
            (base, target) if branch_ref(base) => {
                format!("{} branch point → {}", ref_label(base), ref_label(target))
            }
            (base, target) => format!("After {} → {}", ref_label(base), ref_label(target)),
        }
    }

    pub fn live(&self) -> bool {
        self.target.is_empty()
    }

    // Conservatively keep HEAD, the index, revision expressions and
    // checkout-specific refs with the worktree that can resolve them.
    pub fn shared(&self) -> bool {
        let shared = |r: &str| oid(r) || branch_ref(r) || r.starts_with("refs/tags/");
        shared(&self.target) && (self.snapshot_only() || self.base == PARENT || shared(&self.base))
    }

    // Keep a branch distinct from a commit at its tip, including when a
    // tag has the same short name. HEAD and revision expressions stay exact.
    pub fn qualify(&mut self, root: &Path) {
        for rev in [&mut self.base, &mut self.target] {
            if matches!(rev.as_str(), "" | "HEAD" | INDEX | PARENT)
                || rev.starts_with("refs/")
                || oid(rev)
            {
                continue;
            }
            if let Ok(name) = line(
                root,
                &[
                    "rev-parse",
                    "--symbolic-full-name",
                    "--verify",
                    "--end-of-options",
                    rev,
                ],
            ) && (branch_ref(&name) || name.starts_with("refs/tags/"))
            {
                *rev = name;
            }
        }
    }

    // Validate a prospective picker change before replacing the current review.
    // CLI snapshot comparisons may intentionally be reversed or identical.
    pub fn check(&self, root: &Path) -> Result<()> {
        self.endpoints(root, true, &|| false).map(|_| ())
    }

    fn endpoints(
        &self,
        root: &Path,
        check: bool,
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
        let left = resolve(root, &self.base);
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
            let base = scan_output(cancel, git(root).args(["merge-base", &left, target]), None)
                .context("No shared history with this branch")?;
            left = String::from_utf8(base)?.trim_end().to_owned();
        } else if check {
            ensure!(
                git(root)
                    .args(["merge-base", "--is-ancestor", &left, target])
                    .output()?
                    .status
                    .success(),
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

// A shallow boundary looks like a root to rev-list and log. The object
// header still records its actual parents, even if they aren't on disk.
pub fn parents(root: &Path, commit: &str) -> Result<String> {
    let bytes = run(git(root).args(["cat-file", "commit", commit]), None)?;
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
    line(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .with_context(|| Unresolved(rev.to_owned()))
}

// A named branch at the same commit is still a different checkout.
pub fn detached_head(root: &Path) -> Option<String> {
    let info = line(root, &["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"]).ok()?;
    info.strip_suffix("\nHEAD")
        .filter(|s| oid(s))
        .map(str::to_owned)
}

#[derive(Debug, Clone)]
pub struct Worktree {
    pub root: PathBuf,
    pub head: String,
    pub attached: bool,
    pub locked: bool,
    pub branch: String,
    pub summary: String,
}

pub fn worktrees(root: &Path, cancel: &dyn Fn() -> bool) -> Result<Vec<Worktree>> {
    let raw = scan_output(
        cancel,
        git(root).args(["worktree", "list", "--porcelain", "-z"]),
        None,
    )?;
    let mut result = Vec::<Worktree>::new();
    for field in fields(&raw) {
        if let Some(dir) = field.strip_prefix("worktree ") {
            result.push(Worktree {
                root: dir.into(),
                head: String::new(),
                attached: false,
                locked: false,
                branch: String::new(),
                summary: String::new(),
            });
        } else if let Some(w) = result.last_mut() {
            if let Some(b) = field.strip_prefix("branch refs/heads/") {
                w.attached = true;
                w.branch = b.into()
            }
            if let Some(hash) = field.strip_prefix("HEAD ") {
                w.head = hash.into();
                w.branch = format!("detached · {}", &hash[..8])
            }
            if field == "locked" || field.starts_with("locked ") {
                w.locked = true;
            }
        }
    }
    result.retain(|w| !w.branch.is_empty() && w.root.exists());
    Ok(result)
}

#[derive(Default)]
pub struct Checkouts {
    pub trees: Vec<Worktree>,
    pub branches: Vec<(String, String)>,
}

// A checked-out branch has one destination. Only the remaining local
// branches need a switch, and listing them doesn't need a history graph.
pub fn checkouts(root: &Path, cancel: &dyn Fn() -> bool) -> Result<Checkouts> {
    let mut trees = worktrees(root, cancel)?;
    trees.sort_by_key(|w| w.root == root);
    let open: HashSet<_> = trees
        .iter()
        .filter(|w| w.attached)
        .map(|w| w.branch.as_str())
        .collect();
    let refs = scan_output(
        cancel,
        git(root).args([
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:lstrip=2)%09%(subject)",
            "refs/heads",
        ]),
        None,
    )?;
    let branches = refs
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            let i = line.iter().position(|b| *b == b'\t')?;
            let name = std::str::from_utf8(&line[..i]).ok()?;
            (!open.contains(name)).then(|| {
                (
                    name.to_owned(),
                    String::from_utf8_lossy(&line[i + 1..]).into_owned(),
                )
            })
        })
        .collect();
    Ok(Checkouts { trees, branches })
}

// A clean index says nothing about commits made on this branch.
pub fn summary(root: &Path, base: Option<&str>, cancel: &dyn Fn() -> bool) -> Result<String> {
    let status = scan_output(
        cancel,
        git(root).args([
            "status",
            "--porcelain",
            "--no-renames",
            "--untracked-files=all",
            "-z",
        ]),
        None,
    )?;
    let changes = status.iter().filter(|&&b| b == 0).count();
    let mut parts = vec![];
    if let Some(base) = base
        && let Ok(count) = scan_output(
            cancel,
            git(root).args([
                "rev-list",
                "--count",
                "--max-count=101",
                &format!("{base}..HEAD"),
            ]),
            None,
        )
        && let Ok(n) = std::str::from_utf8(&count)?.trim().parse::<usize>()
        && n > 0
        && shared(root, base, cancel)
    {
        let total = match n {
            1 => "1 commit".to_owned(),
            101 => "100+ commits".to_owned(),
            _ => format!("{n} commits"),
        };
        parts.push(format!("{total} since {}", ref_label(base)));
    }
    if changes > 0 {
        let noun = if changes == 1 { "change" } else { "changes" };
        parts.push(format!("{changes} uncommitted {noun}"));
    } else if parts.is_empty() {
        parts.push("No uncommitted changes".into());
    }
    Ok(parts.join("  ·  "))
}

pub const SYMLINK: u16 = 0o120000;
pub const GITLINK: u16 = 0o160000;

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub kind: char,
    pub old: Option<String>,
    pub modes: [u16; 2],
    pub similarity: Option<u8>,
    // Full IDs of the Git objects in diff order. A missing side or a
    // working file has no object. Keep both IDs in one allocation.
    pub blobs: Box<str>,
    pub unmerged: bool,
    pub deferred: bool,
}

impl Change {
    // Conflicts are index state. The diff against the chosen base may
    // independently be an addition, modification, deletion or even empty.
    pub fn status(&self) -> char {
        if self.unmerged { 'U' } else { self.kind }
    }

    pub fn has_patch(&self, hunk: bool) -> bool {
        // A type change is two patches (delete and create). Taking a
        // hunk from just one of them can delete the file outright.
        self.kind != 'U' && !(hunk && (self.kind == 'T' || self.modes.contains(&GITLINK)))
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub plus: usize,
    pub minus: usize,
}
pub type Stats = HashMap<String, Counts>;
#[derive(Debug)]
#[cfg_attr(test, derive(Default))]
pub struct Snapshot {
    pub remote: Option<Box<crate::remote::Fetched>>,
    pub root: PathBuf,
    pub left: String,
    pub right: Option<String>,
    pub branch: String,
    pub changes: BTreeMap<String, Change>,
    pub files: Vec<String>,
    pub bulk: bool,
    pub statuses: BTreeMap<char, usize>,
    pub deferred: usize,
}

impl Snapshot {
    pub fn revision(&self, base: bool) -> Option<&str> {
        if base {
            Some(&self.left)
        } else {
            self.right.as_deref()
        }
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
        let name = self.path_on_side(key, base || self.left == INDEX);
        if rev.is_some_and(|r| r != INDEX) || size(&self.root, Some("HEAD"), name).is_ok() {
            return Ok(Some(name.into()));
        }
        let Ok(head) = resolve(&self.root, "HEAD") else {
            return Ok(None);
        };
        if self.left == head
            && let Some(old) = self.changes.get(key).and_then(|c| c.old.clone())
        {
            return Ok(Some(old));
        }
        let indexed = rev == Some(INDEX) || size(&self.root, Some(INDEX), name).is_ok();
        let mut cmd = diff(
            &self.root,
            &head,
            indexed.then_some(INDEX),
            &["--raw", "--diff-filter=R"],
        );
        let _index = if indexed {
            None
        } else {
            with_untracked(&self.root, &[name.into()], &mut cmd, cancel)?
        };
        let mut renamed = raw(&scan_output(cancel, &mut cmd, None)?, indexed)?;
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

    pub fn indexed(&self) -> bool {
        self.left == INDEX || self.right.as_deref() == Some(INDEX)
    }
}

const COUNT_LIMIT: usize = 5000;

pub struct Index {
    pub snapshot: Arc<Snapshot>,
    temp: Option<tempfile::TempDir>,
}
impl Index {
    pub fn committed(snapshot: Arc<Snapshot>) -> Self {
        debug_assert!(snapshot.right.as_deref().is_some_and(oid));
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
                unmerged: kind == 'U',
                deferred: false,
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

fn diff(root: &Path, left: &str, right: Option<&str>, format: &[&str]) -> Command {
    let mut c = git(root);
    c.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
        "-M",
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
    let limit = names.len() as u64;
    let out = capture(
        git(root).args(["--no-literal-pathspecs", "check-ignore", "--stdin", "-z"]),
        Some(names),
        limit,
        cancel,
    )?;
    ensure!(
        out.status.success() || out.status.code() == Some(1),
        "Could not check Git ignore rules"
    );
    Ok(out
        .stdout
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
    let data = scan_output(
        cancel,
        c.args(["--stdin", "-z", "linguist-generated", "generated"]),
        Some(paths),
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
fn tracked_files(root: &Path, cancel: &dyn Fn() -> bool) -> Result<(Vec<String>, HashSet<String>)> {
    let listing = scan_output(
        cancel,
        git(root).args(["ls-files", "-zt", "--cached", "--deleted"]),
        None,
    )?;
    let names = git_paths(&listing)?;
    let records = names.split_terminator('\0');
    let missing: HashSet<_> = records
        .clone()
        .filter_map(|r| r.strip_prefix("R "))
        .collect();
    let mut files = Vec::new();
    let mut unmerged = HashSet::new();
    for record in records {
        let path = record.get(2..).context("Missing ls-files tag")?;
        if record.starts_with("M ") {
            unmerged.insert(path.to_owned());
        }
        if !missing.contains(path) {
            files.push(path.to_owned());
        }
    }
    Ok((files, unmerged))
}

fn paths(listing: Vec<u8>) -> Result<Vec<String>> {
    Ok(git_paths(&listing)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

// Intent-to-add lets Git include new paths in rename detection without
// staging content. Avoid building a second index for mass imports.
fn with_untracked(
    root: &Path,
    new: &[String],
    cmd: &mut Command,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<tempfile::TempDir>> {
    if new.is_empty() || new.len() > 4096 {
        return Ok(None);
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("tercet-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir()?;
    let src = root.join(line(root, &["rev-parse", "--git-path", "index"])?);
    let dst = dir.path().join("index");
    if src.is_file() {
        // Git rechecks same-size edits as new as the index. A fresh copy
        // timestamp makes those entries look safely older than the index.
        let mut original = fs::File::open(src)?;
        let mut copy = fs::File::create(&dst)?;
        std::io::copy(&mut original, &mut copy)?;
        copy.set_modified(original.metadata()?.modified()?)?;
    }
    let mut add = git(root);
    add.env("GIT_INDEX_FILE", &dst).args([
        "-c",
        "core.splitIndex=false",
        "-c",
        "core.hooksPath=/dev/null",
        "add",
        "-N",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ]);
    if scan_output(cancel, &mut add, Some(nul(new.iter().map(String::as_str)))).is_err() {
        return Ok(None);
    }
    cmd.env("GIT_INDEX_FILE", dst);
    Ok(Some(dir))
}

pub fn index(root: &Path, compare: &Compare) -> Result<Index> {
    scan(root, compare, &|| false)
}

pub fn scan(root: &Path, compare: &Compare, cancel: &(dyn Fn() -> bool + Sync)) -> Result<Index> {
    // Walking the worktree for untracked files and checking index entries
    // for deletions are independent. Never build a second set of every
    // tracked path just to identify a handful of new files.
    std::thread::scope(|scope| {
        let tracked = compare
            .live()
            .then(|| scope.spawn(|| tracked_files(root, cancel)));
        let others = compare.live().then(|| {
            scope.spawn(|| {
                paths(scan_output(
                    cancel,
                    git(root).args(["ls-files", "-z", "--others", "--exclude-standard"]),
                    None,
                )?)
            })
        });
        let branch = if compare.shared() {
            String::new()
        } else {
            line(root, &["symbolic-ref", "-q", "HEAD"])
                .map(|name| ref_label(&name).to_owned())
                .unwrap_or_else(|_| "detached".into())
        };
        let (left, right) = compare.endpoints(root, false, cancel)?;
        let mut files = if right.as_deref() == Some(INDEX) {
            // Stage zero, excluding intent-to-add placeholders and unresolved
            // paths. ls-files lists both even though neither has staged content.
            paths(scan_output(
                cancel,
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
                None,
            )?)?
        } else if let Some(r) = &right {
            paths(scan_output(
                cancel,
                git(root).args(["ls-tree", "-r", "--name-only", "-z", r]),
                None,
            )?)?
        } else {
            others.unwrap().join().unwrap()?
        };
        let mut cmd = diff(root, &left, right.as_deref(), &["--raw"]);
        let temp = if right.is_none() {
            with_untracked(root, &files, &mut cmd, cancel)?
        } else {
            None
        };
        let mut changes = if right.as_ref() == Some(&left) {
            BTreeMap::new()
        } else {
            raw(&scan_output(cancel, &mut cmd, None)?, right.is_some())?
        };

        let bulk = right.is_none() && !files.is_empty() && temp.is_none();
        if bulk {
            for file in &files {
                changes
                    .entry(file.clone())
                    .and_modify(|ch| ch.kind = 'M')
                    .or_insert(Change {
                        kind: 'A',
                        ..Default::default()
                    });
            }
        }
        if let Some(tracked) = tracked {
            let (tracked, unmerged) = tracked.join().unwrap()?;
            for path in unmerged {
                let ch = changes.entry(path).or_insert_with(|| Change {
                    kind: 'U',
                    ..Default::default()
                });
                ch.unmerged = true;
                if left == INDEX {
                    ch.kind = 'U';
                }
            }
            files.extend(tracked);
            files.retain(|p| !matches!(changes.get(p).map(|c| c.kind), Some('D')));
        }
        ensure!(!cancel(), "Cancelled");
        files.sort_unstable();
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
                left,
                right,
                branch,
                changes,
                files,
                bulk,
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
        let mut process = git(root)
            .args(["cat-file", "-Z", "--batch-command"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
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

// A gitlink is a commit ID, not a blob in the parent repository. Ask
// the parent for the recorded pointer even if the submodule is absent.
pub fn gitlink(root: &Path, rev: Option<&str>, path: &str) -> Result<String> {
    let format = "--format=%(objectmode) %(objectname)";
    let path = native(path);
    let mut cmd = git(root);
    if let Some(rev) = rev.filter(|r| *r != INDEX) {
        cmd.args(["ls-tree", format, rev, "--"]);
    } else {
        cmd.args(["ls-files", format, "--"]);
    }
    let record = output_line(cmd.arg(&path))?;
    let id = record
        .strip_prefix("160000 ")
        .context("Not a Git submodule")?;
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
            return Ok(new.into());
        }
    }
    Ok(id.into())
}

pub enum Blob {
    Bytes(Vec<u8>),
    Large { id: String, size: u64 },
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
    let mut command = git(root);
    command
        .args(["cat-file", "-Z", "--batch"])
        .stdin(Stdio::piped());
    let request = nul(std::iter::once(format!("{rev}:{path}").as_str()));
    let (result, stopped, status, stderr) = pipe(&mut command, Some(request), cancel, |out| {
        let mut reader = BufReader::new(out);
        let header = batch_header(&mut reader)?;
        let (id, size) = std::str::from_utf8(&header)?
            .split_once(" blob ")
            .filter(|(id, _)| oid(id))
            .context("File not found in Git")?;
        let size: u64 = size.parse()?;
        if size > limit {
            return Ok((
                Blob::Large {
                    id: id.into(),
                    size,
                },
                true,
            ));
        }
        Ok((Blob::Bytes(batch_bytes(&mut reader, size)?), false))
    })?;
    if !stopped {
        check_status(status, &stderr)?;
    }
    Ok(result)
}

pub fn cat_file(root: &Path, mode: &str, rev: &str, path: &str) -> Command {
    let mut cmd = git(root);
    cmd.args(["cat-file", mode])
        .arg(native(&format!("{rev}:{path}")));
    cmd
}

pub fn size(root: &Path, rev: Option<&str>, path: &str) -> Result<u64> {
    if let Some(hash) = rev {
        Ok(output_line(&mut cat_file(root, "-s", hash, path))?.parse()?)
    } else {
        Ok(fs::symlink_metadata(root.join(native(path)))?.len())
    }
}

pub fn contents(root: &Path, rev: Option<&str>, path: &str) -> Result<Vec<u8>> {
    if let Some(hash) = rev {
        return run(&mut cat_file(root, "blob", hash, path), None);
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
        } else if size(&s.root, None, p).is_ok_and(|n| n <= 4 * 1024 * 1024) {
            keep.insert(p);
        }
    }
    if !names.is_empty() {
        let data = scan_output(
            cancel,
            git(&s.root).args(["cat-file", "-Z", "--buffer", "--batch-check=%(objectsize)"]),
            Some(queries),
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
        .filter(|(_, ch)| !ch.deferred && ch.kind != 'U')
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
        let mut c = diff(&s.root, &s.left, s.right.as_deref(), &["--numstat"]);
        if let Some(dir) = &s.temp {
            c.env("GIT_INDEX_FILE", dir.path().join("index"));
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
        let data = scan_output(cancel, &mut c, None)?;
        let names = git_paths(&data)?;
        let mut it = names.split_terminator('\0');
        while let Some(record) = it.next() {
            let mut fields = record.splitn(3, '\t');
            let a = fields.next().unwrap();
            let b = fields.next().context("Malformed numstat")?;
            let mut path = fields.next().context("Malformed numstat path")?;
            if path.is_empty() {
                it.next();
                path = it.next().context("Missing rename target")?;
            }
            // The checkout might have gained new changes since the scan.
            if let (Ok(plus), Ok(minus)) = (a.parse(), b.parse())
                && paths.binary_search(&path).is_ok()
            {
                stats.insert(path.into(), Counts { plus, minus });
            }
        }
        // git diff with the real index cannot see untracked additions.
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
