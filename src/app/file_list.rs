//! The list of files beside the page. The filter, the folds and the order
//! decide what is listed. They change only here, where the rows follow.
use super::*;
use crate::work::Work;
use sidebar::ROW;
use std::collections::{HashMap, VecDeque};
use tree::Order;

/// The row that the arrow keys have reached from the filter field.
#[derive(Default)]
pub(super) struct Cursor {
    pub row: Option<usize>,
    // Select this folder as soon as it is listed.
    folder: Option<String>,
    // Expanding a directory can require another disk listing. Preserve the
    // order of Left/Right and vertical movement across that boundary.
    pending: VecDeque<Key>,
}

impl Cursor {
    pub fn cancel_open(&mut self) {
        if self.pending.back() == Some(&Key::Enter) {
            self.pending.pop_back();
        }
    }

    fn reanchor(&mut self, ctx: &Context, old: &[tree::Row], rows: &[tree::Row]) {
        if let Some(folder) = self.folder.take() {
            self.row = (rows.iter()).position(|row| row.folder && *row.path == *folder);
        } else if let Some(old) = self.row.and_then(|i| old.get(i)) {
            self.row = rows
                .iter()
                .position(|row| row.path == old.path && row.folder == old.folder);
            if self.row.is_none() {
                self.pending.clear();
                ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            }
        }
    }

    pub(super) fn capture(&mut self, ui: &Ui) {
        use Key::*;
        ui.input_mut(|i| {
            i.events.retain(|e| {
                let Some((key, Modifiers::NONE, _)) = keys::press(e) else {
                    return true;
                };
                let take = match key {
                    ArrowUp | ArrowDown | PageUp | PageDown | Enter => true,
                    // Until a row is selected, Left and Right edit the filter.
                    ArrowLeft | ArrowRight => self.row.is_some() || !self.pending.is_empty(),
                    _ => false,
                };
                if take {
                    self.pending.push_back(key);
                }
                !take
            });
        });
    }
}

pub(super) struct FileList {
    filter: tree::Filter,
    tree: Tree,
    rows: Vec<tree::Row>,
    // What Git last said about each file on disk. It answers after the rows are
    // there, and again for every list of them.
    ignored: HashMap<Arc<str>, bool>,
    // The rows for the last choice are on their way.
    filtering: bool,
    // Some of them are here, and the search goes on since then.
    searching: Option<Instant>,
    // The order of a review while the sidebar shows disk or a snapshot.
    changes: Work<Box<Tree>>,
    expansions: [tree::Expansion; 3],
    pub cursor: Cursor,
    // Scroll to the open file once it is listed.
    reveal: bool,
    // It changed from one list to the other, whose rows are on their way.
    turned: bool,
    scroll_to: Option<usize>,
    reset_scroll: bool,
    // The first row in view, and how far a new listing moved it.
    pub top_row: usize,
    top_moved: isize,
}

impl FileList {
    pub fn new(all: bool) -> Self {
        Self {
            filter: tree::Filter {
                all,
                ..Default::default()
            },
            tree: Default::default(),
            rows: vec![],
            ignored: Default::default(),
            filtering: false,
            searching: None,
            changes: Default::default(),
            expansions: Default::default(),
            cursor: Default::default(),
            reveal: false,
            turned: false,
            scroll_to: None,
            reset_scroll: true,
            top_row: 0,
            top_moved: 0,
        }
    }

    pub fn filter(&self) -> &tree::Filter {
        &self.filter
    }

    /// Whether this is every file and not only the changed ones.
    pub fn all(&self) -> bool {
        self.filter.all
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn rows(&self) -> &[tree::Row] {
        &self.rows
    }

    pub fn filtering(&self) -> bool {
        self.filtering
    }

    /// Since when it has been looking for more rows than there are.
    pub fn searching(&self) -> Option<Instant> {
        self.searching
    }

    /// The same, but only for what the reader calls a filter.
    pub fn applying_filter(&self) -> bool {
        self.filtering && self.filter.active()
    }

    fn folds(&self) -> usize {
        if self.filter.active() {
            1
        } else if self.filter.all {
            2
        } else {
            0
        }
    }

    /// The changed files in the order of a review, once that is known.
    pub fn changes(&self) -> Option<&Tree> {
        if self.filter.all {
            self.changes.get().map(Box::as_ref)
        } else {
            Some(&self.tree)
        }
    }

    pub fn changes_outdated(&mut self) {
        self.changes = Default::default();
    }

    /// The next listing brings the open file into view.
    pub fn reveal_next(&mut self) {
        self.reveal = true;
    }

    /// Show the top of the next listing.
    pub fn start_at_top(&mut self) {
        self.reset_scroll = true;
    }

    pub fn suspend(&mut self, disk: bool) {
        self.changes_outdated();
        self.cursor = Default::default();
        // Disk results are rebuilt from the filesystem on return.
        if disk {
            self.tree = Default::default();
            self.rows = vec![];
        }
    }

    // Everything that belonged to the previous choice of files.
    fn start_over(&mut self) {
        self.changes_outdated();
        self.cursor = Default::default();
        self.expansions[1] = Default::default();
        self.reset_scroll = true;
        self.reveal = !self.filter.active();
    }

    /// Whether it turned from the changed files to all of them or back.
    pub fn refilter(
        &mut self,
        s: Option<&Snapshot>,
        change: impl FnOnce(&mut tree::Filter),
    ) -> bool {
        let all = self.filter.all;
        change(&mut self.filter);
        self.start_over();
        if self.filter.all == all {
            return false;
        }
        self.rows.clear();
        self.turned = true;
        let old = std::mem::take(&mut self.tree);
        let complete = s.is_some_and(|s| s.changes.len() == old.files.len());
        if !all && complete && !self.filtering && !self.filter.active() {
            self.changes = Work::Ready(Box::new(old));
        }
        true
    }

    pub fn receive(&mut self, ctx: &Context, tree: Tree, rows: Vec<tree::Row>) {
        self.cursor.reanchor(ctx, &self.rows, &rows);
        self.tree = tree;
        self.replace_rows(rows);
        self.filtering = false;
        self.turned = false;
    }

    // A file that Git hasn't spoken about yet goes with its folder.
    fn mark_ignored(&mut self) {
        let mut folders = vec![];
        for row in &mut self.rows {
            folders.truncate(row.indent);
            let around = folders.last().is_some_and(|&ignored| ignored);
            row.ignored = self.ignored.get(&row.path).copied().unwrap_or(around);
            folders.push(row.ignored);
        }
    }

    /// Where to scroll before drawing, from where it is now. New files appear
    /// at the top of a list that is there, unless it has to keep still.
    pub fn scroll(&mut self, top: f32, height: f32, still: bool) -> f32 {
        let moved = std::mem::take(&mut self.top_moved) as f32 * ROW;
        let reset = self.reset_scroll && !self.filtering;
        self.reset_scroll &= !reset;
        let offset = if !reset && (top > 0. || still) {
            (top + moved).max(0.)
        } else {
            0.
        };
        if let Some(i) = self.scroll_to.take() {
            let y = i as f32 * ROW;
            let height = height.max(ROW);
            if y < offset || y + ROW > offset + height {
                return (y - height * 0.4).max(0.);
            }
        }
        offset
    }

    // Files can join or leave the list at any time. What is in view stays
    // where it is, as far as it is still listed.
    fn replace_rows(&mut self, rows: Vec<tree::Row>) {
        let place = |old: &tree::Row| {
            let same = |row: &tree::Row| row.path == old.path && row.folder == old.folder;
            rows.iter().position(same)
        };
        if !self.reset_scroll {
            let view = self.rows.iter().enumerate().skip(self.top_row).take(50);
            let mut moves = view.filter_map(|(i, old)| Some(place(old)? as isize - i as isize));
            let moved = if self.tree.order == Order::Size {
                // A file that grows leaves the ones around it.
                let mut moves: Vec<_> = moves.collect();
                moves.sort_unstable();
                moves.get(moves.len() / 2).copied()
            } else {
                moves.next()
            };
            let moved = moved.unwrap_or(0);
            // Another listing can arrive before this one is drawn.
            self.top_row = self.top_row.saturating_add_signed(moved);
            self.top_moved += moved;
        }
        self.rows = rows;
    }
}

impl Session {
    pub(super) fn ignored(&mut self, known: Vec<(Arc<str>, bool)>) {
        self.list.ignored.extend(known);
        self.mark_ignored();
    }

    fn mark_ignored(&mut self) {
        // A snapshot has files whatever Git ignores on disk.
        if self.disk_list() {
            self.list.mark_ignored();
        }
    }

    // Whether the open file is in the list and in view from the next frame.
    fn reveal_listed(&mut self) -> bool {
        let disk = self.disk_list();
        let list = &mut self.list;
        if list.filtering || !std::mem::take(&mut list.reveal) {
            return false;
        }
        let Some(hit) = &self.current else {
            return false;
        };
        let folds = &mut list.expansions[list.folds()];
        if list.tree.reveal(&hit.path, folds, list.filter.all) {
            list.rows = list.tree.rows(folds, list.filter.all);
            if disk {
                list.mark_ignored();
            }
        }
        // A group of repeated edits stands for its files while it is folded.
        let file = list.tree.position(&hit.path);
        list.scroll_to = file.and_then(|i| {
            list.rows.iter().position(|row| {
                row.files.contains(&i) && !row.open && (!row.folder || row.group.is_some())
            })
        });
        list.scroll_to.is_some()
    }

    fn expand_path(&mut self) -> bool {
        self.lists_on_demand()
            && !self.list.filter.active()
            && (self.current.as_ref())
                .is_some_and(|hit| self.list.expansions[2].expand_to(&hit.path))
    }

    // A disk listing must never wait for Git. Only prepare the other
    // order when the open file actually has review actions.
    pub(super) fn prepare_changes(&mut self, ctx: &Context, order: Order) {
        if !matches!(self.list.changes, Work::Empty) {
            return;
        }
        let Some(s) = &self.s else { return };
        let mut filter = self.list.filter.clone();
        filter.all = false;
        let small = s.changes.len() <= 512;
        let s = s.clone();
        let remaining = self.remaining.clone();
        let repeats = self.repeats.clone();
        let build =
            move || Box::new(filter.build(&s, &Default::default(), &remaining, &repeats, order));
        self.list.changes = if small {
            Work::Ready(build())
        } else {
            Work::background(ctx, move |_| build())
        };
    }

    pub(super) fn tree_hit(&self, path: &str) -> Hit {
        Hit {
            disk: self.disk_list(),
            ..Hit::file(path)
        }
    }
}

impl App {
    pub(super) fn list_mode(&self) -> Mode {
        if self.session.list.all() {
            Mode::Current
        } else {
            Mode::Compare
        }
    }

    /// Ask for the rows again. The ones on screen stay until they are there.
    pub(super) fn list_files(&mut self) {
        let r = &mut self.session;
        if let Some(files) = r.files(r.disk_list()) {
            if r.list.reveal {
                r.expand_path();
            }
            r.list.filtering = true;
            r.list.searching = None;
            self.jobs.filter(crate::jobs::Listing {
                files,
                filter: r.list.filter.clone(),
                order: self.preferences.order,
                expansion: r.list.expansions[r.list.folds()].clone(),
                remaining: r.remaining.clone(),
                repeats: r.repeats.clone(),
                reviewed: if r.list.filter.hides_reviewed() {
                    r.marks.active.clone()
                } else {
                    Default::default()
                },
            });
        } else {
            r.list.filtering = false;
            r.list.searching = None;
            self.jobs.clear_filter();
        }
    }

    pub(super) fn files_listed(
        &mut self,
        ctx: &Context,
        tree: Tree,
        rows: Vec<tree::Row>,
        more: bool,
    ) {
        self.session.list.receive(ctx, tree, rows);
        self.session.mark_ignored();
        self.session.list.searching =
            more.then(|| self.session.list.searching.unwrap_or_else(Instant::now));
        self.session.reveal_listed();
        self.begin();
        let list = &mut self.session.list;
        list.scroll_to = list.cursor.row.or(list.scroll_to);
    }

    /// The rows stay as they are. Without any for all files yet, the changed
    /// ones are still here.
    pub(super) fn not_listed(&mut self, reason: String) {
        let lost = self.session.offline().is_some();
        let list = &mut self.session.list;
        list.filtering = false;
        list.searching = None;
        if list.turned && list.all() && self.session.s.is_some() {
            self.show_all(false);
            self.warn(format!("All files could not be listed · {reason}"));
        } else {
            list.tree.warning = (!lost).then_some(reason);
        }
        self.begin();
    }

    /// The changes are the same, but not their order or groups.
    pub(super) fn changes_reordered(&mut self) {
        if self.session.list.all() {
            self.session.list.changes_outdated();
        } else {
            self.list_files();
        }
    }

    pub(super) fn marks_changed(&mut self) {
        if self.session.list.filter.hides_reviewed() {
            self.list_files();
        }
    }

    /// List other files, from the top.
    pub(super) fn refilter(&mut self, change: impl FnOnce(&mut tree::Filter)) {
        let r = &mut self.session;
        if r.list.refilter(r.s.as_deref(), change) {
            r.leave_text();
            // F4 follows the previous search, even if Reveal switches lists.
            // Disk results may need rechecking once we stop watching the tree.
            if r.search.disk && !r.disk_list() {
                r.search.changed();
            }
        }
        self.list_files();
    }

    pub(super) fn show_all(&mut self, all: bool) {
        self.refilter(|f| f.all = all);
    }

    pub(super) fn filter_folder(&mut self, path: &str) {
        self.refilter(|f| f.query = format!("./{path}/"));
    }

    pub(super) fn sort(&mut self, order: Order) {
        self.preferences.order = order;
        self.session.list.start_over();
        self.list_files();
        // The largest changes are at the top, wherever the open file is.
        self.session.list.reveal &= order != Order::Size;
    }

    pub(super) fn refold(&mut self, change: impl FnOnce(&mut tree::Expansion)) {
        let on_demand = self.session.lists_on_demand();
        let list = &mut self.session.list;
        let folds = &mut list.expansions[list.folds()];
        change(folds);
        if list.filtering || on_demand {
            self.list_files();
        } else {
            list.rows = list.tree.rows(folds, list.filter.all);
        }
    }

    /// Scroll to the open file as soon as it is listed. False if it isn't yet.
    pub(super) fn reveal_file(&mut self) -> bool {
        let r = &mut self.session;
        r.list.reveal = true;
        if r.expand_path() {
            self.list_files();
            return false;
        }
        r.reveal_listed()
    }

    pub(super) fn reveal_current(&mut self) {
        self.sidebar_hidden = false;
        if self.reveal_file() {
            return;
        }
        // Unchanged paths live only in the full list and deletions only
        // in Changes. Clear filters in the list that needs to reveal it.
        let r = &self.session;
        let all = r.change().is_none_or(|c| r.list.all() && c.kind != 'D');
        if r.list.all() != all || r.list.filter.active() {
            self.refilter(|f| {
                f.all = all;
                f.clear();
            });
        }
    }

    /// Select a folder of this project in the list of all files.
    pub(super) fn show_folder(&mut self, path: &str) {
        self.sidebar_hidden = false;
        let r = &mut self.session;
        r.leave_text();
        r.list.expansions[2].expand_to(&format!("{path}/"));
        self.refilter(|f| {
            f.all = true;
            f.query.clear();
        });
        self.session.list.reveal = false;
        self.session.list.cursor.folder = Some(path.to_owned());
        self.focus_filter = true;
    }

    pub(super) fn tree_input(&mut self, field: &Response) {
        if !field.has_focus() || field.clicked() {
            self.session.list.cursor = Default::default();
            return;
        }
        while !self.session.list.filtering
            && let Some(key) = self.session.list.cursor.pending.pop_front()
        {
            let rows = &self.session.list.rows;
            let Some(last) = rows.len().checked_sub(1) else {
                continue;
            };
            let current = self.session.list.cursor.row.filter(|i| *i <= last);
            let i = match current {
                Some(i) => i,
                None if key == Key::Enter => rows.iter().position(|r| !r.folder).unwrap_or(0),
                None => 0,
            };
            let row = &rows[i];
            let step = if matches!(key, Key::PageDown | Key::PageUp) {
                let height = field.ctx.content_rect().bottom() - field.rect.bottom();
                ((height / ROW) as usize).max(1)
            } else {
                1
            };
            let next = match key {
                Key::ArrowDown | Key::PageDown => current.map_or(step - 1, |i| i + step).min(last),
                Key::ArrowUp | Key::PageUp => current.unwrap_or(rows.len()).saturating_sub(step),
                Key::ArrowLeft if !row.open => rows[..i]
                    .iter()
                    .rposition(|r| r.indent < row.indent)
                    .unwrap_or(i),
                Key::ArrowRight if row.open || !row.folder => {
                    i + usize::from(rows.get(i + 1).is_some_and(|r| r.indent > row.indent))
                }
                Key::Enter if !row.folder => {
                    field.surrender_focus();
                    self.open(self.session.tree_hit(&row.path), self.list_mode());
                    self.session.list.cursor = Default::default();
                    return;
                }
                _ if row.link.is_some() => {
                    let path = row.path.clone();
                    self.follow_row(&path);
                    return;
                }
                _ => {
                    let path = row.path.to_string();
                    self.refold(|f| f.toggle(path));
                    i
                }
            };
            self.session.list.cursor.row = Some(next);
            self.session.list.scroll_to = Some(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receive(list: &mut FileList, files: &[&str], order: Order) {
        let mut s = Snapshot::default();
        let mut lines = crate::overlap::Remaining::new();
        for (i, path) in files.iter().enumerate() {
            let path = format!("{path}.rs");
            s.changes.insert(path.clone(), Default::default());
            lines.insert(path, files.len() - i);
        }
        let none = Default::default();
        let tree = (list.filter).build(&s, &none, &lines, &Default::default(), order);
        let rows = tree.rows(&list.expansions[0], false);
        list.receive(&Context::default(), tree, rows);
    }

    #[test]
    fn rows_in_view_stay_while_files_come_go_and_grow() {
        let mut list = FileList::new(false);
        receive(&mut list, &["b", "c", "d", "e", "f"], Order::Size);
        assert_eq!(list.scroll(ROW, 100., true), 0.);
        list.top_row = 1;
        // The first row in view leaves for the top, before anything is drawn.
        receive(&mut list, &["c", "b", "d", "e", "f"], Order::Size);
        assert_eq!(list.top_row, 1);
        receive(&mut list, &["f", "c", "b", "d", "e"], Order::Size);
        receive(&mut list, &["f", "c", "b", "d", "e"], Order::Size);
        assert_eq!(list.top_row, 2);
        assert_eq!(list.scroll(ROW, 100., true), 2. * ROW);
        // Another choice of files starts at the top once it is there.
        list.refilter(None, |f| f.query = "f".into());
        list.filtering = true;
        assert_eq!(list.scroll(2. * ROW, 100., true), 2. * ROW);
        receive(&mut list, &["f"], Order::Size);
        assert_eq!(list.scroll(2. * ROW, 100., true), 0.);
    }

    #[test]
    fn ignored_files_stay_set_apart_in_every_new_list() {
        let list_of = |list: &mut FileList, open: &[&str]| {
            let found = ["out", "out/a", "out/kept", "src", "src/b"].map(|path| tree::Item {
                path: path.into(),
                folder: !path.contains('/'),
                link: None,
            });
            let tree = list.filter.arrange(tree::Found {
                items: found.into(),
                warning: None,
            });
            let mut folds = tree::Expansion::default();
            for folder in open {
                folds.toggle((*folder).into());
            }
            let rows = tree.rows(&folds, true);
            list.receive(&Context::default(), tree, rows);
            list.mark_ignored();
            let dim = list.rows.iter().filter(|row| row.ignored);
            dim.map(|row| row.path.to_string()).collect::<Vec<_>>()
        };
        let mut list = FileList::new(true);
        assert!(list_of(&mut list, &[]).is_empty());
        list.ignored
            .extend([("out".into(), true), ("src".into(), false)]);
        assert_eq!(list_of(&mut list, &["src"]), ["out"]);
        // Before Git has said anything about what is in it.
        assert_eq!(list_of(&mut list, &["out"]), ["out", "out/a", "out/kept"]);
        // A file can be tracked although its folder is ignored.
        list.ignored.insert("out/kept".into(), false);
        assert_eq!(list_of(&mut list, &[]), ["out"]);
        assert_eq!(list_of(&mut list, &["out", "src"]), ["out", "out/a"]);
        list.ignored.insert("out".into(), false);
        assert!(list_of(&mut list, &["out"]).is_empty());
    }

    #[test]
    fn only_a_complete_list_of_changes_is_kept_beside_all_files() {
        let mut s = Snapshot::default();
        for path in ["a", "b"] {
            s.changes.insert(format!("{path}.rs"), Default::default());
        }
        for (listed, query, kept) in [
            (&["a", "b"][..], "", true),
            (&["a"], "", false),
            (&["a", "b"], "a", false),
        ] {
            let mut list = FileList::new(false);
            receive(&mut list, listed, Order::Folders);
            let turned = list.refilter(Some(&s), |f| {
                f.all = true;
                f.query = query.into();
            });
            assert!(turned && list.rows().is_empty());
            assert_eq!(list.changes().is_some(), kept);
        }
    }
}
