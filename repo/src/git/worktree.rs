//! Branch comparisons and worktree listings only read local Git state.
use super::{Local, fields, git, is_ancestor, ref_label, run};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Operation {
    pub(super) label: String,
    pub(super) rebasing: Option<String>,
    merging: Vec<String>,
}

impl Operation {
    pub fn read(root: &Path, cancel: &dyn Fn() -> bool) -> Self {
        let Ok(dir) = super::git_dir(root, cancel) else {
            return Self::default();
        };
        for (name, step, total) in [
            ("rebase-merge", "msgnum", "end"),
            ("rebase-apply", "next", "last"),
        ] {
            let dir = dir.join(name);
            if !dir.is_dir() {
                continue;
            }
            let read = |name: &str| {
                std::fs::read_to_string(dir.join(name))
                    .ok()
                    .map(|s| s.trim_end().to_owned())
            };
            let number = |name| read(name)?.parse::<usize>().ok();
            let rebasing = read("head-name").filter(|s| s.starts_with("refs/heads/"));
            let label = match (number(step), number(total)) {
                _ if dir.join("applying").is_file() => "applying patches".into(),
                (Some(i), Some(n)) if i <= n && i > 0 => format!("rebasing {i}/{n}"),
                _ => "rebasing".into(),
            };
            return Self {
                label,
                rebasing,
                ..Self::default()
            };
        }
        let merging = std::fs::read_to_string(dir.join("MERGE_HEAD"))
            .unwrap_or_default()
            .lines()
            .filter(|s| super::oid(s))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let label = if !merging.is_empty() {
            "merging"
        } else if dir.join("CHERRY_PICK_HEAD").is_file() {
            "cherry-picking"
        } else if dir.join("REVERT_HEAD").is_file() {
            "reverting"
        } else if dir.join("BISECT_LOG").is_file() {
            "bisecting"
        } else {
            ""
        };
        Self {
            label: label.into(),
            merging,
            ..Self::default()
        }
    }

    // Before a merge commit exists, its prospective parents are HEAD
    // and MERGE_HEAD. Include both when finding the common ancestor.
    pub fn fork(
        &self,
        root: &Path,
        base: &str,
        target: &str,
        cancel: &dyn Fn() -> bool,
    ) -> Result<String> {
        let mut command = git(root);
        command.args(["merge-base", base, target]);
        if target == "HEAD" {
            command.args(&self.merging);
        }
        let out = run(&mut command, cancel)?;
        Ok(String::from_utf8(out)?.trim_end().into())
    }
}

#[derive(Default)]
pub struct Mainline {
    local: Option<String>,
    tracking: Option<String>,
    here: bool,
}

impl Mainline {
    pub fn read(root: &Path, cancel: &dyn Fn() -> bool) -> Self {
        let Ok(list) = run(
            git(root).args([
                "for-each-ref",
                "--format=%(refname)%09%(HEAD)%09%(symref)%09%(upstream)",
                "refs/heads",
                "refs/remotes/*/HEAD",
                "refs/remotes/origin/main",
                "refs/remotes/origin/master",
            ]),
            cancel,
        ) else {
            return Self::default();
        };
        let refs: HashMap<_, _> = list
            .split(|&b| b == b'\n')
            .filter_map(|line| {
                let mut fields = std::str::from_utf8(line).ok()?.split('\t');
                Some((
                    fields.next()?,
                    (fields.next()? == "*", fields.next()?, fields.next()?),
                ))
            })
            .collect();

        let mut defaults = refs
            .iter()
            .filter(|(name, (_, target, _))| {
                name.ends_with("/HEAD") && target.starts_with("refs/remotes/")
            })
            .map(|(_, (_, target, _))| *target);
        let remote = refs
            .get("refs/remotes/origin/HEAD")
            .map(|r| r.1)
            .filter(|name| name.starts_with("refs/remotes/"))
            .or_else(|| defaults.next().filter(|_| defaults.next().is_none()));
        let exists =
            |prefix: &str, name: &str| refs.contains_key(format!("{prefix}/{name}").as_str());
        let Some(name) = remote
            .and_then(|full| ref_label(full).split_once('/').map(|(_, name)| name))
            .or_else(|| {
                ["refs/heads", "refs/remotes/origin"]
                    .into_iter()
                    .find_map(|prefix| {
                        ["main", "master"]
                            .into_iter()
                            .find(|name| exists(prefix, name))
                    })
            })
        else {
            return Self::default();
        };

        let local = format!("refs/heads/{name}");
        let primary = refs.get(local.as_str());
        let tracking = primary
            .map(|r| r.2)
            .filter(|s| s.starts_with("refs/remotes/"))
            .or(remote)
            .map(str::to_owned)
            .or_else(|| {
                exists("refs/remotes/origin", name).then(|| format!("refs/remotes/origin/{name}"))
            });
        Self {
            local: primary.map(|_| local),
            tracking,
            here: primary.is_some_and(|r| r.0),
        }
    }

    pub fn default_ref(self) -> String {
        self.local
            .or(self.tracking)
            .unwrap_or_else(|| "HEAD".into())
    }

    // Pick by ancestry, not by author or fetch time. A rebase
    // temporarily detaches HEAD while retaining the original branch.
    fn closest_fork<'a>(
        &'a self,
        root: &Path,
        here: bool,
        target: &str,
        op: &Operation,
        cancel: &dyn Fn() -> bool,
    ) -> Option<(&'a str, String)> {
        let point = |name: &'a str| {
            op.fork(root, name, target, cancel)
                .ok()
                .map(|id| (name, id))
        };
        let local = self
            .local
            .as_deref()
            .filter(|name| !here && Some(*name) != op.rebasing.as_deref())
            .and_then(point);
        let remote = self.tracking.as_deref().and_then(point);
        match (local, remote) {
            (Some(local), Some(remote))
                if local.1 != remote.1
                    && is_ancestor(root, &local.1, &remote.1, cancel).unwrap_or(false) =>
            {
                Some(remote)
            }
            (a, b) => a.or(b),
        }
    }
}

// Keep the chosen name with the scan that actually used it. Either
// candidate can move the fork, including a fetch without a checkout.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Automatic {
    pub view: super::Compare,
    pub refs: [Option<String>; 2],
}
impl Mainline {
    pub(super) fn resolve(
        mut self,
        root: &Path,
        op: &Operation,
        target: Option<(&str, &str)>,
        cancel: &dyn Fn() -> bool,
    ) -> (Automatic, Option<String>) {
        // An explicitly selected branch is independent of the branch
        // checked out here. Never choose the target itself as its base.
        let (branch, commit, here, fallback) = if let Some((name, id)) = target {
            self.tracking = self.tracking.filter(|r| r != name);
            let here = if matches!(name, "HEAD" | "@") {
                self.here
            } else {
                self.local.as_deref() == Some(name)
            };
            (name, id, here, "")
        } else {
            ("", "HEAD", self.here, "HEAD")
        };
        let fork = self.closest_fork(root, here, commit, op, cancel);
        let view = super::Compare {
            base: fork.as_ref().map_or(fallback, |p| p.0).into(),
            target: branch.into(),
        };
        let id = fork.map(|p| p.1);
        (
            Automatic {
                view,
                refs: [self.local, self.tracking],
            },
            id,
        )
    }
}

pub fn working_base(root: &Path, cancel: &dyn Fn() -> bool) -> Option<(String, String)> {
    let op = Operation::read(root, cancel);
    let bases = Mainline::read(root, cancel);
    bases
        .closest_fork(root, bases.here, "HEAD", &op, cancel)
        .map(|(name, id)| (name.to_owned(), id))
}

pub(super) fn detached(id: &str) -> String {
    format!("detached · {}", ref_label(id))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Worktree {
    pub root: PathBuf,
    pub head: String,
    pub attached: bool,
    pub locked: bool,
    pub branch: String,
    /// What its last commit is called, if this comes from `checkouts`.
    pub subject: String,
    pub summary: String,
}

/// The main worktree comes first.
pub fn worktrees(root: &Path, cancel: &dyn Fn() -> bool) -> Result<Vec<Worktree>> {
    let raw = run(
        git(root).args(["worktree", "list", "--porcelain", "-z"]),
        cancel,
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
                subject: String::new(),
                summary: String::new(),
            });
        } else if let Some(w) = result.last_mut() {
            if let Some(b) = field.strip_prefix("branch refs/heads/") {
                w.attached = true;
                w.branch = b.into()
            }
            if let Some(hash) = field.strip_prefix("HEAD ") {
                w.head = hash.into();
                w.branch = detached(hash)
            }
            if field == "locked" || field.starts_with("locked ") {
                w.locked = true;
            }
        }
    }
    result.retain(|w| !w.branch.is_empty() && !super::gone(&w.root));
    Ok(result)
}

#[derive(Serialize, Deserialize)]
pub struct WorktreeLabel {
    pub project: String,
    pub branch: String,
}
pub type ProjectBranches = BTreeMap<PathBuf, WorktreeLabel>;

// One listing identifies all linked worktrees of a project. Keep only the
// requested rows. Opening the project menu never checks for file changes.
pub fn project_branches(
    mut roots: BTreeSet<PathBuf>,
    cancel: &dyn Fn() -> bool,
) -> ProjectBranches {
    let mut labels = ProjectBranches::new();
    while let Some(root) = roots.pop_first() {
        if cancel() {
            break;
        }
        let Ok(trees) = worktrees(&root, cancel) else {
            continue;
        };
        let Some(name) = trees.first().and_then(|w| w.root.file_name()) else {
            continue;
        };
        let project = name.to_string_lossy().into_owned();
        for w in trees {
            if w.root == root || roots.remove(&w.root) {
                labels.insert(
                    w.root,
                    WorktreeLabel {
                        project: project.clone(),
                        branch: w.branch,
                    },
                );
            }
        }
    }
    labels
}

#[derive(Default, Serialize, Deserialize)]
pub struct Checkouts {
    pub trees: Vec<Worktree>,
    pub branches: Vec<(String, String)>,
}

// Checked-out branches appear once, with their worktrees. Listing the
// remaining branches needs only their tips, not a history graph.
pub fn checkouts(root: &Path, cancel: &dyn Fn() -> bool) -> Result<Checkouts> {
    let mut trees = worktrees(root, cancel)?;
    for w in trees.iter_mut().filter(|w| !w.attached) {
        if let Some(name) = Operation::read(&w.root, cancel).rebasing {
            // The worktree picker should route this branch here. The
            // checkout path separately verifies Git's actual HEAD.
            w.branch = ref_label(&name).to_owned();
            w.attached = true;
        }
    }
    let heads: Vec<_> = trees.iter().map(|w| w.head.clone()).collect();
    let subjects = crate::history::subjects(root, &heads).unwrap_or_default();
    let subjects: HashMap<_, _> = subjects.into_iter().collect();
    for w in &mut trees {
        w.subject = subjects.get(&w.head).cloned().unwrap_or_default();
    }
    trees.sort_by_key(|w| w.root == root);
    let open: HashSet<_> = trees
        .iter()
        .filter(|w| w.attached)
        .map(|w| w.branch.as_str())
        .collect();
    let refs = run(
        git(root).args([
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:lstrip=2)%09%(subject)",
            "refs/heads",
        ]),
        cancel,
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

// These are Git's XY codes. HEAD and incoming stay unambiguous when
// rebase reverses the usual sense of “ours” and “theirs”.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Conflict {
    Unresolved,
    BothAdded,
    BothModified,
    BothDeleted,
    AddedHere,
    AddedThere,
    DeletedHere,
    DeletedThere,
}

impl Conflict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unresolved => "Unresolved conflict",
            Self::BothAdded => "Conflict · Added on both sides",
            Self::BothModified => "Conflict · Modified on both sides",
            Self::BothDeleted => "Conflict · Deleted on both sides",
            Self::AddedHere => "Conflict · Added in HEAD",
            Self::AddedThere => "Conflict · Added in incoming commit",
            Self::DeletedHere => "Conflict · Deleted in HEAD, modified in incoming commit",
            Self::DeletedThere => "Conflict · Modified in HEAD, deleted in incoming commit",
        }
    }

    fn from_status(xy: &str) -> Option<Self> {
        Some(match xy {
            "UU" => Self::BothModified,
            "AA" => Self::BothAdded,
            "DD" => Self::BothDeleted,
            "AU" => Self::AddedHere,
            "UA" => Self::AddedThere,
            "DU" => Self::DeletedHere,
            "UD" => Self::DeletedThere,
            _ => return None,
        })
    }
}

#[derive(Default)]
pub(super) struct Status {
    /// Every file that isn't the same as in HEAD.
    pub dirty: HashSet<String>,
    pub new: Vec<String>,
    // Repositories inside this one that were never added to it.
    pub nested: Vec<String>,
    pub missing: HashSet<String>,
    pub unmerged: Vec<(String, Conflict)>,
    pub partial: BTreeSet<String>,
}

pub(super) fn status(root: &Path, cancel: &dyn Fn() -> bool) -> Result<Status> {
    let out = run(
        git(root).args([
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--untracked-files=all",
            "-z",
        ]),
        cancel,
    )?;
    let listing = crate::files::git_paths(&out)?;
    let mut state = Status::default();
    let mut deleted = HashSet::new();
    for row in listing.split_terminator('\0') {
        let path = row.get(3..).context("Missing status path")?;
        let xy = &row[..2];
        state.dirty.insert(path.trim_end_matches('/').into());
        match (xy, Conflict::from_status(xy)) {
            // Git doesn't look inside another repository.
            ("??", _) => match path.strip_suffix('/') {
                Some(dir) => state.nested.push(dir.into()),
                None => state.new.push(path.into()),
            },
            (_, Some(why)) => {
                if root
                    .join(crate::files::relative(path))
                    .symlink_metadata()
                    .is_err()
                {
                    state.missing.insert(path.into());
                }
                state.unmerged.push((path.into(), why));
            }
            (_, None) => {
                if xy.starts_with('D') {
                    deleted.insert(path);
                }
                if xy.ends_with('D') {
                    state.missing.insert(path.into());
                }
                if !xy.contains(' ') {
                    state.partial.insert(path.into());
                }
            }
        }
    }
    // A staged deletion restored on disk appears twice, once as an
    // untracked path. A commit would still remove it.
    for path in &state.new {
        if deleted.contains(path.as_str()) {
            state.partial.insert(path.clone());
        }
    }
    Ok(state)
}

// A clean index says nothing about commits made on this branch.
pub fn summary(w: &Worktree, choices: &Mainline, cancel: &dyn Fn() -> bool) -> Result<String> {
    let root = &w.root;
    let on_mainline = w.attached
        && choices
            .local
            .as_deref()
            .is_some_and(|s| ref_label(s) == w.branch);
    let op = Operation::read(root, cancel);
    let base = choices.closest_fork(root, on_mainline, "HEAD", &op, cancel);
    let (left, _) = Local::All
        .comparison()
        .endpoints(root, false, None, &op, cancel)?;
    let state = status(root, cancel)?;
    let listed = super::changes(root, &left, None, &state, None, cancel)?.changes;
    // Staged and unstaged edits can cancel out and still be uncommitted.
    let hidden = state.partial.iter().filter(|p| !listed.contains_key(*p));
    let changes = listed.len() + hidden.count();
    let mut parts = vec![];
    if !op.label.is_empty() {
        parts.push(op.label);
    }
    if let Some((base, _)) = base
        && let Ok(count) = run(
            git(root).args([
                "rev-list",
                "--count",
                "--max-count=101",
                &format!("{base}..HEAD"),
            ]),
            cancel,
        )
        && let Ok(n) = std::str::from_utf8(&count)?.trim().parse::<usize>()
        && n > 0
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
