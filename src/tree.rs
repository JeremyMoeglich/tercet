use crate::git::{Counts, Snapshot, Stats};
use crate::{
    language::Purpose,
    overlap::Remaining,
    repeats::{Group, Repeats},
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    #[default]
    Folders,
    Paths,
    Size,
}

// The largest changes to code first. Files with no usable counts go last.
pub fn by_size(path: &str, lines: Option<usize>) -> impl Ord + use<> {
    let size = lines.map(|n| (Purpose::of(path), Reverse(n)));
    (size.is_none(), size)
}

#[derive(Clone, Default)]
pub struct Filter {
    pub all: bool,
    pub query: String,
    pub kind: Option<char>,
    pub hide_deferred: bool,
    pub unreviewed: bool,
}

// The text a reader types to narrow a list of paths.
pub struct PathFilter {
    // A rooted prefix is literal, even if a folder name contains
    // commas or begins with an exclamation mark.
    prefix: Option<String>,
    // Each with whether a path must contain it.
    terms: Vec<(bool, String)>,
}

impl PathFilter {
    pub fn new(query: &str) -> Self {
        Self {
            prefix: query.strip_prefix("./").map(String::from),
            terms: query
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .map(crate::words::term)
                .collect(),
        }
    }

    pub fn matches(&self, path: &str, old: Option<&str>) -> bool {
        if let Some(prefix) = &self.prefix {
            return path.starts_with(prefix);
        }
        if self.terms.is_empty() {
            return true;
        }
        let name = path.to_lowercase();
        let old = old.map(str::to_lowercase);
        self.terms.iter().all(|(wanted, term)| {
            let found = name.contains(term) || old.as_ref().is_some_and(|p| p.contains(term));
            found == *wanted
        })
    }

    // The folder a rooted filter stays inside.
    pub fn folder(&self) -> &str {
        let prefix = self.prefix.as_deref().unwrap_or_default();
        prefix.rsplit_once('/').map_or("", |(dir, _)| dir)
    }

    // Whether anything inside a folder can match. Its path ends in a slash.
    pub fn enters(&self, dir: &str) -> bool {
        if let Some(prefix) = &self.prefix {
            return dir.starts_with(prefix) || prefix.starts_with(dir);
        }
        let name = dir.to_lowercase();
        (self.terms.iter()).all(|(wanted, term)| *wanted || !name.contains(term))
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

    pub fn build(
        &self,
        s: &Snapshot,
        reviewed: &HashSet<String>,
        remaining: &Remaining,
        repeats: &Repeats,
        order: Order,
    ) -> Tree {
        let mut root = Folder::default();
        let mut groups = vec![vec![]; repeats.0.len()];
        let mut hidden = Hidden::default();
        let filter = PathFilter::new(&self.query);
        if self.all {
            for path in &s.files {
                if filter.matches(path, None) {
                    root.insert(path, false, false);
                }
            }
        } else {
            for (path, ch) in &s.changes {
                if !filter.matches(path, ch.old.as_deref()) {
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
                } else if let Some(i) = repeats.group(path) {
                    groups[i].push(path.as_str().into());
                } else if order == Order::Folders {
                    root.insert(path, ch.deferred, false);
                } else {
                    root.files.push(path.as_str().into());
                }
            }
        }
        let filtered = !self.query.trim().is_empty();
        let mut tree = root.finish(Listed {
            unfold: filtered,
            fold_found: self.all && filter.prefix.is_none(),
            sort: self.all || order == Order::Folders,
            near: self.all && filtered,
        });
        tree.hidden = hidden;
        if self.all {
            return tree;
        }
        tree.order = order;
        if order == Order::Size && !remaining.is_empty() {
            // Ties keep path order.
            tree.files
                .sort_by_cached_key(|p| by_size(p, remaining.get(p.as_ref()).copied()));
        }
        for (group, mut files) in repeats.0.iter().zip(groups) {
            if !files.is_empty() {
                let start = tree.files.len();
                tree.files.append(&mut files);
                tree.groups.push((group.clone(), start..tree.files.len()));
            }
        }
        tree
    }

    pub fn folder(
        &self,
        root: &std::path::Path,
        folds: &Expansion,
        cancel: impl Fn() -> bool,
        visit: impl FnMut(&std::path::Path),
        found: impl FnMut(&[Item]),
    ) -> Tree {
        self.arrange(self.read(root, folds, usize::MAX, cancel, visit, found))
    }

    /// What is in the unfolded folders, or in all of them for a filter. That
    /// can take long, so it hands over what it has on the way, beginning at the
    /// top.
    pub fn read(
        &self,
        root: &std::path::Path,
        folds: &Expansion,
        limit: usize,
        cancel: impl Fn() -> bool,
        mut visit: impl FnMut(&std::path::Path),
        mut found: impl FnMut(&[Item]),
    ) -> Found {
        use crate::files::{self, Walk};
        let filter = PathFilter::new(&self.query);
        let filtered = !self.query.trim().is_empty();
        let mut items: Vec<Item> = vec![];
        let mut full = false;
        visit(root);
        let mut look = |path: &str, ty: std::fs::FileType, file: &std::path::Path| {
            if filtered {
                found(&items);
            }
            full = items.len() >= limit;
            if full {
                return Walk::Stop;
            }
            let link = ty.is_symlink().then(|| file.read_link().ok()).flatten();
            let directory = ty.is_dir() || link.is_some() && file.is_dir();
            let slash = if directory { "/" } else { "" };
            let name = format!("{path}{slash}");
            if filter.matches(&name, None) {
                items.push(Item {
                    path: path.to_owned(),
                    folder: directory,
                    link: link.as_ref().map(|link| link.to_string_lossy().into()),
                });
            }
            if link.is_some()
                || !directory
                || (!filtered && !folds.is_open(path, false))
                || !filter.enters(&name)
            {
                return Walk::Skip;
            }
            visit(file);
            Walk::Descend
        };
        let warning = if filtered {
            files::walk_levels(root, cancel, &mut look)
        } else {
            files::walk(root, cancel, &mut look)
        };
        let full = full.then(|| cut_short(limit));
        Found {
            items,
            warning: warning.or(full),
        }
    }

    /// The same for the sorted files of a version.
    pub fn look(&self, files: &[String], folds: &Expansion, limit: usize) -> Found {
        let filter = PathFilter::new(&self.query);
        let filtered = !self.query.trim().is_empty();
        let mut items = vec![];
        let mut rest = files;
        while let Some(path) = rest.first() {
            if items.len() >= limit {
                break;
            }
            let mut folders = path.match_indices('/').map(|(end, _)| &path[..=end]);
            let closed =
                folders.find(|dir| !filtered && !folds.is_open(&dir[..dir.len() - 1], false));
            let (path, taken) = match closed {
                Some(dir) => (
                    dir.trim_end_matches('/'),
                    rest.partition_point(|path| path.starts_with(dir)),
                ),
                None => (path.as_str(), 1),
            };
            if closed.is_some() || filter.matches(path, None) {
                items.push(Item {
                    path: path.to_owned(),
                    folder: closed.is_some(),
                    link: None,
                });
            }
            rest = &rest[taken..];
        }
        Found {
            items,
            warning: (!rest.is_empty()).then(|| cut_short(limit)),
        }
    }

    pub fn arrange(&self, mut found: Found) -> Tree {
        // What belongs to a folder can have been found at any time.
        (found.items).sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
        let mut listing = Folder::default();
        let mut links = HashMap::new();
        for Item { path, folder, link } in found.items {
            listing.insert(&path, false, folder);
            links.extend(link.map(|link| (path, link)));
        }
        // The order of Git and of native names can differ from the displayed
        // one, which the binary searches in reveal() rely on.
        let filtered = !self.query.trim().is_empty();
        let mut tree = listing.finish(Listed {
            unfold: filtered,
            fold_found: PathFilter::new(&self.query).prefix.is_none(),
            sort: true,
            near: filtered,
        });
        tree.warning = found.warning;
        tree.links = links;
        tree
    }
}

fn cut_short(limit: usize) -> String {
    format!("Only the first {limit} files are listed")
}

/// What a look into some folders found, in that order.
#[derive(Default)]
pub struct Found {
    pub items: Vec<Item>,
    pub warning: Option<String>,
}

#[derive(Clone)]
pub struct Item {
    pub path: String,
    /// Also for a link to one.
    pub folder: bool,
    /// Where a symbolic link leads.
    pub link: Option<Arc<str>>,
}

/// When to show what was found so far. Each time takes longer with more of it,
/// and the search has to go on.
pub struct Pace {
    shown: usize,
    next: Instant,
}

impl Pace {
    pub fn new() -> Self {
        // The top folder is read by then.
        Self {
            shown: 0,
            next: Instant::now() + Duration::from_millis(30),
        }
    }

    pub fn show(&mut self, found: usize, show: impl FnOnce(usize)) {
        if found == self.shown {
            return;
        }
        let start = Instant::now();
        if start < self.next {
            return;
        }
        show(self.shown);
        self.shown = found;
        let pause = (start.elapsed() * 10).max(Duration::from_millis(100));
        self.next = Instant::now() + pause;
    }

    pub fn shown(&self) -> usize {
        self.shown
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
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
#[derive(Clone, Copy, Default)]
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
    // Where the symbolic links in a folder on disk lead.
    links: HashMap<String, Arc<str>>,
    root: Folder<Range<usize>>,
    // Files that only repeat an edit follow all the others, in any order.
    groups: Vec<(Arc<Group>, Range<usize>)>,
    pub order: Order,
}

// Gather names in the order Git or the filesystem supplies them. The
// finished tree has just one list in display order, even inside folds.
#[derive(Default)]
struct Folder<T = Vec<Arc<str>>> {
    folders: Vec<(String, Folder<T>)>,
    files: T,
    // Once it is finished, how many folders come before these files, and where
    // the files of all of it start.
    before: usize,
    first: usize,
    // How many levels down the nearest match is. In one that matches itself,
    // everything does.
    near: usize,
    total: usize,
    deferred: usize,
    unfolded: bool,
}

#[derive(Debug)]
pub struct Row {
    pub path: Arc<str>,
    pub indent: usize,
    prefix: usize,
    pub ignored: bool,
    // Also true for a group of repeated edits, which folds the same way.
    pub folder: bool,
    pub group: Option<Arc<Group>>,
    pub open: bool,
    // Where a symbolic link leads. One to a folder has no rows inside.
    pub link: Option<Arc<str>>,
    // The files of the tree that this row stands for, listed or folded.
    pub files: Range<usize>,
}

impl Row {
    fn file(files: &[Arc<str>], i: usize, prefix: usize, indent: usize) -> Self {
        Self {
            path: files[i].clone(),
            prefix,
            indent,
            ignored: false,
            folder: false,
            group: None,
            open: false,
            link: None,
            files: i..i + 1,
        }
    }

    pub fn name(&self) -> &str {
        &self.path[self.prefix..]
    }
}

/// How a finished tree is listed.
struct Listed {
    /// Folders are unfolded, as for a filter.
    unfold: bool,
    /// But not one that was looked for by its name. All of it would hide what
    /// else was found.
    fold_found: bool,
    sort: bool,
    /// What is near the top comes first.
    near: bool,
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
                let new = Folder {
                    near: usize::MAX,
                    ..Folder::default()
                };
                node.folders.push((dir.into(), new));
            }
            node = &mut node.folders.last_mut().unwrap().1;
            if rest.is_empty() {
                node.near = 0;
                break;
            }
            name = rest;
        }
    }

    fn finish(mut self, order: Listed) -> Tree {
        let mut files = Vec::with_capacity(self.total);
        if order.near {
            self.measure();
        }
        let root = self.collect(&mut files, &order);
        Tree {
            files,
            root,
            ..Tree::default()
        }
    }

    fn measure(&mut self) {
        let folders = self.folders.iter_mut().map(|(_, folder)| {
            folder.measure();
            folder.near.saturating_add(1)
        });
        let files = if self.files.is_empty() { usize::MAX } else { 1 };
        self.near = self.near.min(folders.min().unwrap_or(files).min(files));
    }

    // A search goes down level by level. Listed by how far down they are, later
    // matches come after those that are on screen.
    fn collect(mut self, out: &mut Vec<Arc<str>>, order: &Listed) -> Folder<Range<usize>> {
        if order.sort {
            // "a-b/" precedes "a/" in Git paths. Display "a" first.
            self.folders.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            self.files.sort_unstable();
        }
        let mut before = self.folders.len();
        if order.near {
            self.folders.sort_by_key(|(_, folder)| folder.near);
            before = self.folders.partition_point(|(_, folder)| folder.near == 0);
        }
        let first = out.len();
        let after = self.folders.split_off(before);
        let collect = |folders: Vec<(String, Folder)>, out: &mut Vec<Arc<str>>| -> Vec<_> {
            let folders = folders.into_iter();
            let folders = folders.map(|(dir, child)| (dir, child.collect(out, order)));
            folders.collect()
        };
        let mut folders = collect(self.folders, out);
        let start = out.len();
        if out.capacity() == 0 {
            // A flat listing can keep its allocation.
            *out = self.files;
        } else {
            out.append(&mut self.files);
        }
        let files = start..out.len();
        folders.extend(collect(after, out));
        Folder {
            folders,
            files,
            before,
            first,
            near: self.near,
            total: out.len() - first,
            deferred: self.deferred,
            unfolded: order.unfold && !(order.fold_found && self.near == 0),
        }
    }
}

impl Tree {
    pub fn has_folders(&self) -> bool {
        !self.root.folders.is_empty()
    }

    pub fn position(&self, path: &str) -> Option<usize> {
        if self.order == Order::Size {
            return self.files.iter().position(|p| p.as_ref() == path);
        }
        let node = match path.rsplit_once('/') {
            Some((dir, _)) if self.has_folders() => {
                dir.split('/').try_fold(&self.root, Folder::child)
            }
            _ => Some(&self.root),
        };
        let search = |r: &Range<usize>| {
            let i = self.files[r.clone()].binary_search_by(|p| p.as_ref().cmp(path));
            Some(r.start + i.ok()?)
        };
        node.and_then(|n| search(&n.files))
            .or_else(|| self.groups.iter().find_map(|(_, r)| search(r)))
    }

    /// The listed files that repeat the same edit as this one.
    pub fn repeated(&self, path: &str) -> Option<(&Group, &[Arc<str>])> {
        self.groups.iter().find_map(|(group, r)| {
            let files = &self.files[r.clone()];
            let found = files.binary_search_by(|p| p.as_ref().cmp(path));
            found.ok().map(|_| (group.as_ref(), files))
        })
    }

    // Only the hovered folder needs a summary.
    pub fn counts(&self, row: &Row, stats: &Stats) -> (usize, Counts) {
        let mut totals = Counts::default();
        let mut files = 0;
        for path in &self.files[row.files.clone()] {
            if let Some(c) = stats.get(path.as_ref()) {
                files += 1;
                totals.plus += c.plus;
                totals.minus += c.minus;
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
        if !self.links.is_empty() {
            for row in &mut rows {
                row.link = self.links.get(row.path.as_ref()).cloned();
                row.open &= row.link.is_none();
            }
        }
        for (group, files) in &self.groups {
            // No path contains a null.
            let path = format!("\0{}", group.names.join(", "));
            let open = expansion.is_open(&path, self.root.unfolded);
            rows.push(Row {
                path: path.into(),
                prefix: 1,
                indent: 0,
                ignored: false,
                folder: true,
                group: Some(group.clone()),
                open,
                link: None,
                files: files.clone(),
            });
            if open {
                rows.extend(files.clone().map(|i| Row::file(&self.files, i, 0, 1)));
            }
        }
        rows
    }
}
impl Folder<Range<usize>> {
    fn child(&self, name: &str) -> Option<&Self> {
        // Those after the files aren't in the order of their names.
        let (named, rest) = self.folders.split_at(self.before);
        match named.binary_search_by(|(dir, _)| dir.as_str().cmp(name)) {
            Ok(i) => Some(&named[i].1),
            Err(_) => Some(&rest.iter().find(|(dir, _)| dir == name)?.1),
        }
    }

    fn is_open(&self, path: &str, expansion: &Expansion, all: bool) -> bool {
        expansion.is_open(
            path,
            self.unfolded || (!all && self.total <= 200 && self.deferred < self.total),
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
        let own = |rows: &mut Vec<Row>| {
            rows.extend(
                self.files
                    .clone()
                    .map(|i| Row::file(files, i, parent.len(), indent)),
            );
        };
        for (i, (dir, child)) in self.folders.iter().enumerate() {
            if i == self.before {
                own(rows);
            }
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
                group: None,
                open,
                link: None,
                files: child.first..child.first + child.total,
            });
            if open {
                child.flatten(files, &format!("{path}/"), indent + 1, expansion, all, rows);
            }
        }
        if self.before == self.folders.len() {
            own(rows);
        }
    }
}

#[test]
fn repeated_edits_are_listed_last_and_stay_folded() {
    let mut s = Snapshot::default();
    let modified = crate::git::Change {
        kind: 'M',
        ..Default::default()
    };
    let mut files = vec![];
    for path in ["a/1", "a/2", "b/3", "b/4", "z/own"] {
        s.changes.insert(path.into(), modified.clone());
    }
    for path in s.changes.keys().filter(|p| *p != "z/own") {
        let sides: [&[u8]; 2] = [b"old_name", b"new_name"];
        files.push(crate::repeats::File::new(path, &modified, sides, None));
    }
    let repeats = Repeats::find(&files, &crate::repeats::Repeated::new(&files));
    for order in [Order::Folders, Order::Paths, Order::Size] {
        let tree = Filter::default().build(
            &s,
            &Default::default(),
            &Default::default(),
            &repeats,
            order,
        );
        let listed: Vec<_> = tree.files.iter().map(AsRef::as_ref).collect();
        assert_eq!(listed, ["z/own", "a/1", "a/2", "b/3", "b/4"]);
        assert_eq!(tree.position("b/3"), Some(3));
        let mut folds = Expansion::default();
        let rows = tree.rows(&folds, false);
        let last = rows.last().unwrap();
        assert_eq!((last.name(), &last.files), ("old_name → new_name", &(1..5)));
        folds.toggle(last.path.to_string());
        assert_eq!(tree.rows(&folds, false).len(), rows.len() + 4);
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
    let mut remaining = Remaining::default();
    for (path, lines) in files {
        s.changes.insert(path.into(), Default::default());
        if let Some(lines) = lines {
            remaining.insert(path.into(), lines);
        }
    }
    let tree = Filter::default().build(
        &s,
        &Default::default(),
        &remaining,
        &Default::default(),
        Order::Size,
    );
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

#[test]
fn looking_into_folders_lists_what_the_whole_list_would() {
    // In Git's order, a folder comes after a name that goes on with a dash.
    let files = ["a-b/x", "a.txt", "a/b/c", "a/b/d", "a/e", "a/z/y", "b"];
    let s = Snapshot {
        files: files.map(str::to_owned).into(),
        ..Default::default()
    };
    let mut filter = Filter {
        all: true,
        ..Default::default()
    };
    let rows = |tree: &Tree, folds: &Expansion| -> Vec<_> {
        let rows = tree.rows(folds, true).into_iter();
        rows.map(|row| (row.path.to_string(), row.folder, row.open))
            .collect()
    };
    for (query, open) in [
        ("", vec![]),
        ("", vec!["a"]),
        ("", vec!["a", "a/b"]),
        ("y", vec![]),
    ] {
        filter.query = query.into();
        let mut folds = Expansion::default();
        open.iter().for_each(|path| folds.toggle(path.to_string()));
        let whole = filter.build(
            &s,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            Order::default(),
        );
        let looked = filter.arrange(filter.look(&s.files, &folds, 10));
        assert_eq!(
            rows(&looked, &folds),
            rows(&whole, &folds),
            "{query} {open:?}"
        );
    }
    let cut = filter.look(&s.files, &Expansion::default(), 0);
    assert!(cut.items.is_empty() && cut.warning.is_some());
}
