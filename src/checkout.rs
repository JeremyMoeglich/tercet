//! The only place that switches HEAD or creates a Git worktree. Scanning,
//! refreshing and restoring scopes never call apply.
use crate::{
    git::{self, Compare, Local, Worktree},
    remote::{self, Remote},
    scope::Location,
};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub enum Goal {
    Branch(String),
    Hosted(Remote),
}
impl Goal {
    fn validate(&self, repo: &Path) -> Result<()> {
        for key in git::REPOSITORY_ENV {
            ensure!(
                std::env::var_os(key).is_none(),
                "Unset {key} before switching worktrees"
            );
        }
        match self {
            Self::Branch(name) => {
                ensure!(
                    !name.starts_with('-') && name != "HEAD",
                    "Invalid local branch"
                );
                git::run(
                    git::git(repo).args(["check-ref-format", &format!("refs/heads/{name}")]),
                    None,
                )?;
            }
            Self::Hosted(r) => {
                r.validate()?;
                ensure!(
                    matches_project(repo, r)?,
                    "The selected project is no longer a remote of this repository"
                );
            }
        }
        Ok(())
    }
}

pub fn matches_project(root: &Path, remote: &Remote) -> Result<bool> {
    let url = remote.project.url();
    Ok(remote::remotes(root)?
        .iter()
        .any(|(_, link)| link.url == url))
}

pub struct Choice {
    pub tree: Worktree,
    pub blocked: Option<String>,
    pub previous_review: bool,
}

pub struct Plan {
    pub repo: PathBuf,
    common: PathBuf,
    pub goal: Goal,
    pub resolved: remote::Resolved,
    pub choices: Vec<Choice>,
}

#[derive(Clone)]
pub enum Destination {
    Existing(Worktree),
    New(PathBuf),
}

fn same(a: &Worktree, b: &Worktree) -> bool {
    a.root == b.root && a.head == b.head && a.attached == b.attached && a.branch == b.branch
}

fn common_dir(root: &Path) -> Result<PathBuf> {
    Ok(root
        .join(git::line(root, &["rev-parse", "--git-common-dir"])?)
        .canonicalize()?)
}

fn available(tree: &Worktree, common: &Path) -> Result<()> {
    let root = &tree.root;
    ensure!(!tree.locked, "Worktree is locked");
    ensure!(
        root.join(".git").exists() && common_dir(root)? == common,
        "Worktree unavailable or replaced"
    );
    let dir = PathBuf::from(git::line(root, &["rev-parse", "--absolute-git-dir"])?);
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "BISECT_LOG",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "index.lock",
        "HEAD.lock",
    ] {
        ensure!(
            !dir.join(marker).try_exists()?,
            "Git operation in progress · {marker}"
        );
    }
    Ok(())
}

fn can_switch(tree: &Worktree, known: bool) -> Result<()> {
    let root = &tree.root;
    // Only staged and tracked edits disqualify the whole worktree. Git
    // checks untracked and ignored paths for collisions at switch time.
    let status = git::run(
        git::git(root).args([
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=no",
            "--ignore-submodules=none",
        ]),
        None,
    )?;
    ensure!(status.is_empty(), "Staged or modified files");
    if !tree.attached && !known {
        let saved = git::line(
            root,
            &[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains=HEAD",
                "refs/heads",
                "refs/tags",
                "refs/remotes",
            ],
        )?;
        ensure!(!saved.is_empty(), "Save detached commits on a branch first");
    }
    Ok(())
}

fn at_target(goal: &Goal, comparison: &Compare, tree: &Worktree) -> bool {
    matches!(goal, Goal::Hosted(_)) && !tree.attached && tree.head == comparison.target
}

impl Plan {
    pub fn prepare(
        repo: PathBuf,
        goal: Goal,
        known: Vec<(PathBuf, String)>,
        update: Option<remote::Resolved>,
        cancel: impl Fn() -> bool + Sync,
    ) -> Result<Self> {
        goal.validate(&repo)?;
        let common = common_dir(&repo)?;
        // Hide status latency behind the network request. No fetch, checkout
        // or other write is allowed while the destination is being chosen.
        let (mut choices, resolved) = std::thread::scope(|scope| -> Result<_> {
            let listing = scope.spawn(|| -> Result<Vec<Choice>> {
                let mut choices = vec![];
                for tree in git::worktrees(&repo)? {
                    ensure!(!cancel(), "Cancelled");
                    let previous_review = !tree.attached
                        && known
                            .iter()
                            .any(|(path, id)| path == &tree.root && id == &tree.head);
                    let blocked = available(&tree, &common)
                        .and_then(|_| can_switch(&tree, previous_review))
                        .err()
                        .map(|e| e.to_string());
                    choices.push(Choice {
                        tree,
                        blocked,
                        previous_review,
                    });
                }
                ensure!(!choices.is_empty(), "No usable worktrees");
                Ok(choices)
            });
            let resolved = match &goal {
                Goal::Branch(branch) => remote::Resolved {
                    comparison: Compare::snapshot(git::resolve(
                        &repo,
                        &format!("refs/heads/{branch}"),
                    )?),
                    review: None,
                },
                Goal::Hosted(_) if let Some(revision) = update => revision,
                Goal::Hosted(remote) => remote.resolve(None, &cancel)?,
            };
            Ok((listing.join().unwrap()?, resolved))
        })?;
        let comparison = &resolved.comparison;
        for choice in &mut choices {
            // A review can be retargeted while the user is editing. If
            // HEAD already matches, no switch (or clean index) is needed.
            if choice.blocked.is_some() && at_target(&goal, comparison, &choice.tree) {
                choice.blocked = available(&choice.tree, &common)
                    .err()
                    .map(|e| e.to_string());
            }
        }
        Ok(Self {
            repo,
            common,
            goal,
            resolved,
            choices,
        })
    }

    pub fn in_place(&self, tree: &Worktree) -> bool {
        at_target(&self.goal, &self.resolved.comparison, tree)
    }

    pub fn existing_branch(&self) -> Option<&Path> {
        if let Goal::Branch(branch) = &self.goal {
            return self
                .choices
                .iter()
                .find(|c| c.tree.attached && &c.tree.branch == branch)
                .map(|c| c.tree.root.as_path());
        }
        None
    }

    pub fn suggested_path(&self) -> PathBuf {
        let main = &self.choices[0].tree.root;
        let name = main.file_name().unwrap_or_default().to_string_lossy();
        let suffix = match &self.goal {
            Goal::Branch(name) => name.rsplit('/').next().unwrap_or("branch"),
            Goal::Hosted(_) => "review",
        };
        let path = main.with_file_name(format!("{name}-{suffix}"));
        std::iter::once(path)
            .chain((2..).map(|i| main.with_file_name(format!("{name}-{suffix}-{i}"))))
            .find(|p| !p.exists() && !p.is_symlink())
            .unwrap()
    }

    pub fn apply(&self, dest: &Destination) -> Result<Location> {
        self.goal.validate(&self.repo)?;
        ensure!(
            common_dir(&self.repo)? == self.common,
            "Repository changed · reopen the picker"
        );
        let comparison = &self.resolved.comparison;
        let head = &comparison.target;
        let branch = match &self.goal {
            Goal::Hosted(remote) => {
                let tips: Vec<_> = self
                    .choices
                    .iter()
                    .filter(|c| c.previous_review)
                    .map(|c| c.tree.head.as_str())
                    .collect();
                remote.project.fetch(
                    &self.repo,
                    comparison,
                    remote::Store::Checkout(&tips),
                    || false,
                )?;
                None
            }
            Goal::Branch(name) => {
                ensure!(
                    git::resolve(&self.repo, &format!("refs/heads/{name}"))? == *head,
                    "Branch moved · reopen the picker"
                );
                Some(name)
            }
        };
        // Re-read Git state after any network wait, immediately before
        // checkout. Never force, stash, clean, or overwrite ignored files.
        let trees = git::worktrees(&self.repo)?;
        let command = |root: &Path| {
            let mut cmd = git::git(root);
            cmd.args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "submodule.recurse=false",
            ]);
            cmd
        };
        let root = match dest {
            Destination::Existing(expected) => {
                let tree = trees
                    .iter()
                    .find(|t| same(t, expected))
                    .context("Worktree changed · reopen the picker")?;
                available(tree, &self.common)?;
                if !self.in_place(tree) {
                    let known = self
                        .choices
                        .iter()
                        .any(|c| same(&c.tree, tree) && c.previous_review);
                    can_switch(tree, known)?;
                    let mut cmd = command(&tree.root);
                    cmd.args([
                        "switch",
                        "--no-guess",
                        "--no-overwrite-ignore",
                        "--no-recurse-submodules",
                    ]);
                    if let Some(name) = branch {
                        cmd.arg("--").arg(name);
                    } else {
                        cmd.arg("--detach").arg(head);
                    }
                    git::run(&mut cmd, None)?;
                }
                tree.root.clone()
            }
            Destination::New(path) => {
                ensure!(
                    path.is_absolute() && !path.try_exists()? && !path.is_symlink(),
                    "Choose a new absolute worktree path"
                );
                let parent = path
                    .parent()
                    .context("Expected a parent directory")?
                    .canonicalize()
                    .context("Parent directory unavailable")?;
                ensure!(
                    !parent.starts_with(&self.common)
                        && !trees.iter().any(|t| t
                            .root
                            .canonicalize()
                            .is_ok_and(|root| parent.starts_with(root))),
                    "Choose a directory outside the existing worktrees"
                );
                let mut cmd = command(&self.repo);
                cmd.args(["worktree", "add", "--quiet"]);
                if branch.is_none() {
                    cmd.arg("--detach");
                }
                cmd.arg("--").arg(path).arg(branch.unwrap_or(head));
                git::run(&mut cmd, None)?;
                PathBuf::from(git::line(path, &["rev-parse", "--show-toplevel"])?)
            }
        };
        ensure!(
            git::resolve(&root, "HEAD")? == *head,
            "Checkout changed · inspect {} before continuing",
            root.display()
        );
        Ok(match &self.goal {
            Goal::Branch(_) => Location::local(root, Some(Local::All.comparison())),
            Goal::Hosted(remote) => Location::Checkout {
                root,
                remote: remote.clone(),
                comparison: comparison.clone(),
            },
        })
    }
}
