//! A checked-out review remembers exactly what was put on disk. Restoring
//! a scope reads those commits and never runs a checkout.
use crate::{
    git::Compare,
    remote::{Remote, Target},
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Location {
    Checkout {
        root: PathBuf,
        remote: Remote,
        comparison: Compare,
    },
    Local {
        root: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comparison: Option<Compare>,
    },
    Remote {
        remote: Remote,
    },
}

impl Location {
    // Updating the same review in place changes its checked-out commits,
    // but keeps the scope, reading position and pin.
    pub fn same_scope(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Location::Checkout {
                    root: a, remote: x, ..
                },
                Location::Checkout {
                    root: b, remote: y, ..
                },
            ) => a == b && x == y,
            _ => self == other,
        }
    }

    pub fn worktree(root: PathBuf) -> Self {
        let cmp = Compare::default_for(&root);
        Self::local(root, Some(cmp))
    }

    pub fn local(root: PathBuf, comparison: Option<Compare>) -> Self {
        Self::Local { root, comparison }
    }
    pub fn root(&self) -> Option<&Path> {
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => Some(root),
            _ => None,
        }
    }
    pub fn comparison(&self) -> Option<&Compare> {
        match self {
            Self::Local { comparison, .. } => comparison.as_ref(),
            Self::Checkout { comparison, .. } => Some(comparison),
            _ => None,
        }
    }
    pub fn preview(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }
    pub fn repository(&self) -> bool {
        matches!(self, Self::Local{comparison:Some(c),..} if c.shared())
    }

    pub fn qualify(&mut self) {
        if let Self::Local {
            root,
            comparison: Some(cmp),
        } = self
        {
            cmp.qualify(root);
            // Repository views outlive a disposable linked checkout. The
            // primary worktree is Git's first entry in worktree list.
            if cmp.shared()
                && root.join(".git").is_file()
                && let Ok(trees) = crate::git::worktrees(root, &|| false)
                && let Some(main) = trees.into_iter().next()
            {
                *root = main.root;
            }
        }
    }

    pub fn remote(&self) -> Option<&Remote> {
        match self {
            Self::Remote { remote } | Self::Checkout { remote, .. } => Some(remote),
            _ => None,
        }
    }
    pub fn empty(&self) -> bool {
        self.root().is_some_and(|p| p.as_os_str().is_empty())
    }
    pub fn folder(&self) -> bool {
        matches!(
            self,
            Self::Local {
                comparison: None,
                ..
            }
        )
    }
    pub fn has_comparison(&self) -> bool {
        !self.folder() && !self.snapshot_only()
    }
    pub fn snapshot_only(&self) -> bool {
        self.comparison().is_some_and(Compare::snapshot_only)
            || self
                .remote()
                .is_some_and(|remote| matches!(remote.target, Target::Branch(_)))
    }
    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => root
                .file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy(),
            Self::Remote { remote } => remote.project.name().into(),
        }
    }
    pub fn address(&self) -> Cow<'_, str> {
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => root.to_string_lossy(),
            Self::Remote { remote } => remote.project.url().into(),
        }
    }
    pub fn label(&self) -> String {
        match self {
            Self::Remote { remote } => format!(
                "Preview · {} · {}",
                remote.project.provider.name(),
                remote.label()
            ),
            Self::Checkout {
                remote, comparison, ..
            } => format!(
                "{} · {} · {}",
                remote.project.name(),
                remote.label(),
                crate::git::ref_label(&comparison.target)
            ),
            Self::Local {
                comparison: Some(c),
                ..
            } if c.shared() => format!("Repository · {}", c.label()),
            Self::Local { comparison, .. } => comparison
                .as_ref()
                .map_or_else(|| "Folder".to_owned(), Compare::label),
        }
    }
}
