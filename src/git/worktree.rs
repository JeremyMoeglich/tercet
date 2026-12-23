//! Branch comparisons and worktree listings only read local Git state.
use super::{fields, git, ref_label, scan_output};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Mainline {
    local: Option<String>,
    tracking: Option<String>,
    here: bool,
}

impl Mainline {
    pub fn read(root: &Path, cancel: &dyn Fn() -> bool) -> Self {
        let Ok(list) = scan_output(
            cancel,
            git(root).args([
                "for-each-ref",
                "--format=%(refname)%09%(HEAD)%09%(symref)%09%(upstream)",
                "refs/heads",
                "refs/remotes/*/HEAD",
                "refs/remotes/origin/main",
                "refs/remotes/origin/master",
            ]),
            None,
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

    // Pick the nearer fork by ancestry, not by author or fetch time.
    // Git treats all tips after HEAD as a hypothetical merge. If the
    // best shared commit belongs to both histories, favor the local name.
    fn for_tree(&self, root: &Path, on_mainline: bool, cancel: &dyn Fn() -> bool) -> Option<&str> {
        let local = self.local.as_deref().filter(|_| !on_mainline);
        let remote = self.tracking.as_deref();
        if let (Some(a), Some(b)) = (local, remote)
            && let Ok(fork) =
                scan_output(cancel, git(root).args(["merge-base", "HEAD", a, b]), None)
        {
            let fork = std::str::from_utf8(&fork).ok()?.trim();
            let local = scan_output(
                cancel,
                git(root).args(["merge-base", "--is-ancestor", fork, a]),
                None,
            );
            return Some(if local.is_ok() { a } else { b });
        }
        // Unborn branches, unrelated histories, a pruned upstream or a
        // shallow boundary may leave just one usable tip, or none.
        [local, remote].into_iter().flatten().find(|base| {
            scan_output(cancel, git(root).args(["merge-base", "HEAD", base]), None).is_ok()
        })
    }
}

pub fn working_base(root: &Path, cancel: &dyn Fn() -> bool) -> Option<String> {
    let bases = Mainline::read(root, cancel);
    bases.for_tree(root, bases.here, cancel).map(str::to_owned)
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

// These are Git's XY codes. HEAD and incoming stay unambiguous when
// rebase reverses the usual sense of “ours” and “theirs”.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    pub new: Vec<String>,
    pub missing: HashSet<String>,
    pub unmerged: Vec<(String, Conflict)>,
    pub partial: BTreeSet<String>,
    count: usize,
}

pub(super) fn status(root: &Path, cancel: &dyn Fn() -> bool) -> Result<Status> {
    let out = scan_output(
        cancel,
        git(root).args([
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--untracked-files=all",
            "-z",
        ]),
        None,
    )?;
    let listing = crate::files::git_paths(&out)?;
    let mut state = Status::default();
    let mut deleted = HashSet::new();
    for row in listing.split_terminator('\0') {
        let path = row.get(3..).context("Missing status path")?;
        state.count += 1;
        let xy = &row[..2];
        match (xy, Conflict::from_status(xy)) {
            ("??", _) => state.new.push(path.into()),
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
            state.count -= 1;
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
    let base = choices.for_tree(root, on_mainline, cancel);
    let changes = status(root, cancel)?.count;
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
