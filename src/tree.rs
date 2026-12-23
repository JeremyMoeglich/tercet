use crate::git::{Change, Counts, Snapshot, Stats};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Folders,
    Paths,
    Size,
}

#[derive(Clone, Default)]
pub struct Filter {
    pub all: bool,
    pub order: Order,
    pub query: String,
    pub kind: Option<char>,
    pub hide_deferred: bool,
    pub unreviewed: bool,
}

pub fn path_filter(query: &str) -> impl Fn(&str, Option<&str>) -> bool + use<> {
    // A rooted prefix is literal, even if a folder name contains
    // commas or begins with an exclamation mark.
    let prefix = query.strip_prefix("./").map(String::from);
    let terms: Vec<_> = query
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    move |path, old| {
        if let Some(prefix) = prefix.as_deref() {
            return path.starts_with(prefix);
        }
        if terms.is_empty() {
            return true;
        }
        let name = path.to_lowercase();
        let old = old.map(str::to_lowercase);
        terms.iter().all(|term| {
            let needle = term.strip_prefix('!').filter(|s| !s.is_empty());
            let s = needle.unwrap_or(term);
            let found = name.contains(s) || old.as_ref().is_some_and(|p| p.contains(s));
            found != needle.is_some()
        })
    }
}

impl Filter {
    // Text follows the reader between lists. The change filters apply
    // only in Changes, even when the file on screen is still a diff.
    pub fn active(&self) -> bool {
        !self.query.trim().is_empty() || self.restricts_changes()
    }

    pub fn restricts_changes(&self) -> bool {
        !self.all && (self.kind.is_some() || self.hide_deferred || self.unreviewed)
    }

    pub fn hides_reviewed(&self) -> bool {
        !self.all && self.unreviewed
    }

    pub fn clear(&mut self) {
        self.query.clear();
        if !self.all {
            self.kind = None;
            self.hide_deferred = false;
            self.unreviewed = false;
        }
    }

    pub fn matches(&self) -> impl Fn(&str, Option<&str>) -> bool {
        path_filter(&self.query)
    }

    fn matching<'a>(&'a self, s: &'a Snapshot) -> impl Iterator<Item = (&'a String, &'a Change)> {
        let matches = self.matches();
        s.changes
            .iter()
            .filter(move |(path, ch)| matches(path, ch.old.as_deref()))
    }

    fn excluded(&self, ch: &Change) -> (bool, bool) {
        (
            self.kind.is_some_and(|kind| ch.status() != kind),
            self.hide_deferred && ch.deferred,
        )
    }

    pub fn changes<'a>(
        &'a self,
        s: &'a Snapshot,
    ) -> impl Iterator<Item = (&'a String, &'a Change)> {
        self.matching(s)
            .filter(|(_, ch)| self.excluded(ch) == (false, false))
    }

    pub fn build(&self, s: &Snapshot, reviewed: &HashSet<String>, stats: &Stats) -> Tree {
        let mut tree = Tree {
            filtered: !self.query.trim().is_empty(),
            ..Tree::default()
        };
        if self.all {
            let matches = self.matches();
            for path in &s.files {
                if matches(path, None) {
                    tree.insert(path, None, false);
                }
            }
            tree.sort_folders();
            return tree;
        }
        for (path, ch) in self.matching(s) {
            let (kind, generated) = self.excluded(ch);
            let marked = self.unreviewed && reviewed.contains(path);
            if kind || generated || marked {
                let hidden = &mut tree.hidden;
                hidden.count += 1;
                hidden.kind |= kind;
                hidden.generated |= generated;
                hidden.reviewed |= marked;
                continue;
            }
            if self.order == Order::Folders {
                tree.insert(path, Some(ch), false);
            } else {
                tree.leaves.push(path.as_str().into());
                tree.total += 1;
            }
        }
        match self.order {
            Order::Folders => tree.sort_folders(),
            Order::Size => tree.largest_first(stats),
            Order::Paths => {}
        }
        tree
    }

    pub fn folder(
        &self,
        root: &std::path::Path,
        folds: &Expansion,
        cancel: impl Fn() -> bool,
        mut visit: impl FnMut(&std::path::Path),
    ) -> Tree {
        use crate::files::{self, Walk};
        let matches = self.matches();
        let filtered = !self.query.trim().is_empty();
        let mut tree = Tree {
            filtered,
            ..Default::default()
        };
        let mut escaped = false;
        let prefix = self.query.strip_prefix("./");
        visit(root);
        tree.warning = files::walk(root, cancel, |path, ty, file| {
            let directory = ty.is_dir();
            let matched = matches(path, None);
            if matched || (directory && prefix.and_then(|p| p.strip_suffix('/')) == Some(path)) {
                escaped |= path.contains('\\');
                tree.insert(path, None, directory);
            }
            if !directory || (!filtered && !folds.is_open(path, false)) {
                return Walk::Skip;
            }
            if let Some(prefix) = prefix
                && !matched
                && !prefix
                    .strip_prefix(path)
                    .is_some_and(|s| s.starts_with('/'))
            {
                return Walk::Skip;
            }
            visit(file);
            Walk::Descend
        });
        // Native byte order can differ from the escaped display order
        // used by the binary searches in reveal().
        if escaped {
            tree.sort_folders();
        }
        tree
    }
}

#[derive(Default, Clone)]
pub struct Expansion {
    pub open: Option<bool>,
    toggled: HashSet<String>,
}

impl Expansion {
    pub fn is_open(&self, path: &str, default: bool) -> bool {
        self.open.unwrap_or(default) ^ self.toggled.contains(path)
    }
    pub fn expand_to(&mut self, path: &str) -> bool {
        let mut changed = false;
        for (end, _) in path.match_indices('/') {
            let dir = &path[..end];
            if !self.is_open(dir, false) {
                self.toggle(dir.to_owned());
                changed = true;
            }
        }
        changed
    }

    pub fn set_all(&mut self, open: bool) {
        self.open = Some(open);
        self.toggled.clear();
    }
    pub fn toggle(&mut self, path: String) {
        if !self.toggled.remove(&path) {
            self.toggled.insert(path);
        }
    }
}

// Keep the reasons for missing matches with the filtered result. The UI
// can show those files without clearing unrelated choices or the query.
#[derive(Default)]
pub struct Hidden {
    pub count: u32,
    pub reviewed: bool,
    pub generated: bool,
    pub kind: bool,
}

#[derive(Default)]
pub struct Tree {
    pub hidden: Hidden,
    folders: Vec<(String, Tree)>,
    leaves: Vec<Arc<str>>,
    pub total: usize,
    pub warning: Option<String>,
    filtered: bool,
    deferred: usize,
}

#[derive(Debug)]
pub struct Row {
    pub path: Arc<str>,
    pub indent: usize,
    prefix: usize,
    pub ignored: bool,
    pub folder: bool,
    pub open: bool,
    pub count: usize,
}

impl Row {
    pub fn name(&self) -> &str {
        &self.path[self.prefix..]
    }
}

impl Tree {
    pub fn has_folders(&self) -> bool {
        !self.folders.is_empty()
    }

    // A flat listing starts in lexicographic path order. Keep that order
    // for ties, including files with no usable line counts.
    fn largest_first(&mut self, stats: &Stats) {
        if !stats.is_empty() {
            self.leaves.sort_by_cached_key(|p| {
                std::cmp::Reverse(stats.get(p.as_ref()).map(|c| c.plus + c.minus))
            });
        }
    }

    fn child(&self, name: &str) -> Option<&Self> {
        let i = self
            .folders
            .binary_search_by(|(dir, _)| dir.as_str().cmp(name))
            .ok()?;
        Some(&self.folders[i].1)
    }

    // Only the hovered folder needs a summary. Reuse the filtered tree,
    // including the files in collapsed children.
    pub fn counts(&self, folder: &str, stats: &Stats) -> (usize, Counts) {
        let mut totals = Counts::default();
        let mut files = 0;
        if !stats.is_empty()
            && let Some(node) = folder.split('/').try_fold(self, Self::child)
        {
            node.visit(&mut |path| {
                if let Some(c) = stats.get(path) {
                    files += 1;
                    totals.plus += c.plus;
                    totals.minus += c.minus;
                }
            });
        }
        (files, totals)
    }

    fn insert(&mut self, path: &str, ch: Option<&Change>, directory: bool) {
        let mut node = self;
        let mut name = path;
        loop {
            node.total += usize::from(!directory);
            node.deferred += usize::from(ch.is_some_and(|c| c.deferred));
            let (dir, rest) = match name.split_once('/') {
                Some(parts) => parts,
                None if directory => (name, ""),
                None => {
                    node.leaves.push(path.into());
                    break;
                }
            };
            // All paths under a directory are contiguous. Only the last
            // child can match, with one allocation per directory name.
            if node.folders.last().is_none_or(|(last, _)| last != dir) {
                node.folders.push((
                    dir.into(),
                    Tree {
                        filtered: node.filtered,
                        ..Default::default()
                    },
                ));
            }
            node = &mut node.folders.last_mut().unwrap().1;
            if rest.is_empty() {
                break;
            }
            name = rest;
        }
    }
    fn sort_folders(&mut self) {
        // "a-b/" precedes "a/" in Git paths. Display "a" first.
        self.folders.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        self.leaves.sort_unstable();
        for (_, child) in &mut self.folders {
            child.sort_folders();
        }
    }
    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a str)) {
        for (_, folder) in &self.folders {
            folder.visit(f);
        }
        for file in &self.leaves {
            f(file);
        }
    }
    pub fn contains(&self, path: &str) -> bool {
        // A flat listing can also be ordered by change size.
        if self.folders.is_empty() {
            return self.leaves.iter().any(|p| p.as_ref() == path);
        }
        let node = match path.rsplit_once('/') {
            Some((dir, _)) => dir.split('/').try_fold(self, Self::child),
            None => Some(self),
        };
        node.is_some_and(|n| n.leaves.binary_search_by(|p| p.as_ref().cmp(path)).is_ok())
    }

    fn is_open(&self, path: &str, expansion: &Expansion, all: bool) -> bool {
        expansion.is_open(
            path,
            self.filtered || (!all && self.total <= 200 && self.deferred < self.total),
        )
    }
    // Only expand ancestors of a matching file. Compressed folders are
    // keyed by the last directory in the chain, just like ordinary rows.
    pub fn reveal(&self, path: &str, expansion: &mut Expansion, all: bool) -> bool {
        let mut node = self;
        let mut ancestors = vec![];
        for (end, _) in path.match_indices('/') {
            let full = &path[..end];
            let name = full.rsplit('/').next().unwrap();
            let Some(child) = node.child(name) else {
                return false;
            };
            node = child;
            if !node.is_open(full, expansion, all) {
                ancestors.push(full);
            }
        }
        if ancestors.is_empty()
            || node
                .leaves
                .binary_search_by(|p| p.as_ref().cmp(path))
                .is_err()
        {
            return false;
        }
        for dir in ancestors {
            expansion.toggle(dir.to_owned());
        }
        true
    }
    pub fn rows(&self, expansion: &Expansion, all: bool) -> Vec<Row> {
        let mut rows = vec![];
        self.flatten("", 0, expansion, all, &mut rows);
        rows
    }
    fn flatten(
        &self,
        parent: &str,
        indent: usize,
        expansion: &Expansion,
        all: bool,
        rows: &mut Vec<Row>,
    ) {
        for (dir, child) in &self.folders {
            let mut name = dir.clone();
            let mut child = child;
            while !all && child.leaves.is_empty() && child.folders.len() == 1 {
                let (sub, next) = child.folders.first().unwrap();
                name.push('/');
                name.push_str(sub);
                child = next;
            }
            let path = format!("{parent}{name}");
            let open = child.is_open(&path, expansion, all);
            rows.push(Row {
                path: path.as_str().into(),
                prefix: parent.len(),
                indent,
                ignored: false,
                folder: true,
                open,
                count: child.total,
            });
            if open {
                child.flatten(&format!("{path}/"), indent + 1, expansion, all, rows);
            }
        }
        for path in &self.leaves {
            rows.push(Row {
                path: path.clone(),
                prefix: parent.len(),
                indent,
                ignored: false,
                folder: false,
                open: false,
                count: 0,
            });
        }
    }
}
