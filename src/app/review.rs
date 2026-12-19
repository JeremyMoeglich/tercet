use super::*;
use std::collections::VecDeque;

// A review is moved out of the window as a unit. Keep the rendered text,
// layout and navigation state together so a return doesn't need a worker
// round trip. Only the active review has a watcher and language servers.
pub(super) struct Review {
    pub root: PathBuf,
    pub cmp: Option<Compare>,
    pub s: Option<Arc<Snapshot>>,
    pub tree: Tree,
    pub filter: String,
    pub filtering: bool,
    pub reset_scroll: bool,
    pub collapsed: HashSet<String>,
    pub rows: Vec<tree::Row>,
    pub all: bool,
    pub toggled: HashSet<String>,
    pub stats: Stats,
    pub moves: crate::moves::Links,
    pub trees_list: Vec<Worktree>,
    pub current: Option<Hit>,
    pub doc: Option<Result<Document, String>>,
    pub view: View,
    pub file_mode: Mode,
    pub block: usize,
    pub pending: bool,
    pub history: Vec<Visit>,
    pub interpretations: BTreeMap<String, Options>,
    pub json_paths: BTreeMap<String, Vec<String>>,
    pub forward: Vec<Visit>,
}

impl Review {
    pub fn new(root: PathBuf, cmp: Option<Compare>) -> Self {
        Self {
            root,
            cmp,
            s: None,
            tree: Default::default(),
            filter: String::new(),
            filtering: false,
            reset_scroll: true,
            collapsed: HashSet::new(),
            rows: vec![],
            all: false,
            toggled: HashSet::new(),
            stats: Default::default(),
            moves: Default::default(),
            trees_list: vec![],
            current: None,
            doc: None,
            file_mode: Mode::Compare,
            block: 0,
            view: View {
                fraction: 0.5,
                split_fraction: 0.5,
                wrap: true,
                minimap: true,
                ..Default::default()
            },
            history: vec![],
            interpretations: BTreeMap::new(),
            json_paths: BTreeMap::new(),
            forward: vec![],
            pending: false,
        }
    }

    fn suspend(&mut self) {
        self.view.find.close();
        self.view.hover = None;
        self.view.paging = Default::default();
        self.view.landing = None;
        self.view.turn = 0;
        if let Some(selection) = &mut self.view.selection {
            selection.dragging = false;
        }
        // Never pin streaming books, temporary files, GPU resources or
        // unbounded JSON trees in the background.
        if !matches!(&self.doc, Some(Ok(Document::Text(t))) if t.cacheable()) {
            self.doc = None;
            self.view.gutter = None;
            self.view.layouts = Default::default();
            self.view.overview = Default::default();
            self.view.selection = None;
        }
    }

    fn paths(&self) -> usize {
        self.s
            .as_ref()
            .map_or(0, |s| s.files.len() + s.changes.len())
    }
}

#[derive(Default)]
pub(super) struct Recent(VecDeque<Review>);

impl Recent {
    pub fn switch(&mut self, current: &mut Review, root: PathBuf, cmp: Option<Compare>) {
        let project = root != current.root;
        let mut next = self
            .0
            .iter()
            .position(|r| r.root == root)
            .and_then(|i| self.0.remove(i))
            .unwrap_or_else(|| {
                // A cold project's saved comparison is resolved on the Git worker.
                let mut next = Review::new(root, cmp);
                next.all = current.all;
                next.view.split = current.view.split;
                next
            });
        next.view.wrap = current.view.wrap;
        next.view.minimap = current.view.minimap;
        next.view.fraction = current.view.fraction;
        next.view.split_fraction = current.view.split_fraction;
        next.view.wipe = current.view.wipe;
        if !project {
            next.interpretations = std::mem::take(&mut current.interpretations);
            next.json_paths = std::mem::take(&mut current.json_paths);
            next.trees_list = std::mem::take(&mut current.trees_list);
        }
        let mut old = std::mem::replace(current, next);
        const MAX_PATHS: usize = 500_000;
        if project && old.s.is_some() && old.paths() <= MAX_PATHS {
            old.suspend();
            self.0.push_front(old);
            // Bound both the number of open documents and the combined
            // size of repository listings, even with mass imports.
            while self.0.len() > 5 || self.0.iter().map(Review::paths).sum::<usize>() > MAX_PATHS {
                self.0.pop_back();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Text, selection::Selection};

    fn review(root: &str) -> Review {
        let mut r = Review::new(
            root.into(),
            Some(Compare {
                base: "refs/heads/main".into(),
                target: String::new(),
            }),
        );
        let s = Arc::new(Snapshot {
            root: root.into(),
            left: "base".into(),
            right: None,
            branch: "topic".into(),
            files: vec!["src/main.rs".into()],
            changes: Default::default(),
            bulk: false,
        });
        r.all = true;
        r.filter = "main".into();
        r.tree = Tree::build(&s, r.all, &r.filter);
        r.rows = r.tree.rows(&r.collapsed, r.all);
        r.s = Some(s);
        r.current = Some(Hit::file("src/main.rs"));
        r
    }

    #[test]
    fn switch_restores_the_rendered_review_before_git_responds() {
        let mut recent = Recent::default();
        let mut active = review("first");
        let text = Arc::new(Text::new("one", "two", "rs"));
        active.doc = Some(Ok(Document::Text(text.clone())));
        active.view.selection = Some(Selection::caret(0, None, (1, 2)));
        active.view.anchor.row = 1;
        active.view.split = true;
        let snapshot = active.s.clone().unwrap();
        recent.switch(&mut active, "second".into(), None);
        assert!(active.s.is_none() && active.rows.is_empty() && active.doc.is_none());
        assert!(active.filter.is_empty());
        active.view.wrap = false;
        recent.switch(&mut active, "first".into(), None);
        assert!(Arc::ptr_eq(active.s.as_ref().unwrap(), &snapshot));
        assert!(matches!(active.doc, Some(Ok(Document::Text(t))) if Arc::ptr_eq(&text, &t)));
        assert_eq!(active.current.unwrap().path, "src/main.rs");
        assert_eq!(active.rows[1].path, "src/main.rs");
        assert_eq!(active.filter, "main");
        assert_eq!(active.view.top(), 1);
        assert_eq!(active.view.selection.unwrap().head, (1, 2));
        assert!(active.view.split && !active.view.wrap);
        assert!(recent.0.is_empty());
    }

    #[test]
    fn bounded_recency_and_range_changes() {
        let mut recent = Recent::default();
        let mut active = review("0");
        for i in 1..=6 {
            let name = i.to_string();
            recent.switch(&mut active, name.clone().into(), None);
            active = review(&name);
        }
        assert_eq!(recent.0.len(), 5);
        assert_eq!(recent.0.back().unwrap().root, Path::new("1"));
        recent.switch(&mut active, "1".into(), None);
        assert!(active.s.is_some());
        let next = Compare {
            base: "HEAD~3".into(),
            target: "HEAD".into(),
        };
        recent.switch(&mut active, "1".into(), Some(next.clone()));
        assert_eq!(active.cmp, Some(next));
        assert!(active.s.is_none() && active.current.is_none());
        assert!(recent.0.iter().all(|r| r.root != Path::new("1")));
    }
}
