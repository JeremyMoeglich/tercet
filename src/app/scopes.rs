//! Persist only the scope's inputs, its pin and the order of the list.
use super::*;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, fs};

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

    fn worktree(&self) -> Option<&Path> {
        let root = self.location.comparison_root()?;
        (!self.location.comparison()?.shared()).then_some(root)
    }
}

// Titles and branch names describe what we can show now. They are never
// written to the project list, and opening it makes no server requests.
struct ProjectRow<'a> {
    scope: &'a Scope,
    name: Cow<'a, str>,
    target: String,
    detail: String,
}

impl<'a> ProjectRow<'a> {
    fn new(
        scope: &'a Scope,
        tree: Option<&'a crate::git::WorktreeLabel>,
        review: Option<&Review>,
    ) -> Self {
        let location = &scope.location;
        let (name, target, detail) = if let Some(remote) = location.remote() {
            let mut target = remote.label();
            if let Some(pr) = review.and_then(Review::pull_request) {
                target.push_str("   ");
                target.push_str(&pr.title);
            }
            let detail = match location.comparison() {
                Some(cmp) => format!("At {}", crate::git::ref_label(&cmp.target)),
                None => format!("Preview · {}", remote.project.provider.name()),
            };
            (remote.project.name().into(), target, detail)
        } else if let Some(tree) = tree {
            let detail = match location.comparison() {
                Some(cmp) if cmp.live() && crate::git::branch_ref(&cmp.base) => {
                    format!("Since {}", crate::git::ref_label(&cmp.base))
                }
                _ => location.label(),
            };
            (tree.project.as_str().into(), tree.branch.clone(), detail)
        } else {
            (location.name(), location.label(), String::new())
        };
        Self {
            scope,
            name,
            target,
            detail,
        }
    }

    fn contains(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let location = &self.scope.location;
        let mut text = format!(
            "{} {} {} {}",
            self.name,
            self.target,
            self.detail,
            location.address()
        );
        if let Some(cmp) = location.comparison() {
            text.push_str(&format!(" {} {} {}", cmp.label(), cmp.base, cmp.target));
        }
        let text = text.to_lowercase();
        query.split_whitespace().all(|q| text.contains(q))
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
        .unwrap_or_else(|| Compare::default_for(&root));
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
        let cmp = live.then(|| crate::git::Local::All.comparison());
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
            visit.via_result = false;
            if visit.hit.line.is_some() {
                visit.viewport = None;
            }
            self.restore_at(visit, None, from);
            self.review.leave_text();
        }
    }

    pub(super) fn open_worktree(&mut self, ctx: &Context, root: PathBuf) {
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
            .find(|c| c.live() || c.target == crate::git::INDEX)
            .cloned();
        if let Some(cmp) = last {
            self.switch(ctx, Location::local(root, Some(cmp)), Switch::Open);
        } else {
            self.close();
            self.jobs.folder(Folder::Worktree(root));
        }
    }

    pub(super) fn change_comparison(&mut self, ctx: &Context, cmp: Compare) {
        if let Some(root) = self.review.location.root() {
            // Carry the file on the first visit only. Back and Forward
            // already know the exact document to restore.
            let file = self
                .review
                .current
                .as_ref()
                .map(|h| Focus::File(Hit::file(&h.path)));
            self.compare_to(
                ctx,
                Location::local(root.to_owned(), Some(cmp)),
                Switch::Compare,
            );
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

enum Choice {
    Open(Scope),
    Pin(Scope),
    Forget(Scope),
    Folder(Folder),
    Link(crate::remote::Link),
    Browse(Dialog),
    Undo,
}

fn entered_path(input: &str, root: &Path) -> Option<PathBuf> {
    let path = Path::new(input);
    if path.is_absolute() {
        Some(path.into())
    } else if let Ok(tail) = path.strip_prefix("~") {
        Some(dirs::home_dir()?.join(tail))
    } else if path.starts_with(".") || path.starts_with("..") {
        Some(root.join(path))
    } else {
        None
    }
}

impl App {
    pub(super) fn load_projects(&mut self) {
        self.scopes = Scopes::load();
        let roots: std::collections::BTreeSet<_> = self
            .scopes
            .0
            .iter()
            .filter_map(|s| Some(s.worktree()?.to_owned()))
            .collect();
        if roots.is_empty() {
            self.project_branches = Some(Default::default());
        } else {
            self.jobs.project_branches(roots);
        }
    }

    pub(super) fn open_folder(&mut self, request: Folder) {
        // A drop on the welcome screen keeps that picker open. Reopening
        // it in the next UI pass would cancel this folder lookup.
        if self.review.location.empty() {
            self.dialog = Some(Dialog::Scopes);
        }
        self.search_error.clear();
        self.searching = true;
        self.project_branches.get_or_insert_default();
        self.jobs.folder(request);
    }

    pub(super) fn scope_picker(&mut self, ctx: &Context) {
        let (choice, dismiss) = if self.review.location.empty() {
            let home = list_modal(ctx, Id::unique("welcome"))
                .backdrop_color(Color32::TRANSPARENT)
                .show(ctx, |ui| {
                    ui.set_width(594.);
                    self.scope_list(ui)
                });
            (home.inner, ctx.input(|i| i.key_pressed(Key::Escape)))
        } else {
            let anchor = self.scope_button;
            let opening = self.focus;
            let menu = anchored(ctx, Id::unique("scopes"), anchor, false, 532., |ui| {
                self.scope_list(ui)
            });
            (
                menu.inner,
                dismiss_picker(ctx, opening, anchor, &menu.response),
            )
        };
        match choice {
            Some(Choice::Link(link)) => self.open_link(ctx, link),
            Some(Choice::Browse(d)) => self.dialog(d),
            Some(Choice::Open(scope)) => self.select_scope(ctx, scope),
            Some(Choice::Pin(scope)) => self.pin(&scope),
            Some(Choice::Forget(scope)) => self.forget(ctx, scope),
            Some(Choice::Folder(request)) => self.open_folder(request),
            Some(Choice::Undo) => self.undo_forget(ctx),
            None if dismiss => self.close(),
            None => {}
        }
    }

    fn scope_list(&mut self, ui: &mut Ui) -> Option<Choice> {
        let mut pick = None;
        let choose = || {
            let root = self
                .review
                .location
                .root()
                .unwrap_or_else(|| Path::new("."));
            Choice::Folder(Folder::Choose(root.parent().unwrap_or(root).to_owned()))
        };
        let home = self.review.location.empty();
        ui.horizontal(|ui| {
            let worktrees = self.review.location.comparison().is_some()
                && self.review.worktree_label().is_none();
            if !worktrees {
                ui.label(
                    RichText::new(if home { "Open project" } else { "Projects" })
                        .size(17.)
                        .strong(),
                );
            } else if self
                .icons
                .button(ui, Icon::GitBranch, "Worktrees & branches…", false)
                .on_hover_text(hint(ui, "Worktrees and local branches", keys::WORKTREES))
                .clicked()
            {
                pick = Some(Choice::Browse(Dialog::Trees));
            }
            let reviews = self
                .review
                .location
                .remote()
                .map_or("Pull requests", |r| r.project.provider.review_name());
            if !self.review.location.folder()
                && self
                    .icons
                    .button(ui, Icon::Cloud, &format!("{reviews} & branches…"), false)
                    .on_hover_text(hint(ui, "Browse server branches and reviews", keys::SERVER))
                    .clicked()
            {
                pick = Some(Choice::Browse(Dialog::Server));
            }
            if self.searching {
                ui.spinner();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self
                    .icons
                    .button(ui, Icon::FolderPlus, "Open folder…", home)
                    .clicked()
                {
                    pick = Some(choose());
                }
                if self.forgotten.is_some()
                    && self
                        .icons
                        .button(ui, Icon::Undo2, "", false)
                        .on_hover_text(hint(
                            ui,
                            "Reopen last removed project or comparison",
                            keys::REOPEN_SCOPE,
                        ))
                        .clicked()
                {
                    pick = Some(Choice::Undo);
                }
            });
        });
        let placeholder = if self.scopes.0.is_empty() {
            "Paste a folder path or a review URL"
        } else {
            "Find a project or branch, or paste a path or review URL"
        };
        let reset =
            std::mem::take(&mut self.focus) || ui.input_mut(|i| keys::consume(i, keys::SCOPES));
        let field = search_field(
            ui,
            query_field(&mut self.query).hint_text(placeholder),
            reset,
        );
        if field.changed() {
            if self.searching {
                self.jobs.cancel();
                self.searching = false;
            }
            self.chosen = 0;
            self.picker_keys = ListKeys::default();
            self.search_error.clear();
        }
        let query = self.query.trim().to_lowercase();
        let mut items: Vec<_> = self
            .scopes
            .0
            .iter()
            .map(|s| {
                let tree = s
                    .worktree()
                    .and_then(|root| self.project_branches.as_ref()?.get(root));
                let review = s.location.remote().and_then(|_| {
                    std::iter::once(&self.review)
                        .chain(self.recent.iter())
                        .find(|r| s.matches(r))
                });
                ProjectRow::new(s, tree, review)
            })
            .filter(|row| row.contains(&query))
            .collect();
        items.sort_by_key(|row| !row.scope.pinned);
        let exact =
            !self.searching && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter));
        let enter = !self.searching && ui.input(keys::enter);
        if !self.search_error.is_empty() {
            ui.add(Label::new(label(&self.search_error, MINUS)).wrap());
        }
        if self.query.trim_start().starts_with("https://") {
            match crate::remote::Link::parse(&self.query) {
                Ok(link) => {
                    let name = if link.source.is_some() {
                        "View source at commit"
                    } else if link.target.is_some() {
                        "Open on server"
                    } else {
                        "Browse on server"
                    };
                    if self
                        .icons
                        .button(ui, Icon::Cloud, &format!("{name}    Enter"), true)
                        .clicked()
                        || enter
                    {
                        return Some(Choice::Link(link));
                    }
                }
                Err(e) => {
                    ui.label(label(e.to_string(), DIM));
                }
            }
            return pick;
        }
        let path = entered_path(
            &self.query,
            self.review
                .location
                .root()
                .unwrap_or_else(|| Path::new(".")),
        );
        // Treat an explicit path as the first choice. A saved scope at a
        // longer path (or a pinned sibling) must not intercept Enter.
        const ROW: f32 = 52.;
        let first = usize::from(path.is_some());
        let room = ui.ctx().content_rect().height() - 205. - first as f32 * 34.;
        let height = room.clamp(ROW, ROW * 9.);
        // Never let a comparison containing "since main" intercept Enter
        // while Git is still finding the worktree on main. Paths and URLs
        // open immediately, as do clicks and Ctrl+O followed by Enter.
        let waiting = first == 0 && !query.is_empty() && self.project_branches.is_none();
        let ListKeys {
            step,
            enter,
            reveal,
        } = self
            .picker_keys
            .read(waiting, list_step(ui, (height / ROW) as usize), enter);
        if waiting && (items.is_empty() || self.picker_keys.enter) {
            ui.label(label("Looking up worktrees…", DIM));
            return pick;
        }
        if first == 0 && (reset || field.changed() || reveal) {
            let previous = self.previous_projects().next();
            self.chosen = if query.is_empty() && !home {
                items.iter().position(|row| Some(row.scope) == previous)
            } else {
                items
                    .iter()
                    .position(|row| row.target.to_lowercase() == query)
                    .or_else(|| {
                        items
                            .iter()
                            .position(|row| row.scope.location.name().to_lowercase() == query)
                    })
            }
            .unwrap_or(0);
        }
        self.chosen = self
            .chosen
            .saturating_add_signed(step)
            .min((items.len() + first).saturating_sub(1));
        if let Some(path) = path {
            ui.horizontal(|ui| {
                let open = self.chosen == 0;
                let label = if open {
                    "Open path   Enter"
                } else {
                    "Open path"
                };
                if button(ui, label, open)
                    .on_hover_text("Open the containing Git worktree when available")
                    .clicked()
                    || (enter && open)
                {
                    pick = Some(Choice::Folder(Folder::Open(path.clone())));
                }
                if button(ui, "Browse as folder   Shift+Enter", false)
                    .on_hover_text("Browse this exact directory without Git")
                    .clicked()
                    || exact
                {
                    pick = Some(Choice::Folder(Folder::Exact(path)));
                }
            });
            if pick.is_some() || items.is_empty() {
                return pick;
            }
        } else if items.is_empty() {
            if self.query.is_empty() {
                ui.label(label("Drop a folder here or press Enter to browse", DIM));
                if enter {
                    pick = Some(choose());
                }
            } else {
                ui.label(label("No matches · Try an absolute path, ~/ or ./", DIM));
            }
            return pick;
        }

        let reveal = reveal || reset || field.changed() || step != 0;
        ui.spacing_mut().item_spacing.y = 0.;
        let list = ScrollArea::vertical()
            .min_scrolled_height(height)
            .max_height(height)
            .animated(false)
            .auto_shrink([false, true]);
        if enter {
            return Some(Choice::Open(items[self.chosen - first].scope.clone()));
        }
        list.show(ui, |ui| {
            for (i, item) in items.iter().enumerate() {
                let scope = item.scope;
                if i == 0 || scope.pinned != items[i - 1].scope.pinned {
                    ui.add_space(6.);
                    ui.horizontal(|ui| {
                        ui.add_space(6.);
                        ui.label(
                            label(if scope.pinned { "Pinned" } else { "Recent" }, DIM).strong(),
                        );
                    });
                    ui.add_space(3.);
                }
                let active = scope.matches(&self.review);
                let (_, row) = ui.allocate_space(vec2(ui.available_width(), ROW));
                let selected = self.chosen == i + first;
                if reveal && selected {
                    ui.scroll_to_rect(row, None);
                }
                if !ui.is_rect_visible(row) {
                    continue;
                }
                let body = row.with_max_x(row.right() - 66.);
                let hit = ui.interact(body, ui.scope_id().with(("scope", i)), Sense::click());
                let hover = self.hover_rows && ui.rect_contains_pointer(row);
                let ink = self.foil.row(
                    ui.painter(),
                    Surface::Picker,
                    row,
                    selected.then_some(hit.id),
                    hover,
                );
                let clip = ui.painter().with_clip_rect(body);
                self.icons.paint(
                    &clip,
                    if active {
                        Icon::Check
                    } else if scope.location.remote().is_some() {
                        Icon::Cloud
                    } else if scope.location.folder() {
                        Icon::FolderOpen
                    } else {
                        Icon::GitCompare
                    },
                    row.left_center() + vec2(16., 0.),
                    16.,
                    if active { ACCENT } else { ink.dim },
                );
                let address = scope.location.address();
                let width = body.width() - 38.;
                let title = navigation::fit_pair(ui, &item.name, "    ", &item.target, width);
                let path = if item.detail.is_empty() {
                    fit(ui, &address, width)
                } else {
                    navigation::fit_pair(ui, &item.detail, "   ·   ", &address, width)
                };
                for (line, y, color) in [(&title, 16., ink.fg), (&path, 36., ink.dim)] {
                    clip.text(
                        row.left_top() + vec2(32., y),
                        Align2::LEFT_CENTER,
                        line,
                        FontId::proportional(13.),
                        color,
                    );
                }
                if hit.clicked() {
                    pick = Some(Choice::Open(scope.clone()));
                } else if hit.middle_clicked() {
                    pick = Some(Choice::Forget(scope.clone()));
                }
                let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
                if hover && (path.contains('…') || title.contains('…')) {
                    hit.on_hover_text(format!(
                        "{}    {}\n{}\n{address}",
                        item.name,
                        item.target,
                        scope.location.label()
                    ));
                }
                let action = |offset, icon, title| {
                    let rect = Rect::from_center_size(
                        row.right_center() - vec2(offset as f32, 0.),
                        vec2(30., 30.),
                    );
                    let response =
                        ui.interact(rect, ui.scope_id().with((i, offset)), Sense::click());
                    if icon == Icon::PinOff && !(hover && response.hovered()) {
                        self.icons
                            .paint(ui.painter(), Icon::Pin, rect.center(), 16., ACCENT);
                        response.clicked()
                    } else {
                        hover && self.icons.row_action(ui, response, icon, title)
                    }
                };
                let (icon, title) = if scope.pinned {
                    (Icon::PinOff, "Unpin · Return to Recent")
                } else {
                    (Icon::Pin, "Keep in project list")
                };
                if action(49, icon, title) {
                    pick = Some(Choice::Pin(scope.clone()));
                }
                if action(17, Icon::X, "Remove from list · Files are untouched") {
                    pick = Some(Choice::Forget(scope.clone()));
                }
            }
        });
        if !home && self.has_previous() {
            ui.add_space(6.);
            ui.label(label(
                hint(
                    ui,
                    "Return to last project or comparison",
                    keys::PREVIOUS_SCOPE,
                ),
                DIM,
            ));
        }
        pick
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
