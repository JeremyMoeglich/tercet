//! What a scan found, and what can be asked of it.
use super::{
    Automatic, Compare, Conflict, INDEX, diff, exists, paths, raw, run, use_index, worktree_index,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

pub const SYMLINK: u16 = 0o120000;
pub const GITLINK: u16 = 0o160000;

#[derive(Default, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Change {
    pub kind: char,
    #[serde(skip_serializing_if = "usual")]
    pub old: Option<String>,
    #[serde(skip_serializing_if = "usual")]
    pub modes: [u16; 2],
    #[serde(skip_serializing_if = "usual")]
    pub similarity: Option<u8>,
    // Full IDs of the Git objects in diff order. A missing side or a
    // working file has no object. Keep both IDs in one allocation. On another
    // computer this only tells the versions of a file apart.
    #[serde(skip_serializing_if = "usual")]
    pub blobs: Box<str>,
    #[serde(skip_serializing_if = "usual")]
    pub conflict: Option<Conflict>,
    #[serde(skip_serializing_if = "usual")]
    pub deferred: bool,
    // A repository that was never added to this one.
    #[serde(skip_serializing_if = "usual")]
    pub nested: bool,
}

fn usual<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Change {
    /// Whether it is another repository, not a file.
    pub fn repository(&self) -> bool {
        self.modes.contains(&GITLINK)
    }

    /// Whether its lines are counted, if it has any.
    pub fn countable(&self) -> bool {
        !self.deferred && self.conflict.is_none() && !self.repository()
    }

    /// Whether the file is what it was in another place.
    pub fn moved(&self) -> bool {
        self.similarity == Some(100) && self.modes[0] == self.modes[1]
    }

    /// The same change before it was committed. A file on disk has no object.
    pub fn uncommitted(mut self) -> Self {
        let old = self.blobs.split(' ').next().filter(|_| self.kind != 'A');
        self.blobs = old.unwrap_or_default().into();
        self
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
        self.kind != 'U' && !self.nested && !(hunk && (self.kind == 'T' || self.repository()))
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub plus: usize,
    pub minus: usize,
}
pub type Stats = HashMap<String, Counts>;

/// The older side of a comparison. A folder is read as it is on disk now and
/// belongs to no repository, so nothing about it can be asked of Git.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// How many more changes are on their way from another computer.
    pub coming: usize,
    pub files: Vec<String>,
    pub bulk: bool,
    // Only identical files were paired as renames.
    pub exact: bool,
    /// The files are too many to have been listed here.
    pub unlisted: bool,
    /// Which comparison and scan this is on the computer that has the files.
    pub there: Option<(u64, u64)>,
    pub statuses: BTreeMap<char, usize>,
    pub deferred: usize,
}

impl Snapshot {
    /// Whether Git gave up on comparing all added files with all removed ones.
    pub fn crowded(&self) -> bool {
        self.in_git() && super::kept::large(&self.changes)
    }

    /// How many files are changed, whether or not they have arrived here.
    pub fn total(&self) -> usize {
        self.changes.len() + self.coming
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
        if exists(&self.root, head, name) {
            return Ok(Some(name.into()));
        }
        if left == Some(head)
            && let Some(old) = self.changes.get(key).and_then(|c| c.old.clone())
        {
            return Ok(Some(old));
        }
        let indexed = rev == Some(INDEX) || exists(&self.root, INDEX, name);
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
            self.unlisted
                || self
                    .files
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
