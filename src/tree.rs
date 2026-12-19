use crate::git::{Change, Snapshot};
use std::collections::HashSet;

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
    pub fn build(s: &Snapshot, all: bool, query: &str) -> Self {
        let q = query.trim().to_lowercase();
        let mut t = Tree {
            filtered: !q.is_empty(),
            ..Tree::default()
        };
        // Both inputs are sorted. Merge them once, including deletions
        // absent from the target and counting changed paths only once.
        let mut files = if all { s.files.iter() } else { [].iter() }.peekable();
        for (path, change) in &s.changes {
            while let Some(file) = files.next_if(|p| *p < path) {
                t.insert(file, None, &q);
            }
            files.next_if(|p| *p == path);
            t.insert(path, Some(change), &q);
        }
        for file in files {
            t.insert(file, None, &q);
        }
        t.sort_folders();
        t
    }
    fn insert(&mut self, path: &str, ch: Option<&Change>, query: &str) {
        if self.filtered && !path.to_lowercase().contains(query) {
            return;
        }
        let mut node = self;
        let mut name = path;
        loop {
            node.total += 1;
            node.changed += usize::from(ch.is_some());
            node.deferred += usize::from(ch.is_some_and(|c| c.deferred));
            let Some((dir, rest)) = name.split_once('/') else {
                node.leaves.push(name.into());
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
    pub fn rows(&self, toggled: &HashSet<String>, all: bool) -> Vec<Row> {
        let mut rows = vec![];
        self.flatten("", 0, toggled, all, &mut rows);
        rows
    }
    fn flatten(
        &self,
        parent: &str,
        indent: usize,
        toggled: &HashSet<String>,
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
            let open = (self.filtered
                || (!all && child.total <= 200 && child.deferred < child.total))
                ^ toggled.contains(&path);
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
                child.flatten(&format!("{path}/"), indent + 1, toggled, all, rows);
            }
        }
        for name in &self.leaves {
            rows.push(Row {
                path: format!("{parent}{name}"),
                name: name.clone(),
                indent,
                folder: false,
                open: false,
                count: 0,
                changed: 0,
            });
        }
    }
}
