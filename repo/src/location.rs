//! A checked-out review remembers exactly what was put on disk. Restoring
//! a location reads those commits and never runs a checkout.
use crate::{
    git::{self, Compare},
    pair::Pair,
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
        #[cfg_attr(windows, serde(deserialize_with = "read_root"))]
        root: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comparison: Option<Compare>,
    },
    Remote {
        remote: Remote,
    },
    File {
        file: PathBuf,
    },
    Pair(Pair),
}

// Where a location is, whatever comparison it shows there. One window owns
// a place. A file on its own is separate from the worktree around it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Place {
    Folder(PathBuf),
    File(PathBuf),
    Hosted(Remote),
    Pair(Pair),
}

impl Place {
    // Names a file shared by every running version of Tercet.
    pub fn key(&self) -> String {
        match self {
            Self::Folder(path) => key((0, path)),
            Self::File(path) => key((1, path)),
            Self::Hosted(remote) => key((2, remote.url())),
            Self::Pair(pair) => key((5, pair)),
        }
    }
}

fn key(parts: impl std::hash::Hash) -> String {
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    parts.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

// canonicalize() can return a verbatim drive path. File URLs and Git
// return ordinary drive paths, so the same file would look external.
// Keep the prefix where Windows actually needs it, including long paths.
#[cfg(windows)]
fn read_root<'de, D: serde::Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
    Ok(dunce::simplified(&PathBuf::deserialize(d)?).to_owned())
}

impl Location {
    // Updating the same review in place changes its checked-out commits,
    // but keeps the review, reading position and list entry.
    pub fn same_view(&self, other: &Self) -> bool {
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

    // Equal for locations with the same view.
    pub fn view_key(&self) -> String {
        match self {
            Self::Checkout { root, remote, .. } => key((3, root, remote.url())),
            Self::Local {
                root,
                comparison: Some(cmp),
            } => key((4, root, &cmp.base, &cmp.target)),
            _ => self.place().key(),
        }
    }

    pub fn worktree(root: PathBuf) -> Self {
        Self::local(root, Some(Compare::branch()))
    }

    pub fn local(root: PathBuf, comparison: Option<Compare>) -> Self {
        Self::Local { root, comparison }
    }
    pub fn file(file: PathBuf) -> Self {
        Self::File { file }
    }

    /// One commit in the same repository, compared with its first parent.
    pub fn commit(&self, id: &str) -> Option<Self> {
        if let Self::Remote { remote } = self {
            return Some(Self::Remote {
                remote: Remote {
                    project: remote.project.clone(),
                    target: Target::Commit(id.into()),
                },
            });
        }
        let root = self.root()?.to_owned();
        Some(Self::local(root, Some(Compare::commit(id.into()))))
    }

    /// The commit that this compares with its first parent.
    pub fn one_commit(&self) -> Option<&str> {
        match self {
            Self::Remote { remote } => match &remote.target {
                Target::Commit(id) => Some(id),
                _ => None,
            },
            _ => {
                let cmp = self.comparison()?;
                (cmp.base == crate::git::PARENT).then_some(&cmp.target)
            }
        }
    }

    pub fn place(&self) -> Place {
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => Place::Folder(root.clone()),
            Self::Remote { remote } => Place::Hosted(remote.clone()),
            Self::File { file } => Place::File(file.clone()),
            Self::Pair(pair) => Place::Pair(pair.clone()),
        }
    }
    // A file is read through its folder, which is never listed.
    pub fn root(&self) -> Option<&Path> {
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => Some(root),
            Self::File { file } => file.parent(),
            Self::Pair(pair) => Some(pair.root()),
            Self::Remote { .. } => None,
        }
    }
    pub fn comparison(&self) -> Option<&Compare> {
        match self {
            Self::Local { comparison, .. } => comparison.as_ref(),
            Self::Checkout { comparison, .. } => Some(comparison),
            _ => None,
        }
    }
    pub fn comparison_root(&self) -> Option<&Path> {
        match self {
            Self::Local {
                root,
                comparison: Some(_),
            } => Some(root),
            _ => None,
        }
    }

    // A comparison worth keeping in the menu.
    pub fn custom(&self) -> bool {
        self.comparison_root().is_some() && self.comparison().is_some_and(|c| !c.standard())
    }

    pub fn preview(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    pub fn remote(&self) -> Option<&Remote> {
        match self {
            Self::Remote { remote } | Self::Checkout { remote, .. } => Some(remote),
            _ => None,
        }
    }
    pub fn pair(&self) -> Option<&Pair> {
        match self {
            Self::Pair(pair) => Some(pair),
            _ => None,
        }
    }
    /// The other computer that has the files.
    pub fn host(&self) -> Option<&str> {
        let root = self.root()?;
        crate::host::split(root).map(|(host, _)| host)
    }

    /// The same with other paths, such as those of another computer.
    pub fn with_paths(&self, path: impl Fn(&Path) -> PathBuf) -> Self {
        let mut location = self.clone();
        match &mut location {
            Self::Local { root, .. } | Self::Checkout { root, .. } => *root = path(root),
            Self::File { file } => *file = path(file),
            Self::Pair(pair) => {
                for side in [&mut pair.before, &mut pair.after] {
                    if side != Path::new(crate::pair::ABSENT) {
                        *side = path(side);
                    }
                }
            }
            Self::Remote { .. } => {}
        }
        location
    }

    // The newer one of two files. Neither has a list beside it.
    pub fn single_file(&self) -> Option<&Path> {
        match self {
            Self::File { file } => Some(file),
            Self::Pair(pair) => pair.file(),
            _ => None,
        }
    }
    // Everything else opens straight from disk.
    pub fn scanned(&self) -> bool {
        self.comparison().is_some() || self.preview() || self.pair().is_some()
    }
    // Worth finding again in the recent places.
    pub fn listed(&self) -> bool {
        !matches!(self, Self::File { .. } | Self::Pair(_))
    }
    pub fn exists(&self) -> bool {
        match self {
            // Only a connection can tell.
            _ if self.host().is_some() => true,
            Self::File { file } => file.is_file(),
            Self::Pair(pair) => pair.missing().is_none(),
            Self::Local {
                root,
                comparison: Some(cmp),
            } => !git::gone(root) || git::outlives(root, cmp),
            _ => self.root().is_none_or(Path::is_dir),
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
    pub fn snapshot_only(&self) -> bool {
        self.comparison().is_some_and(Compare::snapshot_only)
            || self
                .remote()
                .is_some_and(|remote| matches!(remote.target, Target::Branch(_)))
    }
    pub fn name(&self) -> Cow<'_, str> {
        if let Some(host) = self.host() {
            let local = self.with_paths(|path| match crate::host::split(path) {
                Some((_, there)) => there.into(),
                None => path.to_owned(),
            });
            return format!("{} · {}", local.name(), crate::host::name(host)).into();
        }
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => root
                .file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy(),
            Self::Remote { remote } => remote.project.name().into(),
            Self::File { file } => file.file_name().unwrap_or_default().to_string_lossy(),
            Self::Pair(pair) => pair.names().join(" → ").into(),
        }
    }
    pub fn address(&self) -> Cow<'_, str> {
        match self {
            Self::Local { root, .. } | Self::Checkout { root, .. } => root.to_string_lossy(),
            Self::Remote { remote } => remote.project.url().into(),
            Self::File { file } => file.to_string_lossy(),
            Self::Pair(pair) => {
                format!("{}\n{}", pair.before.display(), pair.after.display()).into()
            }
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
            Self::Local { comparison, .. } => comparison
                .as_ref()
                .map_or_else(|| "Folder".to_owned(), Compare::label),
            Self::File { .. } => "File".into(),
            Self::Pair(_) => "Comparison".into(),
        }
    }
}
