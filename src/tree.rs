use crate::git::Snapshot;
use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
pub struct Tree {
    folders: BTreeMap<String, Tree>,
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
        for p in s.changes.keys().chain(
            s.files
                .iter()
                .filter(|p| all && !s.changes.contains_key(*p)),
        ) {
            if t.filtered && !p.to_lowercase().contains(&q) {
                continue;
            }
            let ch = s.changes.get(p);
            let mut node = &mut t;
            let mut parts = p.split('/').peekable();
            while let Some(part) = parts.next() {
                node.total += 1;
                node.changed += usize::from(ch.is_some());
                node.deferred += usize::from(ch.is_some_and(|c| c.deferred));
                if parts.peek().is_none() {
                    node.leaves.push(p.clone());
                    break;
                }
                let filtered = node.filtered;
                node = node.folders.entry(part.to_owned()).or_default();
                node.filtered = filtered;
            }
        }
        t.sort();
        t
    }
    fn sort(&mut self) {
        self.leaves.sort_unstable();
        for node in self.folders.values_mut() {
            node.sort();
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
                let (sub, next) = child.folders.first_key_value().unwrap();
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
        for p in &self.leaves {
            rows.push(Row {
                path: p.clone(),
                name: p.rsplit('/').next().unwrap().into(),
                indent,
                folder: false,
                open: false,
                count: 0,
                changed: 0,
            });
        }
    }
}
