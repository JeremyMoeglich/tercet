use super::*;
use std::collections::VecDeque;

// A live file can change while its watcher is suspended. Keep only the
// metadata needed to recheck marks on return. No review data is persisted.
#[derive(PartialEq)]
pub(super) struct Stamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

fn stamp(s: &Snapshot, path: &str) -> std::io::Result<Option<Stamp>> {
    if s.right.is_some() || s.changes[path].kind == 'D' {
        return Ok(None);
    }
    let meta = std::fs::symlink_metadata(s.root.join(crate::files::relative(path)))?;
    Ok(Some(Stamp {
        len: meta.len(),
        modified: meta.modified()?,
        #[cfg(unix)]
        changed: {
            use std::os::unix::fs::MetadataExt;
            (meta.ctime(), meta.ctime_nsec())
        },
    }))
}

// A jump survives a refresh, but a sidebar press while loading must
// prevent the destination from taking keyboard focus back.
pub(super) struct Arrival {
    pub jump: Jump,
    pub focus: bool,
    pub from: Option<crate::track::Reading>,
}

impl From<Jump> for Arrival {
    fn from(jump: Jump) -> Self {
        Self {
            jump,
            focus: true,
            from: None,
        }
    }
}

// A review is moved out of the window as a unit. Keep the rendered text,
// layout and navigation state together so a return doesn't need a worker
// round trip. Only the active review has a watcher and language servers.
pub(super) struct Review {
    pub location: Location,
    pub inspection: Option<log::Inspection>,
    pub tracking: checkout::Tracking,
    pub default_branch: Option<String>,
    pub s: Option<Arc<Snapshot>>,
    // The last completed check belongs to this comparison, including
    // while it is suspended, being retried or shown alongside disk files.
    pub issue: Option<(crate::jobs::Issue, String)>,
    pub tree: Tree,
    pub disk_warning: Option<String>,
    pub search: results::Search,
    pub filter: tree::Filter,
    pub reviewed: BTreeMap<String, Option<Stamp>>,
    pub reveal: bool,
    pub scroll_to: Option<usize>,
    pub filtering: bool,
    pub reset_scroll: bool,
    pub expansions: [tree::Expansion; 3],
    pub rows: Vec<tree::Row>,

    pub stats: Arc<Stats>,
    pub moves: Option<crate::moves::Links>,
    pub current: Option<Hit>,
    // Following a definition or search result need not move the review.
    pub via_result: bool,
    pub doc: Option<Document>,
    pub view: View,
    pub file_mode: Mode,
    pub block: usize,
    pub pending: Option<Arrival>,
    pub history: visit::History,
    pub bookmark: Option<Arc<Bookmark>>,
    pub archive: archive::Place,
    pub archives: crate::pages::archive::Stack,
    pub forward: visit::History,
}

impl Location {
    pub(super) fn file_labels(&self, hit: Option<&Hit>, s: Option<&Snapshot>) -> [&str; 2] {
        if hit.is_some_and(|h| h.external) {
            ["Read-only"; 2]
        } else if hit.is_some_and(|h| h.in_comparison(s)) {
            self.side_labels()
        } else {
            ["On disk"; 2]
        }
    }

    pub(super) fn side_labels(&self) -> [&str; 2] {
        use crate::git::{INDEX, PARENT, ref_label as short};
        if let Some(remote) = self.remote() {
            return match remote.target {
                crate::remote::Target::Review(_) => ["Base", "Head"],
                crate::remote::Target::Commit(_) => ["First parent", "Commit"],
                crate::remote::Target::Branch(_) => ["Base", "Snapshot"],
            };
        }
        let Some(cmp) = self.comparison() else {
            return ["Base", "On disk"];
        };
        // Keep version controls compact even for generated branch names.
        let before = match cmp.base.as_str() {
            "" => "Base",
            branch if crate::git::branch_ref(branch) => "Branch point",
            name if short(name).len() <= 16 => short(name),
            _ => "Before",
        };
        let after = match cmp.target.as_str() {
            INDEX => "Staged",
            "" => "Working tree",
            _ if cmp.snapshot_only() => "Snapshot",
            _ if cmp.base == PARENT => "Commit",
            name if short(name).len() <= 16 => short(name),
            _ => "After",
        };
        if before == after {
            ["Before", "After"]
        } else {
            [before, after]
        }
    }
}

impl Review {
    pub fn new(location: Location) -> Self {
        let all = !location.empty() && !location.has_comparison();
        Self {
            location,
            inspection: None,
            tracking: Default::default(),
            default_branch: None,
            s: None,
            issue: None,
            tree: Default::default(),
            disk_warning: None,
            search: Default::default(),
            filter: tree::Filter {
                all,
                ..Default::default()
            },
            reviewed: Default::default(),
            reveal: false,
            scroll_to: None,
            filtering: false,
            reset_scroll: true,
            expansions: Default::default(),
            rows: vec![],

            stats: Default::default(),
            moves: Default::default(),
            current: None,
            via_result: false,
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
            history: Default::default(),
            bookmark: None,
            archive: Default::default(),
            archives: Vec::new(),
            forward: Default::default(),
            pending: None,
        }
    }

    // Inspecting a commit is a stop inside the project. Its original
    // comparison is still the one to show and remember in Recent.
    pub fn origin(&self) -> &Location {
        self.inspection
            .as_ref()
            .map_or(&self.location, |i| &i.original)
    }

    // Counts finish with the scan. Move detection runs independently
    // and may still be pending when the reader switches away.
    pub fn preview_complete(&self) -> bool {
        self.tracking.next.is_some() && self.moves.is_some()
    }

    // The full listing follows the right endpoint. A revision never
    // silently falls back to files in the surrounding checkout.
    pub fn snapshot(&self) -> bool {
        self.location.remote().is_some() || self.location.comparison().is_some_and(|c| !c.live())
    }

    pub fn disk_list(&self) -> bool {
        self.filter.all && !self.snapshot()
    }

    pub fn leave_text(&mut self) {
        self.view.release_cursor();
        if let Some(arrival) = &mut self.pending {
            arrival.focus = false;
        }
    }

    pub fn files(&self, disk: bool) -> Option<crate::files::Files> {
        if disk {
            if self.location.empty() || self.snapshot() {
                return None;
            }
            Some(crate::files::Files::Folder(self.location.root()?.into()))
        } else {
            self.s.clone().map(crate::files::Files::Comparison)
        }
    }

    pub fn disk(&self) -> bool {
        self.current.as_ref().is_some_and(|h| h.disk)
    }

    pub fn in_comparison(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|h| h.in_comparison(self.s.as_deref()))
    }

    pub fn change(&self) -> Option<&crate::git::Change> {
        self.current.as_ref()?.change(self.s.as_deref())
    }

    // A caret, selection or Find result identifies a side. Simply scrolling
    // past a deletion must not switch subsequent actions to the old version.
    pub fn active_base(&self) -> bool {
        self.view.mode == Mode::Previous
            || self.view.mode == Mode::Compare
                && matches!(&self.doc, Some(Document::Text(t)) if self.view.active_side(t) == Some(0))
    }

    pub fn file_labels(&self) -> [&str; 2] {
        self.location
            .file_labels(self.current.as_ref(), self.s.as_deref())
    }

    pub fn only(&self) -> Option<Mode> {
        self.only_for(self.current.as_ref()?)
    }

    pub fn only_for(&self, hit: &Hit) -> Option<Mode> {
        let change = hit.change(self.s.as_deref());
        if self.location.snapshot_only() || (hit.disk && change.is_none()) {
            Some(Mode::Current)
        } else {
            change.and_then(|c| Mode::only(c.kind))
        }
    }

    pub fn mark(&mut self, path: &str, advance: bool) -> std::io::Result<()> {
        let Some(s) = &self.s else { return Ok(()) };
        if s.changes.contains_key(path) && (advance || self.reviewed.remove(path).is_none()) {
            self.reviewed.insert(path.to_owned(), stamp(s, path)?);
        }
        Ok(())
    }

    pub fn update_marks(&mut self, s: &Snapshot, changes: &crate::watch::Changes) -> bool {
        let Some(old) = &self.s else { return false };
        let count = self.reviewed.len();
        self.reviewed.retain(|p, mark| {
            let Some(change) = s.changes.get(p) else {
                return false;
            };
            // The raw change includes both object IDs, names and modes.
            // A live file also depends on the worktree.
            if old.changes.get(p) != Some(change) {
                return false;
            }
            if s.right.is_some() {
                return !change.unmerged;
            }
            if old.branch != s.branch || (change.unmerged && old.left != s.left) {
                return false;
            }
            match changes {
                crate::watch::Changes::All => stamp(s, p).is_ok_and(|now| now == *mark),
                _ => !changes.touches(&s.root.join(crate::files::relative(p))),
            }
        });
        self.reviewed.len() != count
    }

    fn suspend(&mut self) {
        self.archives.clear();
        self.view.find.close();
        self.view.hover = None;
        self.view.paging = Default::default();
        // Keep a visible selection across a round trip, but never
        // reactivate Select All or an offscreen edit in a cached file.
        if let Some(Document::Text(t)) = &self.doc
            && t.editable
            && self.view.selection.is_some()
            && self.view.visible_caret(t) == crate::track::Caret::None
        {
            self.view.clear_selection();
        } else if let Some(selection) = &mut self.view.selection
            && selection.kind == SelectionKind::Dragging
        {
            selection.kind = SelectionKind::Active;
        }
        // Disk results are rebuilt from the filesystem on return.
        if self.disk_list() {
            self.tree = Default::default();
            self.rows = vec![];
        }
        if self.search.disk {
            self.search.changed();
        }
        if let Some(arrival) = &mut self.pending {
            arrival.from = None;
        }
        // Never pin streaming books, temporary files, GPU resources or
        // unbounded JSON trees in the background.
        if !matches!(&self.doc, Some(Document::Text(t)) if !t.file_info.member && t.cacheable()) {
            self.doc = None;
            self.view.gutter = None;
            self.view.layouts = Default::default();
            self.view.overview = Default::default();
            self.view.selection = None;
            self.view.occurrences = Default::default();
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
    pub fn iter(&self) -> impl Iterator<Item = &Review> {
        self.0.iter()
    }

    // Ctrl+W can reopen the working comparison of a different worktree.
    // Carry that worktree's own history over, including its last range.
    pub fn leave_comparison(&mut self, location: &Location) -> visit::History {
        if let Some(r) = self.0.iter_mut().find(|r| r.origin() == location) {
            r.leave_comparison()
        } else {
            Review::new(location.clone()).leave_comparison()
        }
    }

    pub fn forget(&mut self, scope: &scopes::Scope) {
        self.0.retain(|r| !scope.matches(r));
    }

    pub fn switch(&mut self, current: &mut Review, location: Location, how: &Switch) {
        if current.inspection.is_none() && current.location.same_scope(&location) {
            current.location = location;
            return;
        }
        // A temporary inspection starts at the requested line, even when
        // this commit already has its own saved reading position.
        let prior = if matches!(how, Switch::Inspect) {
            None
        } else {
            self.0
                .iter()
                .position(|r| match &r.inspection {
                    None => r.location.same_scope(&location),
                    Some(i) => matches!(how, Switch::Recent) && i.original == location,
                })
                .and_then(|i| self.0.remove(i))
        };
        let mut next = if let Some(mut prior) = prior {
            if prior.inspection.is_none() {
                prior.location = location;
            }
            prior
        } else {
            let mut next = Review::new(location);
            next.view.split = current.view.split;
            next
        };
        next.view.wrap = current.view.wrap;
        next.view.whitespace = current.view.whitespace;
        next.view.minimap = current.view.minimap;
        next.view.fraction = current.view.fraction;
        next.view.split_fraction = current.view.split_fraction;
        next.view.wipe = current.view.wipe;
        next.view.background = current.view.background;
        let mut old = std::mem::replace(current, next);
        const MAX_PATHS: usize = 500_000;
        // A temporary commit belongs to its original review. Only
        // park it when leaving that review for a different scope.
        let keep = old.inspection.is_none()
            || matches!(how, Switch::Open | Switch::Recent | Switch::Preview(_))
                && !old.origin().same_scope(&current.location);
        if keep
            && !old.location.empty()
            && (old.location.folder() || old.s.is_some() || old.current.is_some())
        {
            // Empty folders and projects too large to keep rendered still
            // participate in this window's Ctrl+Tab order.
            if old.paths() > MAX_PATHS {
                old = Review::new(old.origin().clone());
            } else {
                old.suspend();
            }
            self.0.retain(|r| {
                r.inspection.is_some() != old.inspection.is_some()
                    || !r.origin().same_scope(old.origin())
            });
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
        let mut r = Review::new(Location::local(
            root.into(),
            Some(Compare {
                base: "refs/heads/main".into(),
                target: String::new(),
            }),
        ));
        let s = Arc::new(Snapshot {
            root: root.into(),
            left: "base".into(),
            right: None,
            branch: "topic".into(),
            files: vec!["src/main.rs".into()],
            changes: BTreeMap::from([(
                "src/main.rs".into(),
                crate::git::Change {
                    kind: 'M',
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        r.filter.query = "main".into();
        r.tree = r.filter.build(&s, &Default::default(), &r.stats);
        r.rows = r.tree.rows(&r.expansions[1], r.filter.all);
        r.s = Some(s);
        r.current = Some(Hit::file("src/main.rs"));
        r
    }

    #[test]
    fn switch_restores_the_rendered_review_before_git_responds() {
        let mut recent = Recent::default();
        let mut active = review("first");
        let text = Arc::new(Text::new("one", "two", "rs"));
        active.doc = Some(Document::Text(text.clone()));
        active.view.selection = Some(Selection::caret(0, None, (1, 2)));
        active.view.anchor.row = 1;
        active.view.split = true;
        let snapshot = active.s.clone().unwrap();
        recent.switch(
            &mut active,
            Location::local("second".into(), None),
            &Switch::Open,
        );
        assert!(active.s.is_none() && active.rows.is_empty() && active.doc.is_none());
        assert!(!active.filter.active());
        active.view.wrap = false;
        recent.switch(&mut active, review("first").location, &Switch::Open);
        assert!(Arc::ptr_eq(active.s.as_ref().unwrap(), &snapshot));
        assert!(matches!(active.doc, Some(Document::Text(t)) if Arc::ptr_eq(&text, &t)));
        assert_eq!(active.current.unwrap().path, "src/main.rs");
        assert_eq!(active.rows[1].path.as_ref(), "src/main.rs");
        assert_eq!(active.filter.query, "main");
        assert_eq!(active.view.top(), 1);
        assert_eq!(active.view.selection.unwrap().head, (1, 2));
        assert!(active.view.split && !active.view.wrap);
        assert_eq!(
            recent.iter().map(Review::origin).collect::<Vec<_>>(),
            [&Location::local("second".into(), None)]
        );
    }

    #[test]
    fn two_ranges_in_one_worktree_restore_independent_views() {
        let mut active = review("repo");
        let live = active.location.clone();
        let commit = Some(Compare {
            base: "HEAD~".into(),
            target: "HEAD".into(),
        });
        let mut recent = Recent::default();
        recent.switch(
            &mut active,
            Location::local("repo".into(), commit.clone()),
            &Switch::Open,
        );
        assert!(active.current.is_none());
        active.s = review("repo").s;
        active.filter.query = "tests".into();
        recent.switch(&mut active, live, &Switch::Open);
        assert_eq!(active.filter.query, "main");
        recent.switch(
            &mut active,
            Location::local("repo".into(), commit),
            &Switch::Open,
        );
        assert_eq!(active.filter.query, "tests");
    }

    #[test]
    fn bounded_recency_and_range_changes() {
        let mut recent = Recent::default();
        let mut active = review("0");
        for i in 1..=6 {
            let name = i.to_string();
            recent.switch(
                &mut active,
                Location::local(name.clone().into(), None),
                &Switch::Open,
            );
            active = review(&name);
        }
        assert_eq!(recent.0.len(), 5);
        assert_eq!(
            recent.0.back().unwrap().location.root(),
            Some(Path::new("1"))
        );
        recent.switch(&mut active, review("1").location, &Switch::Open);
        assert!(active.s.is_some());
        let next = Compare {
            base: "HEAD~3".into(),
            target: "HEAD".into(),
        };
        recent.switch(
            &mut active,
            Location::local("1".into(), Some(next.clone())),
            &Switch::Compare,
        );
        assert_eq!(active.location.comparison(), Some(&next));
        assert!(active.s.is_none() && active.current.is_none());
        assert!(
            recent
                .0
                .iter()
                .any(|r| r.location.root() == Some(Path::new("1")))
        );
    }
}
