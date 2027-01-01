//! Recent places, shared by every window. Each remembers what it last
//! showed and any comparisons kept in its menu. Files on their own, positions
//! and history are never written.
use super::*;
use crate::{claim::Position, config, location::Place};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{fs, path::MAIN_SEPARATOR};

mod menu;
mod path;
pub(super) use path::Entered;

const RECENT: usize = 30;

pub(super) enum Switch {
    Open,
    Recent,
    Inspect,
    Compare,
}

/// What commits are called that a menu may have to name, by their ID.
#[derive(Default)]
pub(super) struct Subjects(std::collections::HashMap<String, String>);

impl Subjects {
    pub fn learn(&mut self, subjects: impl IntoIterator<Item = (String, String)>) {
        self.0.extend(subjects);
    }

    pub fn name(&self, view: &Location) -> Name {
        let commit = view.one_commit();
        let commit = commit.and_then(|id| Some(Name::commit(self.0.get(id)?, id)));
        commit.unwrap_or_else(|| view.label().into())
    }
}

/// What a view is called. Commits can share a subject, so the start of the ID
/// comes with it.
pub(super) struct Name {
    pub text: String,
    pub id: String,
}

impl Name {
    pub fn commit(subject: &str, id: &str) -> Self {
        Self {
            text: subject.into(),
            id: crate::git::ref_label(id).into(),
        }
    }

    /// The ID, if a button with this much room can hold it after all of the
    /// subject.
    pub fn note(&self, ui: &Ui, room: f32) -> &str {
        let all = measure(ui, &self.text) + 2. * ui.spacing().icon_spacing + measure(ui, &self.id);
        if all <= room { &self.id } else { "" }
    }
}

impl From<String> for Name {
    fn from(text: String) -> Self {
        let id = String::new();
        Self { text, id }
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let gap = if self.id.is_empty() { "" } else { "   " };
        write!(f, "{}{gap}{}", self.text, self.id)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    #[serde(flatten)]
    location: Location,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
    // Kept comparisons, and the hosted review last checked out here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    saved: Vec<Location>,
}

impl Entry {
    fn new(location: Location) -> Self {
        Self {
            location,
            pinned: false,
            saved: vec![],
        }
    }
    fn is(&self, place: &Place) -> bool {
        self.location.place() == *place
    }
    pub fn matches(&self, session: &Session) -> bool {
        self.is(&session.place())
    }
    fn views(&self) -> impl Iterator<Item = &Location> {
        std::iter::once(&self.location).chain(&self.saved)
    }
    fn show(&mut self, location: Location) {
        // Browsing without Git is a detour from the comparison, and local
        // edits are one from a checked-out review. Keep the way back.
        if location.folder() && self.location.comparison().is_some() {
            return;
        }
        let old = std::mem::replace(&mut self.location, location);
        if matches!(old, Location::Checkout { .. }) && !old.same_view(&self.location) {
            self.saved
                .retain(|view| !matches!(view, Location::Checkout { .. }));
            self.saved.insert(0, old);
        }
        let current = &self.location;
        self.saved
            .retain(|view| !matches!(view, Location::Checkout { .. }) || !view.same_view(current));
    }
}

#[derive(Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Places(Vec<Entry>);

impl Places {
    fn read(dir: &Path) -> Result<Self> {
        match fs::read(dir.join("places.json")) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn load() -> Self {
        Self::read(&config::dir()).unwrap_or_default()
    }

    // Merge with other windows' latest choices instead of writing the
    // whole list we loaded at startup. Never overwrite unreadable settings.
    fn update(&mut self, f: impl FnOnce(&mut Vec<Entry>)) -> Result<()> {
        let dir = config::dir();
        let _lock = config::lock(&dir)?;
        let mut latest = Self::read(&dir)?;
        let before = latest.0.clone();
        f(&mut latest.0);
        let path = dir.join("places.json");
        if latest.0 != before || !path.exists() {
            config::write(&path, &latest)?;
        }
        *self = latest;
        Ok(())
    }

    fn get(&self, place: &Place) -> Option<&Entry> {
        self.0.iter().find(|e| e.is(place))
    }

    fn worktree(&self, root: &Path) -> Option<&Entry> {
        self.get(&Place::Folder(root.to_owned()))
    }

    fn activate(list: &mut Vec<Entry>, location: Location) {
        let place = location.place();
        let entry = match list.iter().position(|e| e.is(&place)) {
            Some(i) => {
                let mut entry = list.remove(i);
                entry.show(location);
                entry
            }
            None => Entry::new(location),
        };
        list.insert(0, entry);
        Self::trim(list);
    }

    fn trim(list: &mut Vec<Entry>) {
        let mut count = 0;
        list.retain(|e| {
            count += usize::from(!e.pinned);
            e.pinned || count <= RECENT
        });
    }

    // Opening a worktree a different way replaces what it last showed.
    // Keep that comparison a Back step away.
    fn displaced(&self, location: &Location) -> Option<&Location> {
        let previous = &self.worktree(location.comparison_root()?)?.location;
        (previous.comparison_root().is_some() && previous != location).then_some(previous)
    }

    // Commits by the repository that has them. The list only knows their IDs.
    fn commits(&self) -> std::collections::BTreeMap<PathBuf, Vec<String>> {
        let mut commits = std::collections::BTreeMap::<_, Vec<_>>::new();
        for view in self.0.iter().flat_map(Entry::views) {
            if let Some(root) = view.comparison_root()
                && let Some(id) = view.one_commit().filter(|id| crate::git::oid(id))
            {
                commits.entry(root.into()).or_default().push(id.into());
            }
        }
        commits
    }

    pub fn projects(&self) -> impl Iterator<Item = &crate::remote::Project> {
        self.0
            .iter()
            .flat_map(Entry::views)
            .filter_map(|view| Some(&view.remote()?.project))
    }

    pub fn checked_out(&self, tree: &Worktree) -> Option<&Location> {
        if tree.attached {
            return None;
        }
        self.worktree(&tree.root)?.views().find(|view| {
            matches!(view, Location::Checkout{comparison,..} if comparison.target==tree.head)
        })
    }

    pub fn checkouts(&self) -> Vec<(PathBuf, String)> {
        self.0
            .iter()
            .flat_map(Entry::views)
            .filter_map(|view| match view {
                Location::Checkout {
                    root, comparison, ..
                } => Some((root.clone(), comparison.target.clone())),
                _ => None,
            })
            .collect()
    }

    /// The latest first.
    pub fn worktrees(&self) -> Vec<PathBuf> {
        let locations = self.0.iter().map(|e| &e.location);
        locations
            .filter(|location| location.comparison().is_some())
            .filter(|location| location.host().is_none())
            .filter_map(|location| location.root().map(Path::to_owned))
            .collect()
    }

    pub(super) fn pinned(&self, session: &Session) -> bool {
        self.get(&session.place()).is_some_and(|e| e.pinned)
    }

    pub(super) fn saved(&self, session: &Session) -> &[Location] {
        self.get(&session.place())
            .map_or(&[], |entry| entry.saved.as_slice())
    }
}

pub fn remembered(root: PathBuf) -> Location {
    let places = Places::load();
    match places.worktree(&root).map(|e| &e.location) {
        // Opening a directory follows Git. A review stays in the menu
        // after the checkout has moved.
        Some(review @ Location::Checkout { comparison, .. })
            if crate::git::detached_head(&root).as_ref() == Some(&comparison.target) =>
        {
            review.clone()
        }
        Some(
            view @ Location::Local {
                comparison: Some(_),
                ..
            },
        ) => view.clone(),
        _ => Location::worktree(root),
    }
}

impl App {
    // Remember a place only after its folder or comparison has opened.
    pub(super) fn activate_place(&mut self) {
        if !std::mem::take(&mut self.place_pending) {
            return;
        }
        let location = self.session.origin().clone();
        if let Err(e) = self.places.update(|list| Places::activate(list, location)) {
            self.warn(format!("Could not save recent places · {e:#}"));
        }
    }

    pub(super) fn on_disk(&mut self, ctx: &Context) {
        let Some(root) = self.session.location.root().map(Path::to_owned) else {
            return;
        };
        let file = self.session.visit().filter(|_| {
            !self
                .session
                .change()
                .is_some_and(crate::git::Change::repository)
        });
        let from = match &self.session.doc {
            Some(Document::Text(t)) => self.session.view.capture_reading(t),
            _ => None,
        };
        // Open the file directly from disk. The initial comparison scan
        // only supplies optional history, change marks and the Diff button.
        let live = self.session.snapshot() && !self.unavailable();
        let cmp = live.then(|| {
            self.session
                .last_working_comparison(false)
                .cloned()
                .unwrap_or_else(|| Local::All.comparison())
        });
        self.compare_to(ctx, Location::local(root, cmp), Switch::Compare);
        self.sidebar_hidden = false;
        let clear = file.as_ref().is_some_and(|v| {
            !tree::PathFilter::new(&self.session.list.filter().query).matches(&v.hit.path, None)
        });
        if clear || !self.session.list.all() {
            self.refilter(|f| {
                f.all = true;
                if clear {
                    f.query.clear();
                }
            });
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
            self.session.leave_text();
        }
    }

    pub(super) fn open_worktree(&mut self, ctx: &Context, root: PathBuf) {
        let here = self.session.location.root() == Some(&root);
        if here && let Some(cmp) = self.session.worktree_return() {
            self.return_to_comparison(ctx, Location::local(root, Some(cmp.clone())));
            return;
        }
        if let Some(w) = self.picker.checkouts.trees.iter().find(|w| w.root == root)
            && let Some(location) = self.places.checked_out(w)
            && location != &self.session.location
        {
            self.switch(ctx, location.clone(), Switch::Open);
            return;
        }
        let last = self
            .places
            .worktree(&root)
            .into_iter()
            .flat_map(Entry::views)
            .filter(|view| view.remote().is_none())
            .find(|view| {
                view.comparison()
                    .is_some_and(|c| c.live() || !here && c.target == crate::git::INDEX)
            })
            .cloned();
        if let Some(location) = last {
            self.switch(ctx, location, Switch::Open);
        } else {
            self.close();
            self.open_folder(Folder::Worktree(root));
        }
    }

    // A link in the document or sidebar names a file. Follow that
    // link even when the comparison last had a different file open.
    pub(super) fn review_layer(&mut self, ctx: &Context, layer: Local, path: &str) {
        self.change_comparison(ctx, layer.comparison());
        if !matches!(&self.focus_after_scan, Some(Focus::File(hit,_)) if hit.path==path) {
            self.focus_after_scan = Some(Focus::File(Hit::file(path).into(), None));
        }
    }

    pub(super) fn change_comparison(&mut self, ctx: &Context, cmp: Compare) {
        if let Some(root) = self.session.location.root() {
            // Carry the file on the first visit only. Back and Forward
            // already know the exact document to restore.
            let jump = match &self.session.doc {
                Some(Document::Text(t)) => self.session.view.comparison_jump(t),
                _ => None,
            };
            let file = self
                .session
                .current
                .as_ref()
                .filter(|h| !h.external)
                .map(|h| Focus::File(Hit::file(&h.path).into(), jump));
            self.compare_to(
                ctx,
                Location::local(root.to_owned(), Some(cmp)),
                Switch::Compare,
            );
            self.session.leave_text();
            self.focus_after_scan = file.filter(|_| self.session.current.is_none());
        }
    }

    // Within the same place this can't fail.
    pub(super) fn switch(&mut self, ctx: &Context, location: Location, how: Switch) -> bool {
        self.open_place(ctx, location, how, None)
    }

    // Returns false if another window has this place. This one stays where
    // it is and the owner comes forward.
    pub(super) fn open_place(
        &mut self,
        ctx: &Context,
        location: Location,
        how: Switch,
        file: Option<Position>,
    ) -> bool {
        self.interrupt();
        self.leave_marks();
        let leaving = matches!(how, Switch::Open | Switch::Recent);
        let place = location.place();
        if leaving && place != self.session.place() {
            match self.owner.claim(&place) {
                Ok(true) => self.owner.answer(),
                Ok(false) => {
                    // The welcome screen is itself a picker.
                    if !self.session.location.empty() {
                        self.close();
                    }
                    self.hand_over(location, file);
                    return false;
                }
                Err(e) => self.warn(format!("Could not reserve this place · {e:#}")),
            }
        }
        self.close();
        if self.session.inspection.is_none()
            && self.session.location == location
            && (self.session.s.is_some() || !location.scanned())
        {
            if let Some(file) = file {
                self.arrive(ctx, file);
            }
            return true;
        }
        let project = self.session.location.root() != location.root();
        let displaced = if matches!(how, Switch::Open | Switch::Recent)
            && let Some(previous) = self.places.displaced(&location)
        {
            Some(if self.session.origin() == previous {
                self.session.leave_comparison()
            } else {
                self.recent.leave_comparison(previous)
            })
        } else {
            None
        };
        self.place_pending = !matches!(how, Switch::Inspect) && location.listed();
        self.edits.leave_file();
        let reset = project || !location.scanned();
        self.jobs.reset_review(reset);
        if reset {
            self.progress.clear();
        }
        ctx.send_viewport_cmd(ViewportCommand::Title(location.name().into_owned()));
        let elsewhere = location.place() != self.session.place();
        if let Some(host) = self.session.location.host()
            && location.host() != Some(host)
        {
            crate::ssh::give_up(host);
        }
        self.recent.switch(&mut self.session, location, &how);
        if leaving && elsewhere {
            self.connect();
        }
        if let Some(history) = displaced {
            self.session.history = history;
            self.session.forward = Default::default();
        }
        self.focus_after_scan = None;
        self.focus_filter = false;
        self.loading = None;
        let r = &self.session;
        if !r.list.all() && r.list.tree().order != self.preferences.order {
            // It was left before the reader chose another order.
            self.sort(self.preferences.order);
        } else if r.list.filtering() && !r.disk_list() {
            self.list_files();
        }
        if let Some(Document::Text(t)) = &self.session.doc
            && t.comparison.outdated(self.preferences.ignore_space)
        {
            self.load(None);
        }
        match how {
            Switch::Open | Switch::Recent | Switch::Compare
                if self.session.location.preview()
                    && let Some(s) = self.session.s.clone() =>
            {
                if self.session.preview_complete() {
                    self.jobs.stop_scan();
                    self.busy = false;
                    self.preview_ready();
                } else {
                    // Resume interrupted analysis from the same Git objects.
                    self.scan(Some(s));
                }
            }
            _ => self.scan(None),
        }
        if let Some(file) = file {
            self.arrive(ctx, file);
        } else {
            self.open_single_file(None);
        }
        ctx.request_repaint();
        true
    }

    // Prefer this window's own last visit, as long as it is still listed.
    // The list itself is shared between windows.
    fn previous_places(&self) -> impl Iterator<Item = &Location> {
        let here = self.session.place();
        self.recent
            .iter()
            .map(Session::origin)
            .filter_map(|location| {
                if !location.listed() {
                    Some(location)
                } else {
                    Some(&self.places.get(&location.place())?.location)
                }
            })
            .chain(self.places.0.iter().map(|e| &e.location))
            .filter(move |location| location.place() != here)
    }

    pub(super) fn has_previous(&self) -> bool {
        self.previous_places().next().is_some()
    }

    pub(super) fn previous_place(&mut self, ctx: &Context) {
        let previous = self
            .previous_places()
            .find(|location| location.exists())
            .cloned();
        if let Some(location) = previous {
            self.select_place(ctx, location);
        } else {
            self.dialog(Dialog::Places);
            self.picker.error = "Earlier folders are no longer available".into();
        }
    }

    pub(super) fn select_place(&mut self, ctx: &Context, location: Location) {
        if !location.exists() {
            if let Location::Checkout { remote, .. } = location {
                self.switch(ctx, Location::Remote { remote }, Switch::Open);
                return;
            }
            if self.dialog != Some(Dialog::Places) {
                self.dialog(Dialog::Places);
            }
            self.picker.error = "This folder is no longer available".into();
            return;
        }
        if self.session.inspection.is_some() && location.place() == self.session.place() {
            self.end_inspection(ctx);
        } else {
            self.switch(ctx, location, Switch::Recent);
        }
        ctx.request_discard("Switched place");
    }

    pub(super) fn name_commits(&self) {
        let commits = self.places.commits();
        if !commits.is_empty() {
            self.jobs.subjects(commits);
        }
    }

    pub(super) fn is_saved(&self) -> bool {
        self.places
            .saved(&self.session)
            .contains(&self.session.location)
    }

    pub(super) fn toggle_saved(&mut self) {
        let (place, view) = (self.session.place(), self.session.location.clone());
        let on = !self.is_saved();
        if let Err(e) = self.places.update(|list| {
            let Some(entry) = list.iter_mut().find(|e| e.is(&place)) else {
                return;
            };
            entry.saved.retain(|v| v != &view);
            if on {
                entry.saved.push(view);
            }
        }) {
            self.warn(format!("Could not save comparison · {e:#}"));
        }
    }

    pub(super) fn open_saved(&mut self, ctx: &Context, index: usize) {
        if let Some(view) = self.places.saved(&self.session).get(index).cloned() {
            self.compare_to(ctx, view, Switch::Compare);
        }
    }

    pub(super) fn toggle_pin(&mut self) {
        if let Some(entry) = self.places.get(&self.session.place()).cloned() {
            self.pin(&entry);
        }
    }

    fn pin(&mut self, entry: &Entry) {
        let place = entry.location.place();
        if let Err(e) = self.places.update(|list| {
            if let Some(i) = list.iter().position(|e| e.is(&place)) {
                list[i].pinned = !entry.pinned;
                if entry.pinned && i > 1 {
                    let entry = list.remove(i);
                    list.insert(1, entry);
                }
                Places::trim(list);
            }
        }) {
            self.warn(format!("Could not update pin · {e:#}"));
        }
    }

    fn forget(&mut self, ctx: &Context, entry: Entry) {
        let place = entry.location.place();
        if let Err(e) = self.places.update(|list| list.retain(|e| !e.is(&place))) {
            self.picker.error = format!("{e:#}");
            return;
        }
        self.recent.forget(&place);
        self.forgotten = Some(entry);
        if place == self.session.place() {
            // Removing an entry must not bring another window forward.
            let next = self
                .places
                .0
                .iter()
                .map(|e| &e.location)
                .find(|l| l.exists() && self.owner.claim(&l.place()).is_ok_and(|free| free))
                .cloned();
            self.session.s = None;
            self.session.inspection = None;
            self.session.location = Location::local(PathBuf::new(), None);
            if let Some(next) = next {
                self.select_place(ctx, next);
            } else {
                self.clear_session(ctx);
            }
        }
        ctx.request_discard("Removed place");
    }

    pub(super) fn undo_forget(&mut self, ctx: &Context) {
        let Some(entry) = self.forgotten.take() else {
            return;
        };
        if let Err(e) = self.places.update(|list| {
            if !list.iter().any(|e| e.is(&entry.location.place())) {
                list.push(entry.clone());
            }
        }) {
            self.warn(format!("{e:#}"));
            self.forgotten = Some(entry);
            return;
        }
        self.select_place(ctx, entry.location);
    }

    pub(super) fn clear_session(&mut self, ctx: &Context) {
        self.close();
        self.interrupt();
        self.jobs.stop_scan();
        self.edits = Default::default();
        self.jobs.reset_review(true);
        self.progress.clear();
        self.owner.release();
        self.session = Session::new(Location::local(PathBuf::new(), None));
        self.busy = false;
        self.loading = None;
        self.place_pending = false;
        self.focus_after_scan = None;
        ctx.send_viewport_cmd(ViewportCommand::Title("Tercet".into()));
        self.dialog(Dialog::Places);
    }
}

#[test]
fn a_place_keeps_its_comparisons_together() -> Result<()> {
    let view = |base: &str| {
        Location::local(
            "shop".into(),
            Some(Compare {
                base: base.into(),
                target: String::new(),
            }),
        )
    };
    let mut list = vec![];
    Places::activate(&mut list, view("HEAD"));
    list[0].saved.push(view("v1"));
    Places::activate(&mut list, Location::local("notes".into(), None));
    Places::activate(&mut list, view("main"));
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].location, view("main"));
    assert_eq!(list[0].saved, [view("v1")]);

    // Local edits are a detour from a checked-out review.
    let review = |id: &str| Location::Checkout {
        root: "shop".into(),
        remote: crate::remote::Remote {
            project: crate::remote::Project {
                provider: crate::remote::Provider::GitHub,
                instance: "https://github.com".into(),
                path: "a/shop".into(),
            },
            target: crate::remote::Target::Review(4),
        },
        comparison: Compare {
            base: "main".into(),
            target: id.into(),
        },
    };
    Places::activate(&mut list, review("a"));
    Places::activate(&mut list, view("HEAD"));
    assert_eq!(list[0].saved, [review("a"), view("v1")]);
    Places::activate(&mut list, review("b"));
    assert_eq!(list[0].saved, [view("v1")]);
    let entry: Vec<Entry> = serde_json::from_slice(&serde_json::to_vec(&list)?)?;
    assert_eq!(entry, list);
    Ok(())
}
