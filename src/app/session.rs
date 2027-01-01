use super::*;
use crate::{
    location::Place,
    overlap::{Overlaps, Remaining},
};
use std::collections::{HashSet, VecDeque};

// A jump survives a refresh, but a sidebar press while loading must
// prevent the destination from taking keyboard focus back.
pub(super) struct Arrival {
    pub jump: Jump,
    pub focus: bool,
    pub from: Option<crate::track::Reading>,
    // What the reader typed on the way. It goes in once the caret is there.
    pub typed: Vec<eframe::egui::Event>,
}

impl From<Jump> for Arrival {
    fn from(jump: Jump) -> Self {
        Self {
            jump,
            focus: true,
            from: None,
            typed: vec![],
        }
    }
}

// A session is moved out of the window as a unit. Keep the rendered text,
// layout and navigation state together so a return doesn't need a worker
// round trip. Only the active session has a watcher and language servers.
pub(super) struct Session {
    pub location: Location,
    // The top of the worktree around a file opened on its own.
    pub worktree: Option<PathBuf>,
    pub inspection: Option<log::Inspection>,
    // Those that took changes away while this was open, the latest first.
    pub commits: Vec<crate::history::Commit>,
    // Files that were changed at some point and are not any more.
    pub left: HashSet<String>,
    pub tracking: checkout::Tracking,
    // Mainline ref and its actual common ancestor with the worktree.
    pub default_branch: Option<(String, String)>,
    pub s: Option<Arc<Snapshot>>,
    // The last completed check belongs to this comparison, including
    // while it is suspended, being retried or shown alongside disk files.
    pub issue: Option<(crate::jobs::Issue, String)>,
    pub disk_warning: Option<String>,
    // F4 goes through this one. The uses of a name take the place of a text
    // search until the reader asks for that again, and the other way around.
    pub search: results::Search,
    pub other_search: results::Search,
    pub list: file_list::FileList,
    pub marks: crate::marks::Marks,
    pub stats: Arc<Stats>,
    // Or counting failed.
    pub counted: bool,
    pub remaining: Arc<Remaining>,
    pub overlaps: Overlaps,
    /// Not everything that moved is known.
    pub partial: bool,
    pub repeats: Arc<crate::repeats::Repeats>,
    pub current: Option<Hit>,
    // Following a definition or search result need not move the comparison.
    pub route: Route,
    pub doc: Option<Document>,
    /// The file on another computer that the reader asked for although it is
    /// large.
    pub download: Option<String>,
    // Where the file leads if it is a link, known once it has been read.
    pub link: Option<crate::document::Link>,
    pub view: View,
    pub file_mode: Mode,
    pub block: usize,
    pub pending: Option<Arrival>,
    pub history: visit::History,
    pub bookmark: Option<Arc<Bookmark>>,
    pub archive: archive::Place,
    pub archives: crate::pages::archive::Stack,
    /// The table around the value that is open.
    pub table: Option<Box<crate::table::Table>>,
    pub passwords: crate::pages::secret::Passwords,
    pub forward: visit::History,
}

// Menus and version labels name the actual endpoint. Back, pins and
// recent projects keep the original intent from the location.
fn resolved<'a>(location: &'a Location, s: Option<&'a Snapshot>) -> Option<&'a Compare> {
    s.and_then(|s| s.automatic.as_ref())
        .map(|a| &a.view)
        .or_else(|| location.comparison())
}

pub(super) fn file_labels<'a>(
    location: &'a Location,
    hit: Option<&Hit>,
    s: Option<&'a Snapshot>,
) -> [&'a str; 2] {
    if hit.is_some_and(|h| h.external) {
        ["Read-only"; 2]
    } else if hit.is_some_and(|h| h.in_comparison(s)) {
        side_labels(location, s)
    } else {
        ["On disk"; 2]
    }
}

pub(super) fn side_labels<'a>(location: &'a Location, s: Option<&'a Snapshot>) -> [&'a str; 2] {
    use crate::git::{PARENT, ref_label as short};
    if let Some(remote) = location.remote() {
        return match remote.target {
            crate::remote::Target::Review(_) => ["Base", "Head"],
            crate::remote::Target::Commit(_) => ["First parent", "Commit"],
            crate::remote::Target::Branch(_) => ["Base", "Snapshot"],
        };
    }
    let Some(cmp) = resolved(location, s) else {
        return ["Before", "After"];
    };
    // Keep version controls compact even for generated branch names.
    let before = match cmp.base.as_str() {
        "" => "Base",
        branch if cmp.automatic() || crate::git::branch_ref(branch) => "Branch point",
        name if short(name).len() <= 16 => short(name),
        _ => "Before",
    };
    let after = match cmp.target.as_str() {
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

impl Session {
    pub fn new(location: Location) -> Self {
        let all = !location.empty() && (location.folder() || location.snapshot_only());
        // Nobody looked yet whether another computer has one.
        let here = location.host().is_none();
        let worktree = location.single_file().filter(|_| here).and_then(|file| {
            let mut above = file.ancestors().skip(1);
            above.find(|dir| dir.join(".git").exists())
        });
        let worktree = worktree.map(Path::to_owned);
        Self {
            location,
            worktree,
            inspection: None,
            commits: vec![],
            left: Default::default(),
            tracking: Default::default(),
            default_branch: None,
            s: None,
            issue: None,
            disk_warning: None,
            search: Default::default(),
            other_search: Default::default(),
            list: file_list::FileList::new(all),
            marks: Default::default(),
            stats: Default::default(),
            counted: false,
            remaining: Default::default(),
            overlaps: Default::default(),
            partial: false,
            repeats: Default::default(),
            current: None,
            route: Route::File,
            doc: None,
            download: None,
            link: None,
            file_mode: Mode::Compare,
            block: 0,
            view: Default::default(),
            history: Default::default(),
            bookmark: None,
            archive: Default::default(),
            archives: Vec::new(),
            table: None,
            passwords: Default::default(),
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

    // The unit one window owns. Looking at a commit stays inside it.
    pub fn place(&self) -> Place {
        self.origin().place()
    }

    // The files may still be compared when the reader switches away.
    pub fn preview_complete(&self) -> bool {
        self.tracking.next.is_some() && self.counted
    }

    // The full listing follows the right endpoint. A revision never
    // silently falls back to files in the surrounding checkout.
    pub fn snapshot(&self) -> bool {
        self.location.remote().is_some() || self.location.comparison().is_some_and(|c| !c.live())
    }

    pub fn snapshot_only(&self) -> bool {
        self.location.snapshot_only() || self.comparison().is_some_and(Compare::snapshot_only)
    }

    pub fn has_comparison(&self) -> bool {
        self.location.scanned() && !self.snapshot_only()
    }

    /// Why the computer with these files can't be reached.
    pub fn offline(&self) -> Option<String> {
        crate::ssh::problem(self.location.host()?)
    }

    pub fn disk_list(&self) -> bool {
        self.list.all() && !self.snapshot()
    }

    /// Whether unfolding a folder of the list looks into it only then.
    pub fn lists_on_demand(&self) -> bool {
        self.disk_list() || self.list.all() && self.s.as_ref().is_some_and(|s| s.unlisted)
    }

    // The folder stands in for a comparison that isn't there yet.
    pub fn on_disk(&self) -> bool {
        !self.snapshot() && (self.list.all() || self.s.is_none())
    }

    pub fn leave_text(&mut self) {
        self.view.release_cursor();
        if let Some(arrival) = &mut self.pending {
            arrival.focus = false;
            arrival.typed.clear();
        }
    }

    pub fn files(&self, disk: bool) -> Option<crate::files::Files> {
        if disk {
            if self.location.empty() {
                return None;
            }
            Some(crate::files::Files::Folder(self.location.root()?.into()))
        } else {
            self.s.clone().map(crate::files::Files::Comparison)
        }
    }

    // Where the names in the open file lead. A file on its own has no project
    // to look in. An external source belongs to the comparison that led there.
    pub fn project(&self) -> Option<crate::files::Files> {
        if self.location.single_file().is_some() {
            return None;
        }
        let hit = self.current.as_ref()?;
        self.files(hit.disk && !(hit.external && self.s.is_some()))
    }

    pub fn around(&self) -> &'static str {
        if self.worktree.is_some() {
            "Open worktree"
        } else {
            "Open folder"
        }
    }

    // The folder on disk that a file or folder is in. The older of two still
    // has what is missing in the newer one.
    pub fn folder(&self, path: &str, base: bool) -> Option<&Path> {
        let newer = self.location.root();
        let older = self.s.as_ref().and_then(|s| {
            let folder = s.folder(true)?;
            let older = base
                || match s.changes.get(path) {
                    Some(change) => change.kind == 'D',
                    // Only files are compared. Ask the disk about a folder.
                    None => !newer?.join(crate::files::relative(path)).exists(),
                };
            older.then_some(folder)
        });
        older.or(newer)
    }

    // Whether Git can say more about this comparison.
    pub fn in_git(&self) -> bool {
        self.s.as_ref().is_some_and(|s| s.in_git())
    }

    // Whether the open file is the one on disk, or can be opened as such.
    pub fn local(&self) -> bool {
        self.disk() || !self.snapshot()
    }

    pub fn disk(&self) -> bool {
        self.current.as_ref().is_some_and(|h| h.disk)
    }

    pub fn in_comparison(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|h| h.in_comparison(self.s.as_deref()))
    }

    /// The file that Git has the lines on screen under, if they are in this
    /// project. An unchanged link shows those of its target.
    pub(super) fn origin_path(&self) -> Option<String> {
        let link = self.link.as_ref().filter(|_| self.change().is_none());
        match link.and_then(|link| link.file.as_ref()) {
            Some(file) => {
                let inside = file.strip_prefix(&self.s.as_ref()?.root).ok()?;
                crate::files::display(inside).map(Into::into)
            }
            None => Some(self.current.as_ref()?.path.clone()),
        }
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

    /// For each version on screen, whether it comes from somewhere other than
    /// a file on disk.
    pub fn stored(&self) -> [Option<bool>; 2] {
        let Some(hit) = &self.current else {
            return [None; 2];
        };
        let change = self.change();
        let mode = self.entry_only().unwrap_or(self.view.mode);
        let shown = mode.sides(change.map_or('=', |c| c.kind));
        [0, 1].map(|side| {
            let exists = shown[side]
                && change.is_none_or(|c| c.modes[side] != crate::git::GITLINK)
                && !matches!(self.doc, Some(Document::Missing));
            let folder = || (self.s.as_ref()).is_none_or(|s| s.folder(side == 0).is_some());
            let here = || self.location.host().is_none() && (hit.disk || folder());
            exists.then(|| self.archive.inside() || !here())
        })
    }

    /// Whether the version to save a copy of is the older one. The one being
    /// read comes first.
    pub fn stored_base(&self) -> Option<bool> {
        // An entry of an archive is saved as it was before it was encrypted.
        if let Some(Document::Error { error, .. }) = &self.doc
            && let Some(locked) = error.downcast_ref::<crate::pages::secret::Locked>()
            && locked.entry.is_some()
        {
            return None;
        }
        let stored = self.stored();
        let first = self.active_base();
        [first, !first]
            .into_iter()
            .find(|&base| stored[usize::from(!base)] == Some(true))
    }

    /// What saving this version is called.
    pub fn save_title(&self, side: usize) -> std::borrow::Cow<'static, str> {
        let both = self.stored().iter().all(Option::is_some);
        archive::save_title(both.then(|| self.file_labels()[side]))
    }

    /// Reads what is open.
    pub fn request(&self) -> Option<crate::document::Request> {
        let hit = self.current.as_ref()?;
        let entry = self.archive.entry.as_ref();
        let values = entry
            .zip(self.table.as_ref())
            .and_then(|(entry, table)| table.selected_values(&entry.location));
        // Limit the reader and file watch to the external file’s parent.
        // Project searches and the language server stay rooted at the caller.
        let (files, path) = match hit.external_file() {
            Some((root, name)) => (crate::files::Files::Folder(root), name.to_owned()),
            None => (self.files(hit.disk)?, hit.path.clone()),
        };
        Some(crate::document::Request {
            read_only: hit.external || self.location.host().is_some(),
            download: self.download.as_ref() == Some(&hit.path),
            passwords: self.passwords.clone(),
            members: self.archive.path.clone(),
            entry: entry.cloned(),
            values,
            archives: self.archives.clone(),
            options: self.view.options,
            link: self.link.clone(),
            ..crate::document::Request::new(files, path, self.view.mode)
        })
    }

    pub fn file_labels(&self) -> [&str; 2] {
        file_labels(&self.location, self.current.as_ref(), self.s.as_deref())
    }
    pub fn comparison(&self) -> Option<&Compare> {
        resolved(&self.location, self.s.as_deref())
    }
    pub fn side_labels(&self) -> [&str; 2] {
        side_labels(&self.location, self.s.as_deref())
    }

    pub fn only(&self) -> Option<Mode> {
        self.only_for(self.current.as_ref()?)
    }

    pub fn only_for(&self, hit: &Hit) -> Option<Mode> {
        let change = hit.change(self.s.as_deref());
        if self.snapshot_only() || (hit.disk && change.is_none()) {
            Some(Mode::Current)
        } else {
            change.and_then(|c| Mode::only(c.kind))
        }
    }

    fn suspend(&mut self) {
        self.marks.release();
        // Those on another computer may be out of reach by then.
        let disk = self.disk_list() && self.location.host().is_none();
        self.list.suspend(disk);
        self.archives.clear();
        self.table = None;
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
pub(super) struct Recent(VecDeque<Session>);

impl Recent {
    pub fn iter(&self) -> impl Iterator<Item = &Session> {
        self.0.iter()
    }

    // Ctrl+W can reopen the working comparison of a different worktree.
    // Carry that worktree's own history over, including its last range.
    pub fn leave_comparison(&mut self, location: &Location) -> visit::History {
        if let Some(r) = self.0.iter_mut().find(|r| r.origin() == location) {
            r.leave_comparison()
        } else {
            Session::new(location.clone()).leave_comparison()
        }
    }

    pub fn forget(&mut self, place: &Place) {
        self.0.retain(|r| r.place() != *place);
    }

    pub fn switch(&mut self, current: &mut Session, location: Location, how: &Switch) {
        if current.inspection.is_none() && current.location.same_view(&location) {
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
                    None => r.location.same_view(&location),
                    Some(i) => matches!(how, Switch::Recent) && i.original == location,
                })
                .and_then(|i| self.0.remove(i))
        };
        let next = if let Some(mut prior) = prior {
            if prior.inspection.is_none() {
                prior.location = location;
            }
            prior
        } else {
            Session::new(location)
        };
        let mut old = std::mem::replace(current, next);
        // They are of use until the reader goes to another place.
        let passwords = std::mem::take(&mut old.passwords);
        if old.place() == current.place() {
            current.passwords = passwords;
        }
        const MAX_PATHS: usize = 500_000;
        // A temporary commit belongs to its original comparison. Only
        // park it when leaving that comparison for a different place.
        let keep = old.inspection.is_none()
            || matches!(how, Switch::Open | Switch::Recent)
                && !old.origin().same_view(&current.location);
        if keep
            && !old.location.empty()
            && (!old.location.scanned() || old.s.is_some() || old.current.is_some())
        {
            // Empty folders and projects too large to keep rendered still
            // participate in this window's Ctrl+Tab order.
            if old.paths() > MAX_PATHS {
                old = Session::new(old.origin().clone());
            } else {
                old.suspend();
            }
            self.0.retain(|r| {
                r.inspection.is_some() != old.inspection.is_some()
                    || !r.origin().same_view(old.origin())
            });
            self.0.push_front(old);
            // Bound both the number of open documents and the combined
            // size of repository listings, even with mass imports.
            while self.0.len() > 5 || self.0.iter().map(Session::paths).sum::<usize>() > MAX_PATHS {
                // Keep a session with progress ahead of a quick look at a
                // different branch. The most recent stop still owns Ctrl+Tab.
                let empty = self.0.iter().rposition(|r| r.marks.active.is_empty());
                self.0
                    .remove(empty.filter(|&i| i > 0).unwrap_or(self.0.len() - 1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Text, selection::Selection};

    fn session(root: &str) -> Session {
        let mut r = Session::new(Location::local(
            root.into(),
            Some(Compare {
                base: "refs/heads/main".into(),
                target: String::new(),
            }),
        ));
        let s = Arc::new(Snapshot {
            root: root.into(),
            left: crate::git::Left::Revision("base".into()),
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
        r.list.refilter(None, |f| f.query = "main".into());
        let tree = r.list.filter().build(
            &s,
            &Default::default(),
            &r.remaining,
            &r.repeats,
            Default::default(),
        );
        let rows = tree.rows(&Default::default(), false);
        r.list.receive(&Context::default(), tree, rows);
        r.s = Some(s);
        r.current = Some(Hit::file("src/main.rs"));
        r
    }

    #[test]
    fn passwords_stay_in_their_place() {
        let mut recent = Recent::default();
        let mut active = session("first");
        let opened = |_: &str| Ok(crate::pages::secret::Attempt::Opened(()));
        active.passwords.enter("secret".into());
        let locked = crate::pages::secret::Locked::with(None, None);
        active.passwords.open(locked, opened).unwrap();
        let other = |root: &str, base: &str| {
            let compare = Compare::since(base);
            Location::local(root.into(), Some(compare))
        };
        recent.switch(&mut active, other("first", "HEAD"), &Switch::Compare);
        assert!(active.passwords.any());
        recent.switch(&mut active, other("second", "HEAD"), &Switch::Open);
        assert!(!active.passwords.any());
        assert!(recent.iter().all(|r| !r.passwords.any()));
    }

    #[test]
    fn switch_restores_the_rendered_review_before_git_responds() {
        let mut recent = Recent::default();
        let mut active = session("first");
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
        assert!(active.s.is_none() && active.list.rows().is_empty() && active.doc.is_none());
        assert!(!active.list.filter().active());
        recent.switch(&mut active, session("first").location, &Switch::Open);
        assert!(Arc::ptr_eq(active.s.as_ref().unwrap(), &snapshot));
        assert!(matches!(active.doc, Some(Document::Text(t)) if Arc::ptr_eq(&text, &t)));
        assert_eq!(active.current.unwrap().path, "src/main.rs");
        assert_eq!(active.list.rows()[1].path.as_ref(), "src/main.rs");
        assert_eq!(active.list.filter().query, "main");
        assert_eq!(active.view.top(), 1);
        assert_eq!(active.view.selection.unwrap().head, (1, 2));
        assert!(active.view.split);
        assert_eq!(
            recent.iter().map(Session::origin).collect::<Vec<_>>(),
            [&Location::local("second".into(), None)]
        );
    }

    #[test]
    fn two_ranges_in_one_worktree_restore_independent_views() {
        let mut active = session("repo");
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
        active.s = session("repo").s;
        active.list.refilter(None, |f| f.query = "tests".into());
        recent.switch(&mut active, live, &Switch::Open);
        assert_eq!(active.list.filter().query, "main");
        recent.switch(
            &mut active,
            Location::local("repo".into(), commit),
            &Switch::Open,
        );
        assert_eq!(active.list.filter().query, "tests");
    }

    #[test]
    fn the_older_folder_has_what_the_newer_one_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let [before, after] = ["a", "b"].map(|name| dir.path().join(name));
        for folder in [before.join("gone"), before.join("both"), after.join("both")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mut r = Session::new(Location::Pair(crate::pair::Pair {
            before: before.clone(),
            after: after.clone(),
            folders: true,
        }));
        let gone = crate::git::Change {
            kind: 'D',
            ..Default::default()
        };
        r.s = Some(Arc::new(Snapshot {
            left: crate::git::Left::Folder(before.clone()),
            changes: BTreeMap::from([("gone/file".into(), gone)]),
            ..Default::default()
        }));
        for (path, root) in [("gone", &before), ("gone/file", &before), ("both", &after)] {
            assert_eq!(r.folder(path, false), Some(root.as_path()));
        }
        std::fs::create_dir(after.join("gone")).unwrap();
        assert_eq!(r.folder("gone", false), Some(after.as_path()));
    }

    #[test]
    fn a_file_on_its_own_has_no_project_to_ask_about() {
        let mut r = session("repo");
        assert!(r.project().is_some());
        r.location = Location::file("repo/src/main.rs".into());
        r.current.as_mut().unwrap().disk = true;
        assert!(r.project().is_none());
    }

    #[test]
    fn bounded_recency_and_range_changes() {
        let mut recent = Recent::default();
        let mut active = session("0");
        for i in 1..=6 {
            let name = i.to_string();
            recent.switch(
                &mut active,
                Location::local(name.clone().into(), None),
                &Switch::Open,
            );
            active = session(&name);
        }
        assert_eq!(recent.0.len(), 5);
        assert_eq!(
            recent.0.back().unwrap().location.root(),
            Some(Path::new("1"))
        );
        recent.switch(&mut active, session("1").location, &Switch::Open);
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
