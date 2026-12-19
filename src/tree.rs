use crate::git::{Change, Snapshot};
use std::collections::HashSet;

#[derive(Clone, Default)]
pub struct Filter {
    pub all: bool,
    pub query: String,
    pub kind: Option<char>,
    pub hide_deferred: bool,
    pub unreviewed: bool,
}

impl Filter {
    pub fn active(&self) -> bool {
        !self.query.trim().is_empty()
            || self.kind.is_some()
            || self.hide_deferred
            || self.unreviewed
    }

    pub fn clear(&mut self) {
        *self = Self {
            all: self.all,
            ..Self::default()
        };
    }

    fn matches(&self) -> impl Fn(&str, Option<&str>) -> bool {
        let terms: Vec<_> = self
            .query
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect();
        move |path, old| {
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

    pub fn build(&self, s: &Snapshot, reviewed: &HashSet<String>) -> Tree {
        let matches = self.matches();
        let mut tree = Tree {
            filtered: !self.query.trim().is_empty(),
            ..Tree::default()
        };
        let mut add = |path: &str, ch: Option<&Change>| {
            if self
                .kind
                .is_some_and(|kind| ch.is_none_or(|c| c.status() != kind))
                || (self.hide_deferred && ch.is_some_and(|c| c.deferred))
                || (self.unreviewed && (ch.is_none() || reviewed.contains(path)))
                || !matches(path, ch.and_then(|c| c.old.as_deref()))
            {
                return;
            }
            tree.insert(path, ch);
        };
        let include_unchanged = self.all && !self.unreviewed && self.kind.is_none();
        let mut files = if include_unchanged {
            s.files.iter()
        } else {
            [].iter()
        }
        .peekable();
        for (path, change) in &s.changes {
            while let Some(file) = files.next_if(|p| *p < path) {
                add(file, None);
            }
            files.next_if(|p| *p == path);
            add(path, Some(change));
        }
        for file in files {
            add(file, None);
        }
        tree.sort_folders();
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

#[derive(Default)]
pub struct Tree {
    folders: Vec<(String, Tree)>,
    leaves: Vec<String>,
    pub total: usize,
    filtered: bool,
    changed: usize,
    deferred: usize,
}

#[derive(Debug)]
pub struct Row {
    pub path: String,
    pub indent: usize,
    pub name: String,
    pub folder: bool,
    pub open: bool,
    pub count: usize,
    pub changed: usize,
}

impl Tree {
    fn insert(&mut self, path: &str, ch: Option<&Change>) {
        let mut node = self;
        let mut name = path;
        loop {
            node.total += 1;
            node.changed += usize::from(ch.is_some());
            node.deferred += usize::from(ch.is_some_and(|c| c.deferred));
            let Some((dir, rest)) = name.split_once('/') else {
                node.leaves.push(path.into());
                break;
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
            name = rest;
        }
    }
    fn sort_folders(&mut self) {
        // "a-b/" precedes "a/" in Git paths. Display "a" first.
        self.folders.sort_unstable_by(|a, b| a.0.cmp(&b.0));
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
            let Ok(i) = node
                .folders
                .binary_search_by(|(dir, _)| dir.as_str().cmp(name))
            else {
                return false;
            };
            node = &node.folders[i].1;
            if !node.is_open(full, expansion, all) {
                ancestors.push(full);
            }
        }
        if ancestors.is_empty()
            || node
                .leaves
                .binary_search_by(|p| p.as_str().cmp(path))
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
            while child.leaves.is_empty() && child.folders.len() == 1 {
                let (sub, next) = child.folders.first().unwrap();
                name.push('/');
                name.push_str(sub);
                child = next;
            }
            let path = format!("{parent}{name}");
            let open = child.is_open(&path, expansion, all);
            rows.push(Row {
                path: path.clone(),
                name,
                indent,
                folder: true,
                open,
                count: child.total,
                changed: child.changed,
            });
            if open {
                child.flatten(&format!("{path}/"), indent + 1, expansion, all, rows);
            }
        }
        for path in &self.leaves {
            rows.push(Row {
                path: path.clone(),
                name: path.rsplit('/').next().unwrap().into(),
                indent,
                folder: false,
                open: false,
                count: 0,
                changed: 0,
            });
        }
    }
}
