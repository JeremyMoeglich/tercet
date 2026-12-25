//! Naming two versions to compare and finding the commits they stand for.
use super::{Operation, empty_tree, found, git, home, line, run};
use crate::process;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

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

    pub(super) fn endpoints(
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
            ensure!(
                self.live(),
                "Staged files can only be compared to the ones on disk"
            );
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

pub(super) fn is_ancestor(
    root: &Path,
    old: &str,
    new: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<bool> {
    let args = ["merge-base", "--is-ancestor", old, new];
    Ok(found(run(git(root).args(args), cancel))?.is_some())
}

// A shallow boundary looks like a root to rev-list and log. The object
// header still records its actual parents, even if they aren't on disk.
pub(crate) fn parents(root: &Path, commit: &str) -> Result<String> {
    let bytes = run(git(root).args(["cat-file", "commit", commit]), || false)?;
    parent_ids(&bytes)
}

pub(super) fn parent_ids(bytes: &[u8]) -> Result<String> {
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
        "" => return "On disk",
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
pub(super) fn head_ref(root: &Path) -> Option<(String, String)> {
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
