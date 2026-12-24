use crate::git::{Counts, Snapshot, Stats};
use crate::language::Purpose;
use std::{cmp::Reverse, collections::HashSet, ops::Range, sync::Arc};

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

    pub fn build(&self, s: &Snapshot, reviewed: &HashSet<String>, stats: &Stats) -> Tree {
        let mut root = Folder::default();
        let mut hidden = Hidden::default();
        let matches = self.matches();
        if self.all {
            for path in &s.files {
                if matches(path, None) {
                    root.insert(path, false, false);
                }
            }
        } else {
            for (path, ch) in &s.changes {
                if !matches(path, ch.old.as_deref()) {
                    continue;
                }
                let kind = self.kind.is_some_and(|kind| ch.status() != kind);
                let generated = self.hide_deferred && ch.deferred;
                let marked = self.unreviewed && reviewed.contains(path);
                if kind || generated || marked {
                    hidden.count += 1;
                    hidden.kind |= kind;
                    hidden.generated |= generated;
                    hidden.reviewed |= marked;
                } else if self.order == Order::Folders {
                    root.insert(path, ch.deferred, false);
                } else {
                    root.files.push(path.as_str().into());
                }
            }
        }
        let mut tree = root.finish(
            !self.query.trim().is_empty(),
            self.all || self.order == Order::Folders,
        );
        tree.hidden = hidden;
        if !self.all && self.order == Order::Size && !stats.is_empty() {
            // Files with no usable counts go last. Ties keep path order.
            tree.size_order = true;
            tree.files.sort_by_cached_key(|p| {
                let size = stats.get(p.as_ref()).map(|c| c.plus + c.minus);
                (size.is_none(), size.map(|n| (Purpose::of(p), Reverse(n))))
            });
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
        let mut listing = Folder::default();
        let mut escaped = false;
        let prefix = self.query.strip_prefix("./");
        visit(root);
        let warning = files::walk(root, cancel, |path, ty, file| {
            let directory = ty.is_dir();
            let matched = matches(path, None);
            if matched || (directory && prefix.and_then(|p| p.strip_suffix('/')) == Some(path)) {
                escaped |= path.contains('\\');
                listing.insert(path, false, directory);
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
        let mut tree = listing.finish(filtered, escaped);
        tree.warning = warning;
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
    pub warning: Option<String>,
    pub files: Vec<Arc<str>>,
    root: Folder<Range<usize>>,
    size_order: bool,
}

// Gather names in the order Git or the filesystem supplies them. The
// finished tree has just one list in display order, even inside folds.
#[derive(Default)]
struct Folder<T = Vec<Arc<str>>> {
    folders: Vec<(String, Folder<T>)>,
    files: T,
    total: usize,
    deferred: usize,
    filtered: bool,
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

impl Folder {
    fn insert(&mut self, path: &str, deferred: bool, directory: bool) {
        let mut node = self;
        let mut name = path;
        loop {
            node.total += usize::from(!directory);
            node.deferred += usize::from(deferred);
            let (dir, rest) = match name.split_once('/') {
                Some(parts) => parts,
                None if directory => (name, ""),
                None => {
                    node.files.push(path.into());
                    break;
                }
            };
            // All paths under a directory are contiguous. Only the last
            // child can match, with one allocation per directory name.
            if node.folders.last().is_none_or(|(last, _)| last != dir) {
                node.folders.push((dir.into(), Folder::default()));
            }
            node = &mut node.folders.last_mut().unwrap().1;
            if rest.is_empty() {
                break;
            }
            name = rest;
        }
    }

    fn finish(self, filtered: bool, sort: bool) -> Tree {
        let mut files = Vec::with_capacity(self.total);
        let root = self.collect(&mut files, filtered, sort);
        Tree {
            files,
            root,
            ..Tree::default()
        }
    }

    fn collect(
        mut self,
        out: &mut Vec<Arc<str>>,
        filtered: bool,
        sort: bool,
    ) -> Folder<Range<usize>> {
        if sort {
            // "a-b/" precedes "a/" in Git paths. Display "a" first.
            self.folders.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            self.files.sort_unstable();
        }
        let first = out.len();
        let folders = self
            .folders
            .into_iter()
            .map(|(dir, child)| (dir, child.collect(out, filtered, sort)))
            .collect();
        let start = out.len();
        if out.capacity() == 0 {
            // A flat listing can keep its allocation.
            *out = self.files;
        } else {
            out.append(&mut self.files);
        }
        Folder {
            folders,
            files: start..out.len(),
            total: out.len() - first,
            deferred: self.deferred,
            filtered,
        }
    }
}

impl Tree {
    pub fn has_folders(&self) -> bool {
        !self.root.folders.is_empty()
    }

    pub fn position(&self, path: &str) -> Option<usize> {
        if self.size_order {
            return self.files.iter().position(|p| p.as_ref() == path);
        }
        let node = match path.rsplit_once('/') {
            Some((dir, _)) if self.has_folders() => {
                dir.split('/').try_fold(&self.root, Folder::child)?
            }
            _ => &self.root,
        };
        self.files[node.files.clone()]
            .binary_search_by(|p| p.as_ref().cmp(path))
            .ok()
            .map(|i| node.files.start + i)
    }
    // Only the hovered folder needs a summary. Reuse the filtered tree,
    // including the files in collapsed children.
    pub fn counts(&self, folder: &str, stats: &Stats) -> (usize, Counts) {
        let mut totals = Counts::default();
        let mut files = 0;
        if !stats.is_empty()
            && let Some(node) = folder.split('/').try_fold(&self.root, Folder::child)
        {
            for path in &self.files[node.files.end - node.total..node.files.end] {
                if let Some(c) = stats.get(path.as_ref()) {
                    files += 1;
                    totals.plus += c.plus;
                    totals.minus += c.minus;
                }
            }
        }
        (files, totals)
    }

    // Only expand ancestors of a matching file. Compressed folders are
    // keyed by the last directory in the chain, just like ordinary rows.
    pub fn reveal(&self, path: &str, expansion: &mut Expansion, all: bool) -> bool {
        let mut node = &self.root;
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
            || self.files[node.files.clone()]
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
        self.root
            .flatten(&self.files, "", 0, expansion, all, &mut rows);
        rows
    }
}
impl Folder<Range<usize>> {
    fn child(&self, name: &str) -> Option<&Self> {
        let i = self
            .folders
            .binary_search_by(|(dir, _)| dir.as_str().cmp(name))
            .ok()?;
        Some(&self.folders[i].1)
    }

    fn is_open(&self, path: &str, expansion: &Expansion, all: bool) -> bool {
        expansion.is_open(
            path,
            self.filtered || (!all && self.total <= 200 && self.deferred < self.total),
        )
    }
    fn flatten(
        &self,
        files: &[Arc<str>],
        parent: &str,
        indent: usize,
        expansion: &Expansion,
        all: bool,
        rows: &mut Vec<Row>,
    ) {
        for (dir, child) in &self.folders {
            let mut name = dir.clone();
            let mut child = child;
            while !all && child.files.is_empty() && child.folders.len() == 1 {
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
                child.flatten(files, &format!("{path}/"), indent + 1, expansion, all, rows);
            }
        }
        for path in &files[self.files.clone()] {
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

#[test]
fn largest_first_lists_the_code_before_its_tests_and_data() {
    let files = [
        (".gitignore", Some(2)),
        ("Cargo.lock", Some(900)),
        ("app/main.rs", Some(1)),
        ("app/main.test.ts", Some(80)),
        ("app/view.wgsl", Some(40)),
        ("logo.rs", None),
        ("src/parse_tests.rs", Some(300)),
        ("tests/fixtures/big.json", Some(5000)),
        ("tests/walk.rs", Some(90)),
    ];
    let mut s = Snapshot::default();
    let mut stats = Stats::default();
    for (path, plus) in files {
        s.changes.insert(path.into(), Default::default());
        if let Some(plus) = plus {
            stats.insert(path.into(), Counts { plus, minus: 0 });
        }
    }
    let filter = Filter {
        order: Order::Size,
        ..Default::default()
    };
    let tree = filter.build(&s, &Default::default(), &stats);
    let listed: Vec<_> = tree.files.iter().map(AsRef::as_ref).collect();
    assert_eq!(
        listed,
        [
            "app/view.wgsl",
            "app/main.rs",
            "src/parse_tests.rs",
            "tests/walk.rs",
            "app/main.test.ts",
            "tests/fixtures/big.json",
            "Cargo.lock",
            ".gitignore",
            "logo.rs",
        ]
    );
}
