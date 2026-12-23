//! Persist only the scope's inputs, its pin and the order of the list.
use super::*;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;

mod menu;

const RECENT: usize = 30;

pub(super) enum Switch {
    Open,
    Recent,
    Inspect,
    Compare,
    Preview(crate::remote::Preview),
}

fn config() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet")
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Scope {
    #[serde(flatten)]
    location: Location,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
}

impl Scope {
    pub fn new(location: Location) -> Self {
        Self {
            location,
            pinned: false,
        }
    }
    pub fn matches(&self, review: &Review) -> bool {
        self.location.same_scope(review.origin())
    }
    fn same(&self, other: &Self) -> bool {
        self.location.same_scope(&other.location)
    }
}

#[derive(Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Scopes(Vec<Scope>);

impl Scopes {
    fn read(dir: &Path) -> Result<Self> {
        fn read<T: serde::de::DeserializeOwned>(path: PathBuf) -> Result<Option<T>> {
            match fs::read(path) {
                Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        }

        if let Some(list) = read(dir.join("scopes.json"))? {
            return Ok(list);
        }
        // Import both pre-scope lists only when the new list is absent.
        let recent: Vec<PathBuf> = read(dir.join("recent.json"))?.unwrap_or_default();
        let mut ranges: BTreeMap<PathBuf, Compare> =
            read(dir.join("reviews.json"))?.unwrap_or_default();
        let mut list = Vec::new();
        for root in recent {
            let comparison = ranges.remove(&root);
            list.push(Scope::new(Location::local(root, comparison)));
        }
        list.extend(
            ranges
                .into_iter()
                .map(|(root, cmp)| Scope::new(Location::local(root, Some(cmp)))),
        );
        Ok(Self(list))
    }

    pub fn load() -> Self {
        Self::read(&config()).unwrap_or_default()
    }

    // Merge with other windows' latest choices instead of writing the
    // whole list we loaded at startup. Never overwrite unreadable settings.
    fn update(&mut self, f: impl FnOnce(&mut Vec<Scope>)) -> Result<()> {
        let dir = config();
        fs::create_dir_all(&dir)?;
        // The atomic rename changes the file itself. Lock a stable, empty
        // neighbor for the full read/modify/write across windows.
        let lock = fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("scopes.lock"))?;
        lock.lock()?;
        let mut latest = Self::read(&dir)?;
        let before = latest.0.clone();
        f(&mut latest.0);
        let path = dir.join("scopes.json");
        if latest.0 != before || !path.exists() {
            let file = tempfile::NamedTempFile::new_in(&dir)?;
            std::io::Write::write_all(&mut file.as_file(), &serde_json::to_vec_pretty(&latest)?)?;
            file.persist(path)?;
        }
        *self = latest;
        Ok(())
    }

    fn comparisons<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a Compare> {
        self.0
            .iter()
            .filter(move |s| s.location.comparison_root() == Some(root))
            .filter_map(|s| s.location.comparison())
    }

    fn activate(list: &mut Vec<Scope>, mut scope: Scope, requested: &Location) {
        // The worker can qualify "main" as "refs/heads/main". Keep the pin
        // from the latest list even if another window set it during the scan.
        list.retain(|entry| {
            if entry.same(&scope) || &entry.location == requested {
                scope.pinned |= entry.pinned;
                false
            } else {
                true
            }
        });
        list.insert(0, scope);
        Self::trim(list, requested);
    }

    fn trim(list: &mut Vec<Scope>, active: &Location) {
        let mut count = 0;
        // Only consolidate the worktree just opened. Other projects may
        // still have distinct saved comparisons from an earlier version.
        let mut seen = false;
        list.retain(|s| {
            if s.pinned {
                return true;
            }
            if let Some(root) = active.comparison_root()
                && s.location.comparison_root() == Some(root)
                && std::mem::replace(&mut seen, true)
            {
                return false;
            }
            count += 1;
            count <= RECENT
        });
    }

    // A worktree opened from its branch can replace the one unpinned
    // comparison on disk. Keep that comparison a Back step away.
    fn displaced(&self, location: &Location) -> Option<&Location> {
        let root = location.comparison_root()?;
        if self.0.iter().any(|s| &s.location == location) {
            return None;
        }
        self.0
            .iter()
            .find(|s| !s.pinned && s.location.comparison_root() == Some(root))
            .map(|s| &s.location)
    }

    pub fn projects(&self) -> impl Iterator<Item = &crate::remote::Project> {
        self.0
            .iter()
            .filter_map(|s| Some(&s.location.remote()?.project))
    }

    pub fn checked_out(&self, tree: &Worktree) -> Option<&Location> {
        if tree.attached {
            return None;
        }
        self.0.iter().map(|s| &s.location).find(|loc| {
            matches!(loc, Location::Checkout{root,comparison,..}
            if root==&tree.root && comparison.target==tree.head)
        })
    }

    pub fn checkouts(&self) -> Vec<(PathBuf, String)> {
        self.0
            .iter()
            .filter_map(|s| match &s.location {
                Location::Checkout {
                    root, comparison, ..
                } => Some((root.clone(), comparison.target.clone())),
                _ => None,
            })
            .collect()
    }
    pub fn pinned(&self, review: &Review) -> bool {
        self.0.iter().any(|s| s.matches(review) && s.pinned)
    }
}

pub fn remembered(root: PathBuf) -> Location {
    let scopes = Scopes::load();
    // Opening a directory follows Git. Opening a saved review explicitly
    // can still inspect its original commits after the checkout has moved.
    if let Some(loc @ Location::Checkout { comparison, .. }) = scopes
        .0
        .iter()
        .map(|s| &s.location)
        .find(|l| l.root() == Some(&root) && l.comparison().is_some())
        && let Some(head) = crate::git::detached_head(&root)
        && head == comparison.target
    {
        return loc.clone();
    }
    let comparison = scopes
        .comparisons(&root)
        .next()
        .cloned()
        .unwrap_or_else(Compare::branch);
    Location::local(root, Some(comparison))
}

impl App {
    // Save a scope only after the folder or comparison opened successfully.
    pub(super) fn activate_scope(&mut self) {
        let Some(requested) = self.scope_pending.take() else {
            return;
        };
        let scope = Scope::new(self.review.origin().clone());
        if let Err(e) = self
            .scopes
            .update(|list| Scopes::activate(list, scope, &requested))
        {
            self.warn(format!("Could not save project list · {e}"));
        }
    }

    pub(super) fn on_disk(&mut self, ctx: &Context) {
        let Some(root) = self.review.location.root().map(Path::to_owned) else {
            return;
        };
        let file = self.review.visit().filter(|_| {
            !self
                .review
                .change()
                .is_some_and(|c| c.modes.contains(&crate::git::GITLINK))
        });
        let from = match &self.review.doc {
            Some(Document::Text(t)) => self.review.view.capture_reading(t),
            _ => None,
        };
        // Open the file directly from disk. The initial comparison scan
        // only supplies optional history, change marks and the Diff button.
        let live = self.review.snapshot() && !self.unavailable();
        let cmp = live.then(|| {
            self.review
                .last_working_comparison(false)
                .cloned()
                .unwrap_or_else(|| Local::All.comparison())
        });
        self.compare_to(ctx, Location::local(root, cmp), Switch::Compare);
        self.sidebar_hidden = false;
        let clear = file
            .as_ref()
            .is_some_and(|v| !self.review.filter.matches()(&v.hit.path, None));
        if clear {
            self.review.filter.query.clear();
        }
        if clear || !self.review.filter.all {
            self.show_all(true);
        }
        if let Some(mut visit) = file {
            visit.hit.disk = true;
            visit.hit.base = false;
            visit.mode = Mode::Current;
            visit.route = Route::File;
            if visit.hit.line.is_some() {
                visit.viewport = None;
            }
            self.restore_at(visit, None, from);
            self.review.leave_text();
        }
    }

    pub(super) fn open_worktree(&mut self, ctx: &Context, root: PathBuf) {
        let here = self.review.location.root() == Some(&root);
        if here && let Some(cmp) = self.review.worktree_return() {
            self.return_to_comparison(ctx, Location::local(root, Some(cmp.clone())));
            return;
        }
        if let Some(w) = self.checkouts.trees.iter().find(|w| w.root == root)
            && let Some(location) = self.scopes.checked_out(w)
            && location != &self.review.location
        {
            self.switch(ctx, location.clone(), Switch::Open);
            return;
        }
        let last = self
            .scopes
            .comparisons(&root)
            .find(|c| c.live() || !here && c.target == crate::git::INDEX)
            .cloned();
        if let Some(cmp) = last {
            self.switch(ctx, Location::local(root, Some(cmp)), Switch::Open);
        } else {
            self.close();
            self.jobs.folder(Folder::Worktree(root));
        }
    }

    // A link in the document or sidebar names a file. Follow that
    // link even when the comparison last had a different file open.
    pub(super) fn review_layer(&mut self, ctx: &Context, layer: Local, path: &str) {
        self.change_comparison(ctx, layer.comparison());
        if !matches!(&self.focus_after_scan, Some(Focus::File(hit,_)) if hit.path==path) {
            self.focus_after_scan = Some(Focus::File(Hit::file(path), None));
        }
    }

    pub(super) fn change_comparison(&mut self, ctx: &Context, cmp: Compare) {
        if let Some(root) = self.review.location.root() {
            // Carry the file on the first visit only. Back and Forward
            // already know the exact document to restore.
            let jump = match &self.review.doc {
                Some(Document::Text(t)) => self.review.view.comparison_jump(t),
                _ => None,
            };
            let file = self
                .review
                .current
                .as_ref()
                .filter(|h| !h.external)
                .map(|h| Focus::File(Hit::file(&h.path), jump));
            self.compare_to(
                ctx,
                Location::local(root.to_owned(), Some(cmp)),
                Switch::Compare,
            );
            self.review.leave_text();
            self.focus_after_scan = file.filter(|_| self.review.current.is_none());
        }
    }

    pub(super) fn switch(&mut self, ctx: &Context, location: Location, how: Switch) {
        self.close();
        let project = self.review.location.root() != location.root();
        if self.review.inspection.is_none()
            && self.review.location == location
            && (self.review.s.is_some() || location.folder())
        {
            return;
        }
        let displaced = if matches!(how, Switch::Open | Switch::Recent)
            && let Some(previous) = self.scopes.displaced(&location)
        {
            Some(if self.review.origin() == previous {
                self.review.leave_comparison()
            } else {
                self.recent.leave_comparison(previous)
            })
        } else {
            None
        };
        self.scope_pending = (!matches!(how, Switch::Inspect)).then(|| location.clone());
        self.edits.leave_file();
        let reset = project || location.folder();
        self.jobs.reset_review(reset);
        if reset {
            self.progress.clear();
        }
        ctx.send_viewport_cmd(ViewportCommand::Title(location.name().into_owned()));
        self.recent.switch(&mut self.review, location, &how);
        if let Some(history) = displaced {
            self.review.history = history;
            self.review.forward = Default::default();
        }
        self.focus_after_scan = None;
        self.focus_filter = false;
        self.tree_nav = Default::default();
        self.loading = None;
        if self.review.filtering && !self.review.disk_list() {
            self.filter();
        }
        match how {
            Switch::Preview(preview) => self.scan(Some(preview)),
            Switch::Open | Switch::Recent | Switch::Compare
                if self.review.location.preview()
                    && let Some(s) = self.review.s.clone() =>
            {
                if self.review.preview_complete() {
                    self.jobs.stop_scan();
                    self.busy = false;
                    self.preview_ready();
                } else {
                    // Resume interrupted analysis from the same Git objects.
                    self.scan(Some(crate::remote::Preview::Resume(s)));
                }
            }
            _ => self.scan(None),
        }
        ctx.request_repaint();
    }

    // The project list is shared between windows. Prefer this window's
    // own last visit, as long as it is still in the list.
    fn previous_projects(&self) -> impl Iterator<Item = &Scope> {
        let projects = &self.scopes.0;
        self.recent
            .iter()
            .map(Review::origin)
            .filter_map(|location| projects.iter().find(|s| s.location.same_scope(location)))
            .chain(projects)
            .filter(|s| !s.matches(&self.review))
    }

    pub(super) fn previous_checkout(&self) -> Option<&crate::remote::Remote> {
        let previous = &self.previous_projects().next()?.location;
        if let Location::Checkout { root, remote, .. } = previous
            && self.review.location.root() == Some(root)
        {
            return Some(remote);
        }
        None
    }

    pub(super) fn has_previous(&self) -> bool {
        self.previous_projects().next().is_some()
    }

    pub(super) fn previous_scope(&mut self, ctx: &Context) {
        let prev = self
            .previous_projects()
            .find(|s| s.location.remote().is_some() || s.location.root().is_some_and(Path::is_dir))
            .cloned();
        if let Some(prev) = prev {
            self.select_scope(ctx, prev);
        } else {
            self.dialog(Dialog::Scopes);
            self.search_error = "Previous project folders are unavailable".into();
        }
    }

    pub(super) fn select_scope(&mut self, ctx: &Context, scope: Scope) {
        if scope.location.root().is_some_and(|p| !p.is_dir()) {
            if let Location::Checkout { remote, .. } = scope.location {
                self.switch(ctx, Location::Remote { remote }, Switch::Open);
                return;
            }
            if self.dialog != Some(Dialog::Scopes) {
                self.dialog(Dialog::Scopes);
            }
            self.search_error = "Project folder is no longer available".into();
            return;
        }
        if self.review.inspection.is_some() && scope.matches(&self.review) {
            self.end_inspection(ctx);
        } else {
            self.switch(ctx, scope.location, Switch::Recent);
        }
        ctx.request_discard("Switched scope");
    }

    pub(super) fn toggle_pin(&mut self) {
        if self.review.inspection.is_some() && self.review.s.is_some() {
            let mut scope = Scope::new(self.review.location.clone());
            scope.pinned = true;
            if let Err(e) = self
                .scopes
                .update(|list| Scopes::activate(list, scope.clone(), &scope.location))
            {
                self.warn(format!("Could not keep commit · {e}"));
            } else {
                self.review.inspection = None;
            }
        } else if let Some(current) = self
            .scopes
            .0
            .iter()
            .find(|s| s.matches(&self.review))
            .cloned()
        {
            self.pin(&current);
        }
    }

    fn pin(&mut self, scope: &Scope) {
        if let Err(e) = self.scopes.update(|list| {
            if let Some(i) = list.iter().position(|s| s.same(scope)) {
                list[i].pinned = !scope.pinned;
                if scope.pinned && i > 1 {
                    let entry = list.remove(i);
                    list.insert(1, entry);
                }
                Scopes::trim(list, &scope.location);
            }
        }) {
            self.warn(format!("Could not update pin · {e}"));
        }
    }

    fn forget(&mut self, ctx: &Context, scope: Scope) {
        let active = scope.matches(&self.review);
        if let Err(e) = self.scopes.update(|list| list.retain(|s| !s.same(&scope))) {
            self.search_error = e.to_string();
            return;
        }
        self.recent.forget(&scope);
        self.forgotten = Some(scope);
        if active {
            self.review.s = None;
            self.review.location = Location::local(PathBuf::new(), None);
            if let Some(next) = self
                .scopes
                .0
                .iter()
                .find(|s| s.location.root().is_none_or(Path::is_dir))
                .cloned()
            {
                self.select_scope(ctx, next);
            } else {
                self.clear_review(ctx);
            }
        }
        ctx.request_discard("Removed scope");
    }

    pub(super) fn undo_forget(&mut self, ctx: &Context) {
        let Some(scope) = self.forgotten.take() else {
            return;
        };
        if let Err(e) = self.scopes.update(|list| {
            if !list.iter().any(|s| s.same(&scope)) {
                list.push(scope.clone());
            }
        }) {
            self.warn(e.to_string());
            self.forgotten = Some(scope);
            return;
        }
        self.select_scope(ctx, scope);
    }

    pub(super) fn clear_review(&mut self, ctx: &Context) {
        self.close();
        self.jobs.stop_scan();
        self.edits = Default::default();
        self.jobs.reset_review(true);
        self.progress.clear();
        self.review = Review::new(Location::local(PathBuf::new(), None));
        self.busy = false;
        self.loading = None;
        self.scope_pending = None;
        self.focus_after_scan = None;
        ctx.send_viewport_cmd(ViewportCommand::Title("Tercet".into()));
        self.dialog(Dialog::Scopes);
    }
}

#[test]
fn legacy_folders_and_ranges_are_imported_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    fs::write(dir.join("recent.json"), r#"["beta","alpha"]"#)?;
    fs::write(
        dir.join("reviews.json"),
        r#"{"alpha":{"base":"main","target":"HEAD"},"older":{"base":"v1","target":""}}"#,
    )?;
    let mut list = Scopes::read(dir)?.0;
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].location.root(), Some(Path::new("beta")));
    assert_eq!(list[2].location.root(), Some(Path::new("older")));
    let old = list[1].clone();
    let mut exact = old.clone();
    if let Location::Local {
        comparison: Some(c),
        ..
    } = &mut exact.location
    {
        c.base = "refs/heads/main".into();
    }
    Scopes::activate(&mut list, exact.clone(), &old.location);
    assert_eq!(list.len(), 3);
    assert_eq!(list[0], exact);
    list[0].pinned = true;
    let mut live = exact.clone();
    if let Location::Local {
        comparison: Some(c),
        ..
    } = &mut live.location
    {
        c.target.clear();
    }
    Scopes::activate(&mut list, live.clone(), &live.location);
    assert_eq!(list.len(), 4);
    assert!(!list[0].pinned && list[1].pinned);
    Scopes::activate(&mut list, exact.clone(), &exact.location);
    assert_eq!(list.len(), 4);
    let newer = Scope::new(Location::local(
        "alpha".into(),
        Some(crate::git::Local::All.comparison()),
    ));
    Scopes::activate(&mut list, newer.clone(), &newer.location);
    assert_eq!(list.len(), 4);
    assert_eq!(list[0], newer);
    assert!(list[1].pinned && list[1].same(&exact));
    Scopes::activate(&mut list, exact.clone(), &exact.location);
    assert!(list[0].pinned);
    assert_eq!(
        serde_json::to_string(&live)?,
        r#"{"root":"alpha","comparison":{"base":"refs/heads/main"}}"#
    );
    let folder = Scope::new(Location::local("alpha".into(), None));
    Scopes::activate(&mut list, folder.clone(), &folder.location);
    assert_eq!(serde_json::to_string(&folder)?, r#"{"root":"alpha"}"#);
    assert_eq!(list.len(), 5);
    assert!(list[1].pinned);
    assert_eq!(
        Scopes(list)
            .comparisons(Path::new("alpha"))
            .next()
            .unwrap()
            .target,
        "HEAD"
    );
    fs::write(dir.join("scopes.json"), "[]")?;
    assert!(Scopes::read(dir)?.0.is_empty());
    Ok(())
}
