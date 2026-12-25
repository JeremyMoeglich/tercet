use super::*;
use crate::{document::Request, format::FileInfo, git::Counts, repeats::Group};
use std::collections::VecDeque;
use tree::Order;

/// Which file comes next.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    /// In the list on screen.
    Listed,
    /// With changes to read that aren't reviewed.
    Change,
    /// The same, and after those the ones with nothing to read.
    Unreviewed,
}

#[derive(Default)]
pub(super) struct TreeNav {
    pub row: Option<usize>,
    // Select this folder as soon as it is listed.
    pub folder: Option<String>,
    // Expanding a directory can require another disk listing. Preserve the
    // order of Left/Right and vertical movement across that boundary.
    pending: VecDeque<Key>,
}

impl TreeNav {
    pub fn cancel_open(&mut self) {
        if self.pending.back() == Some(&Key::Enter) {
            self.pending.pop_back();
        }
    }

    pub fn reanchor(&mut self, ctx: &Context, old: &[tree::Row], rows: &[tree::Row]) {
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

    fn capture(&mut self, ui: &Ui) {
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

const ROW: f32 = 27.;

pub(super) fn change_name(kind: char) -> &'static str {
    match kind {
        'A' => "Added",
        'D' => "Deleted",
        'R' => "Renamed",
        'M' => "Modified",
        'T' => "Type changed",
        'U' => "Unresolved conflict",
        _ => "Changed",
    }
}

fn edits(ui: &mut Ui, group: &Group) {
    const MOST: usize = 12;
    for (edit, files) in group.edits.iter().take(MOST) {
        ui.label(format!("{edit}   ×{files}"));
    }
    if group.edits.len() > MOST {
        ui.weak(format!("and {} more", group.edits.len() - MOST));
    }
}

enum Action {
    Toggle,
    // Go to the folder that a link in the list leads to.
    Follow,
    OnlyFolder,
    SearchFolder,
    OpenFolder,
    Mark(bool),
    History,
    Patch,
    Open(Mode),
    FileOnDisk(Desktop),
}

// Hide both counts together before they squeeze out the file name.
pub(super) fn line_counts(
    p: &Painter,
    mut at: Pos2,
    limit: f32,
    n: crate::git::Counts,
    ink: &RowInk,
) -> f32 {
    let labels = [(n.minus, "−", ink.minus), (n.plus, "+", ink.plus)].map(|(n, sign, color)| {
        (n > 0).then(|| p.layout_no_wrap(format!("{sign}{n}"), FontId::monospace(11.5), color))
    });
    let width: f32 = labels.iter().flatten().map(|g| g.size().x + 6.).sum();
    if at.x - width >= limit {
        for g in labels.into_iter().flatten() {
            at.x -= g.size().x;
            p.galley(at - vec2(0., g.size().y / 2.), g, FG);
            at.x -= 6.;
        }
    }
    at.x
}

impl Session {
    fn empty_commit(&self) -> bool {
        self.current.is_none()
            && self.inspection.is_some()
            && self.s.as_ref().is_some_and(|s| s.changes.is_empty())
    }

    /// The commit that took the open file out of the changes.
    pub(super) fn committed(&self) -> Option<&crate::history::Commit> {
        let path = &self.current.as_ref()?.path;
        let gap = matches!(self.route, Route::Gap(_));
        self.commits.iter().find(|c| gap && c.paths.contains(path))
    }

    /// Where to go on reading what was committed.
    pub(super) fn next_committed(&self) -> Option<&crate::history::Commit> {
        let empty = self.s.as_ref().is_some_and(|s| s.changes.is_empty());
        self.committed()
            .or_else(|| self.commits.first().filter(|_| empty))
    }

    // When the current file can't be marked, Advance still continues
    // through the other files, from the same position in Changes. An empty
    // commit has none and leads to the next one.
    pub(super) fn skip_mark(&self) -> bool {
        matches!(self.route, Route::Gap(_))
            || self.change().is_some_and(|c| c.conflict.is_some())
            || self.empty_commit()
    }

    pub(super) fn empty_list(&self) -> (String, Option<(String, commands::Action)>) {
        use commands::Action::*;
        let hidden = &self.tree.hidden;
        if hidden.count > 0 {
            let n = hidden.count;
            let file = if n == 1 { "file" } else { "files" };
            let (title, button) = match (hidden.reviewed, hidden.generated, hidden.kind) {
                (true, false, false) => {
                    let all = self
                        .s
                        .as_ref()
                        .is_some_and(|s| n as usize == s.changes.len());
                    let title = if all {
                        "All changes reviewed".into()
                    } else {
                        format!("{n} reviewed {file} hidden")
                    };
                    (title, "Show reviewed files")
                }
                (false, true, false) => (
                    format!("{n} generated {file} hidden"),
                    "Show generated files",
                ),
                (false, false, true) => (
                    format!("{n} {file} hidden by change type"),
                    "Show all change types",
                ),
                _ => (
                    format!("{n} {file} hidden by filters"),
                    "Show matching files",
                ),
            };
            return (title, Some((button.into(), ShowMatches)));
        }
        let title = if self.tree.warning.is_some() {
            "Some files could not be listed"
        } else if self.filter.active() {
            "No matching files"
        } else if self.disk_list() {
            "This folder is empty"
        } else if self.filter.all {
            "This snapshot is empty"
        } else if let Some(s) = &self.s {
            use crate::git::INDEX;
            let endpoints = self
                .comparison()
                .map(|c| (c.base.as_str(), c.target.as_str()));
            if !s.partial.is_empty() && !s.indexed() {
                let title = if matches!(endpoints, Some(("HEAD", ""))) {
                    "Files on disk match HEAD"
                } else {
                    "No net changes in this comparison"
                };
                return (
                    title.into(),
                    Some(("Review staged changes".into(), Working(Local::Staged))),
                );
            }
            if let Some(commit) = self.next_committed() {
                return (
                    "Committed as".into(),
                    Some((commit.subject.clone(), Committed)),
                );
            }
            let all = Some(("Uncommitted changes".into(), Working(Local::All)));
            match endpoints {
                Some(("HEAD", INDEX)) => return ("No staged changes".into(), all),
                Some((INDEX, "")) => return ("No unstaged changes".into(), all),
                Some(("HEAD", ""))
                    if let Some((other, id)) = &self.default_branch
                        && s.revision(true) != Some(id) =>
                {
                    return (
                        "No uncommitted changes".into(),
                        Some((
                            format!("Compare with {}", crate::git::ref_label(other)),
                            BranchChanges,
                        )),
                    );
                }
                Some((base, "")) if base == "HEAD" || crate::git::branch_ref(base) => {
                    let title = if base == "HEAD" {
                        "No uncommitted changes"
                    } else {
                        "No file changes on this branch"
                    };
                    let action = s
                        .head
                        .as_ref()
                        .map(|_| (self.commit_list().0.into(), Commits));
                    return (title.into(), action);
                }
                _ if self.single_commit().is_some() => {
                    return (
                        "No file changes in this commit".into(),
                        Some(("Choose another commit".into(), Commits)),
                    );
                }
                _ => "No changes in this comparison",
            }
        } else {
            "No changes in this comparison"
        };
        (title.into(), None)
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

    pub(super) fn expand_disk_path(&mut self) -> bool {
        self.disk_list()
            && !self.filter.active()
            && self
                .current
                .as_ref()
                .is_some_and(|hit| self.expansions[2].expand_to(&hit.path))
    }

    fn tree_hit(&self, path: &str) -> Hit {
        Hit {
            disk: self.disk_list(),
            ..Hit::file(path)
        }
    }

    pub(super) fn reveal_file(&mut self) {
        if self.filtering || !std::mem::take(&mut self.reveal) {
            return;
        }
        let Some(hit) = &self.current else { return };
        let idx = self.folds();
        if self
            .tree
            .reveal(&hit.path, &mut self.expansions[idx], self.filter.all)
        {
            self.rows = self.tree.rows(&self.expansions[idx], self.filter.all);
        }
        // A group of repeated edits stands for its files while it is folded.
        let file = self.tree.position(&hit.path);
        self.scroll_to = file.and_then(|i| {
            self.rows.iter().position(|row| {
                row.files.contains(&i) && !row.open && (!row.folder || row.group.is_some())
            })
        });
    }

    // Files can join or leave the list at any time. What is in view stays
    // where it is, as far as it is still listed.
    pub(super) fn replace_rows(&mut self, rows: Vec<tree::Row>) {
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

    /// Whether every change a filter lists is reviewed. None without a
    /// filter, or if nothing can be marked.
    pub(super) fn listed_reviewed(&self) -> Option<bool> {
        let listed = self.filter.active() && !self.filter.all && !self.filtering;
        let s = self.s.as_ref().filter(|_| listed)?;
        self.marks.reviewed(s, &self.tree.files)
    }

    pub(super) fn change_tree(&self) -> Option<&Tree> {
        if self.filter.all {
            self.change_order.get().map(Box::as_ref)
        } else {
            Some(&self.tree)
        }
    }

    // The files listed with the open one because they repeat its edit.
    pub(super) fn repeated(&self) -> Option<(&Group, &[Arc<str>])> {
        self.change_tree()?.repeated(&self.current.as_ref()?.path)
    }

    pub(super) fn unreviewed_repeats(&self) -> usize {
        let files = self.repeated().map_or(&[][..], |(_, files)| files);
        let unreviewed = |p: &&Arc<str>| !self.marks.active.contains(p.as_ref());
        files.iter().filter(unreviewed).count()
    }

    pub(super) fn filtering_changes(&self) -> bool {
        if self.filter.all {
            self.change_order.get().is_none()
                && self.s.as_ref().is_some_and(|s| !s.changes.is_empty())
        } else {
            self.filtering
        }
    }

    // A disk listing must never wait for Git. Only prepare the other
    // order when the open file actually has review actions.
    pub(super) fn prepare_changes(&mut self, ctx: &Context, order: Order) {
        use crate::work::Work;
        if !matches!(self.change_order, Work::Empty) {
            return;
        }
        let Some(s) = &self.s else { return };
        let mut filter = self.filter.clone();
        filter.all = false;
        let small = s.changes.len() <= 512;
        let s = s.clone();
        let stats = self.stats.clone();
        let repeats = self.repeats.clone();
        let build =
            move || Box::new(filter.build(&s, &Default::default(), &stats, &repeats, order));
        self.change_order = if small {
            Work::Ready(build())
        } else {
            Work::background(ctx, move |_| build())
        };
    }

    pub(super) fn follow_gap(&mut self, next: &Snapshot) {
        let Some(hit) = &self.current else { return };
        if hit.change(Some(next)).is_some() {
            if matches!(self.route, Route::Gap(_)) {
                self.route = Route::File;
            }
        } else if self.route == Route::File && self.change().is_some() {
            let index = self
                .change_tree()
                .into_iter()
                .flat_map(|t| &t.files)
                .take_while(|p| p.as_ref() != hit.path)
                .filter(|p| next.changes.contains_key(p.as_ref()))
                .count();
            self.route = Route::Gap(index);
        }
    }

    // A file that only moved, and an empty one that came or went.
    pub(super) fn nothing_to_read(&self, path: &str) -> bool {
        let Some(change) = self.s.as_ref().and_then(|s| s.changes.get(path)) else {
            return true;
        };
        // To Git, a file with its lines in another order is 100% the same.
        match self.stats.get(path) {
            Some(counts) if *counts != Counts::default() => false,
            Some(_) if matches!(change.kind, 'A' | 'D') => true,
            _ => change.moved(),
        }
    }

    pub(super) fn neighbor(&self, back: bool, next: Next) -> Option<String> {
        let listed = next == Next::Listed;
        let tree = if listed {
            &self.tree
        } else {
            self.change_tree()?
        };
        let gap = match self.route {
            Route::Gap(at) if !listed || !self.filter.all => Some(at),
            _ => None,
        };
        let current = self.current.as_ref().map(|h| h.path.as_str());
        // Page shortcuts follow the displayed list. If the file isn't in
        // it, keep our place even after a lookup or a change of filters.
        let at = gap.or_else(|| current.and_then(|p| tree.position(p)));
        let prior = if at.is_none() && listed && current.is_some() {
            self.history
                .files
                .iter()
                .rev()
                .find_map(|visit| tree.position(&visit.hit.path))
        } else {
            None
        };
        let pivot = at.or(prior).unwrap_or(0).min(tree.files.len());
        let prior = prior.map(|i| tree.files[i].as_ref());
        let (before, after) = tree.files.split_at(pivot);
        let find = |eligible: &dyn Fn(&str) -> bool| {
            let mut files = after.iter().chain(before).map(AsRef::as_ref);
            let eligible = |&p: &&str| Some(p) != prior.or(current) && eligible(p);
            if back {
                files.rfind(eligible)
            } else {
                files.find(eligible)
            }
        };
        let unreviewed = |p: &str| !self.marks.active.contains(p);
        let change = |p: &str| unreviewed(p) && !self.nothing_to_read(p);
        match next {
            Next::Listed => find(&|_| true).or(prior),
            Next::Change => find(&change),
            Next::Unreviewed => find(&change).or_else(|| find(&unreviewed)),
        }
        .map(str::to_owned)
    }
}

impl App {
    pub(super) fn filter(&mut self) {
        let r = &mut self.session;
        if let Some(files) = r.files(r.disk_list()) {
            if r.reveal {
                r.expand_disk_path();
            }
            r.filtering = true;
            self.jobs.filter(crate::jobs::Listing {
                files,
                filter: r.filter.clone(),
                order: self.preferences.order,
                expansion: r.expansions[r.folds()].clone(),
                stats: r.stats.clone(),
                repeats: r.repeats.clone(),
                reviewed: if r.filter.hides_reviewed() {
                    r.marks.active.clone()
                } else {
                    Default::default()
                },
            });
        } else {
            r.filtering = false;
            self.jobs.clear_filter();
        }
    }

    // The same files, in another order.
    pub(super) fn relist(&mut self) {
        if self.session.filter.all {
            self.session.change_order = Default::default();
        } else {
            self.filter();
        }
    }

    pub(super) fn refilter(&mut self) {
        self.session.change_order = Default::default();
        self.tree_nav = Default::default();
        self.session.expansions[1] = Default::default();
        self.session.reset_scroll = true;
        self.session.reveal = !self.session.filter.active();
        self.filter();
    }

    pub(super) fn sort(&mut self, order: Order) {
        self.preferences.order = order;
        self.refilter();
        // The largest changes are at the top, wherever the open file is.
        self.session.reveal &= order != Order::Size;
    }

    fn filter_folder(&mut self, path: &str) {
        self.session.filter.query = format!("./{path}/");
        self.refilter();
    }

    pub(super) fn show_all(&mut self, all: bool) {
        let r = &mut self.session;
        r.leave_text();
        // A pasted folder link or Reveal may have changed the query before
        // switching tabs. Only reuse a complete, unfiltered Changes order.
        let reuse = all
            && !r.filter.all
            && !r.filtering
            && !r.filter.active()
            && r.s
                .as_ref()
                .is_some_and(|s| s.changes.len() == r.tree.files.len());
        let old = std::mem::take(&mut r.tree);
        r.filter.all = all;
        r.rows.clear();
        // F4 follows the previous search, even if Reveal switches lists.
        // Disk results may need rechecking once we stop watching the tree.
        if r.search.disk && !r.disk_list() {
            r.search.changed();
        }
        self.refilter();
        if reuse {
            self.session.change_order = crate::work::Work::Ready(Box::new(old));
        }
    }

    pub(super) fn reveal_current(&mut self) {
        self.sidebar_hidden = false;
        let r = &mut self.session;
        r.reveal = true;
        if !r.filtering {
            r.reveal_file();
            if r.scroll_to.is_some() {
                return;
            }
        }
        // Unchanged paths live only in the full list and deletions only
        // in Changes. Clear filters in the list that needs to reveal it.
        let all = r.change().is_none_or(|c| r.filter.all && c.kind != 'D');
        if r.filter.all != all {
            r.filter.all = all;
            r.filter.clear();
            self.show_all(all);
        } else if r.filter.active() || r.expand_disk_path() {
            r.filter.clear();
            self.refilter();
        }
    }

    /// Select a folder of this project in the list of all files.
    pub(super) fn show_folder(&mut self, path: &str) {
        self.sidebar_hidden = false;
        let r = &mut self.session;
        r.leave_text();
        r.filter.query.clear();
        r.expansions[2].expand_to(&format!("{path}/"));
        self.show_all(true);
        self.session.reveal = false;
        self.tree_nav.folder = Some(path.to_owned());
        self.focus_filter = true;
    }

    fn follow_row(&mut self, path: &str) {
        let root = self.session.location.root();
        let target = root.map(|root| root.join(crate::files::relative(path)));
        match target.and_then(|path| crate::open::canonical(&path).ok()) {
            Some(folder) => self.open_target(crate::links::Target::Folder(folder)),
            None => self.message(format!("{path} leads nowhere")),
        }
    }

    pub(super) fn fold(&mut self, path: Option<String>, open: bool) {
        let r = &mut self.session;
        let disk = r.disk_list();
        let idx = r.folds();
        let folds = &mut r.expansions[idx];
        if let Some(path) = path {
            folds.toggle(path);
        } else {
            folds.set_all(open);
        }
        if r.filtering || disk {
            self.filter();
        } else {
            r.rows = r.tree.rows(folds, r.filter.all);
        }
    }

    pub(super) fn list_mode(&self) -> Mode {
        if self.session.filter.all {
            Mode::Current
        } else {
            Mode::Compare
        }
    }

    fn next_file(&self, back: bool, next: Next) -> Option<(Hit, Mode)> {
        let path = self.session.neighbor(back, next)?;
        Some(if next == Next::Listed {
            (self.session.tree_hit(&path), self.list_mode())
        } else {
            (Hit::file(path), Mode::Compare)
        })
    }

    /// The images on both sides of this file, in the order of the next step.
    pub(super) fn images_ahead(&self) -> Vec<Request> {
        let order = if self.follows_changes() {
            Next::Change
        } else {
            Next::Listed
        };
        let next = |back| {
            let (hit, mode) = self.next_file(back, order)?;
            let image = FileInfo::expect(&hit.path).format == Format::Image;
            let files = self.session.files(hit.disk).filter(|_| image)?;
            let mut request = Request::new(files, hit.path, mode);
            request.options.format = Format::Image;
            request.largest_image = 16 << 20;
            Some(request)
        };
        [false, true].into_iter().filter_map(next).collect()
    }

    pub(super) fn step_file(&mut self, back: bool, next: Next) -> bool {
        // The first file opens in a moment, as soon as the list has its order.
        if self.session.current.is_none() && self.beginning() {
            return true;
        }
        let Some((hit, mode)) = self.next_file(back, next) else {
            return false;
        };
        let jump = (next != Next::Listed).then_some(Jump::Change { back });
        self.open_at(hit, mode, jump);
        true
    }

    // Only while this window owns the place.
    pub(super) fn read_marks(&mut self) {
        let r = &mut self.session;
        if let Err(e) = r.marks.read(&crate::marks::dir(), &r.location) {
            self.warn(format!("Review marks won’t be saved · {e}"));
        }
    }

    pub(super) fn save_marks(&mut self) {
        if let Err(e) = self.session.marks.save() {
            self.warn(format!("Could not save review marks · {e}"));
        }
    }

    fn mark(&mut self, files: &[Arc<str>], on: bool) {
        self.read_marks();
        let r = &mut self.session;
        let Some(s) = &r.s else { return };
        let mut read = None;
        if let Some(Document::Text(t)) = &r.doc
            && let Some(hit) = &r.current
            && files.iter().any(|p| **p == *hit.path)
        {
            if on {
                r.view.updates.clear();
            }
            read = t.version.map(|v| (hit.path.as_str(), v));
        }
        if let Some(check) = r.marks.set(s, files, on, read, &r.repeats) {
            self.jobs.check_marks(s.clone(), check);
        }
        if r.filter.hides_reviewed() {
            self.filter();
        }
    }

    pub(super) fn mark_current(&mut self, ctx: &Context, advance: bool) {
        if !(advance && self.session.skip_mark()) {
            let Some(hit) = &self.session.current else {
                return;
            };
            let on = advance || !self.session.marks.active.contains(&hit.path);
            self.mark(&[hit.path.as_str().into()], on);
        }
        if advance {
            self.advance(ctx);
        }
    }

    pub(super) fn mark_listed(&mut self) {
        if let Some(done) = self.session.listed_reviewed() {
            let files = self.session.tree.files.clone();
            self.mark(&files, !done);
        }
    }

    pub(super) fn mark_repeats(&mut self, ctx: &Context) {
        if let Some((_, files)) = self.session.repeated() {
            let files = files.to_vec();
            self.mark(&files, true);
            self.advance(ctx);
        }
    }

    /// What decides where a review begins is still on its way.
    pub(super) fn beginning(&self) -> bool {
        let r = &self.session;
        let unsorted = !r.counted && self.preferences.order == Order::Size;
        !r.filter.all && r.s.is_some() && (r.filtering || r.marks.checking() || unsorted)
    }

    // A review begins at the top of the list, or where it was left.
    pub(super) fn begin(&mut self) {
        let r = &self.session;
        if r.current.is_some() || r.filter.all || self.beginning() {
            return;
        }
        let first = r.neighbor(false, Next::Unreviewed);
        if let Some(path) = first.or_else(|| r.neighbor(false, Next::Listed)) {
            // The reader may be waiting for another place.
            let lookup = self.lookup.take();
            self.open(Hit::file(path), Mode::Compare);
            self.lookup = lookup;
        }
    }

    fn advance(&mut self, ctx: &Context) {
        if self.step_file(false, Next::Unreviewed) || self.next_commit() {
            return;
        }
        if self.session.next_committed().is_some() {
            self.open_committed(ctx);
        } else {
            self.message("No other unreviewed files".into());
        }
    }

    fn filter_menu(&mut self, ui: &mut Ui) {
        if !self.session.filter.all
            && let Some(s) = &self.session.s
        {
            let f = &mut self.session.filter;
            let mut changed = false;
            let mut order = self.preferences.order;
            if s.statuses.len() > 1 || f.kind.is_some() {
                let kinds = s.statuses.iter().map(|(&kind, &count)| (Some(kind), count));
                for (kind, count) in std::iter::once((None, s.changes.len())).chain(kinds) {
                    let name = kind.map_or("Any change", change_name);
                    let item = Button::new(name)
                        .shortcut_text(count.to_string())
                        .selected(f.kind == kind);
                    if ui.add(item).clicked() {
                        f.kind = kind;
                        changed = true;
                    }
                }
                ui.separator();
            }
            let reviewed = !self.session.marks.active.is_empty() || f.unreviewed;
            let deferred = s.deferred > 0 || f.hide_deferred;
            if reviewed {
                changed |= ui
                    .checkbox(&mut f.unreviewed, "Hide reviewed files")
                    .changed();
            }
            if deferred {
                changed |= ui
                    .checkbox(&mut f.hide_deferred, "Hide generated files")
                    .on_hover_text(format!(
                        "{} files, including types skipped in bulk imports",
                        s.deferred
                    ))
                    .changed();
            }
            if reviewed || deferred {
                ui.separator();
            }
            for (choice, label) in [
                (Order::Folders, "Folder tree"),
                (Order::Paths, "Flat list by path"),
                (Order::Size, "Largest changes first"),
            ] {
                let item = menu_value(ui, &mut order, choice, label);
                if choice == Order::Size {
                    item.on_hover_text(
                        "Sort by added and removed lines, code before tests before data",
                    );
                }
            }
            if order != self.preferences.order {
                self.sort(order);
            } else if changed {
                self.refilter();
            }
            ui.separator();
        }
        if self.session.tree.has_folders() {
            for (open, name) in [(false, "Collapse all"), (true, "Expand all")] {
                if ui.button(name).clicked() {
                    self.fold(None, open);
                    ui.close();
                }
            }
        }
        if self.session.current.is_some() && ui.button("Reveal current file").clicked() {
            self.reveal_current();
            ui.close();
        }
        if self.command_item(ui, commands::Action::MarkListed, None) {
            self.mark_listed();
            ui.close();
        }
        if !self.session.tree.files.is_empty()
            && ui
                .button(
                    if self.session.disk_list() && !self.session.filter.active() {
                        "Copy visible file paths"
                    } else {
                        "Copy listed paths"
                    },
                )
                .clicked()
        {
            let mut list = String::new();
            for p in &self.session.tree.files {
                if !list.is_empty() {
                    list.push('\n');
                }
                list.push_str(&crate::files::clipboard(p, None));
            }
            ui.ctx().copy_text(list);
            ui.close();
        }
    }

    fn tree_input(&mut self, field: &Response) {
        if !field.has_focus() || field.clicked() {
            self.tree_nav = Default::default();
            return;
        }
        while !self.session.filtering
            && let Some(key) = self.tree_nav.pending.pop_front()
        {
            let rows = &self.session.rows;
            let Some(last) = rows.len().checked_sub(1) else {
                continue;
            };
            let current = self.tree_nav.row.filter(|i| *i <= last);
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
                    self.tree_nav = Default::default();
                    return;
                }
                _ if row.link.is_some() => {
                    let path = row.path.clone();
                    self.follow_row(&path);
                    return;
                }
                _ => {
                    self.fold(Some(row.path.to_string()), false);
                    i
                }
            };
            self.tree_nav.row = Some(next);
            self.session.scroll_to = Some(next);
        }
    }

    fn filter_field(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add_space(7.);
            let border = if self.session.filter.active() {
                ACCENT
            } else {
                BORDER
            };
            Frame::new()
                .fill(FIELD)
                .stroke(Stroke::new(1., border))
                .corner_radius(5)
                .inner_margin(Margin::symmetric(5, 2))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 7.);
                    ui.spacing_mut().item_spacing.x = 2.;
                    ui.horizontal(|ui| self.filter_input(ui));
                });
        });
    }

    fn filter_input(&mut self, ui: &mut Ui) {
        let r = &self.session;
        let actions = (!r.filter.all && r.s.is_some()) || r.current.is_some() || !r.rows.is_empty();
        let menu = ui
            .add_enabled_ui(actions, |ui| {
                self.icons
                    .button(ui, Icon::ListFilter, "", r.filter.restricts_changes())
                    .on_hover_text(if r.filter.all {
                        "Organize files"
                    } else {
                        "Filter changes and organize the tree"
                    })
            })
            .inner;
        if actions {
            menu_at(&menu, 204., |ui| self.filter_menu(ui));
        }
        let f = &mut self.session.filter;
        let hint_text = if f.all {
            "Filter paths"
        } else if f.unreviewed {
            "Unreviewed changes"
        } else if f.hide_deferred {
            "Generated files hidden"
        } else if let Some(kind) = f.kind {
            change_name(kind)
        } else if self.preferences.order == Order::Size {
            "Largest changes first"
        } else if self.preferences.order == Order::Paths {
            "Flat list by path"
        } else {
            "Filter paths"
        };
        let id = Id::unique("filter");
        if !self.focus_filter && ui.memory(|m| m.has_focus(id)) {
            self.tree_nav.capture(ui);
        }
        let edit = query_field(&mut f.query)
            .margin(0)
            .frame(Frame::NONE)
            .id(id)
            .hint_text(hint_text)
            .desired_width((ui.available_width() - 28.).max(40.));
        let response = search_field(ui, edit, std::mem::take(&mut self.focus_filter));
        beside(&response, response.rect.with_max_x(ui.max_rect().right())).show(|ui| {
            ui.label(hint(
                ui,
                "Filter paths · Spaces or commas combine terms, ! excludes, ./ matches from the root",
                keys::TREE_FILTER,
            ))
        });
        let text = !f.query.is_empty();
        let clear = (text || f.restricts_changes())
            && ui
                .add(Button::image(self.icons.image(Icon::X, DIM)).frame(false))
                .on_hover_text(if text {
                    "Clear path filter"
                } else {
                    "Clear change filters"
                })
                .clicked();
        if clear {
            if text {
                f.query.clear();
            } else {
                f.clear();
            }
        }
        if clear || response.changed() {
            self.refilter();
        }
        self.tree_input(&response);
    }

    /// Returns where its list ends.
    pub(super) fn sidebar(&mut self, ui: &mut Ui) -> f32 {
        if self.focus_filter
            || (ui.rect_contains_pointer(ui.max_rect()) && ui.input(|i| i.pointer.any_pressed()))
        {
            self.session.leave_text();
        }
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 43.),
            Layout::left_to_right(Align::Center),
            |ui| self.tree_header(ui),
        );
        if self.session.has_comparison() {
            self.filter_field(ui);
        }
        self.list_notes(ui);
        let end = ui.available_rect_before_wrap().bottom();
        self.file_list(ui);
        end
    }

    fn tree_header(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 4.;
        ui.add_space(6.);
        let snapshot = self.session.snapshot();
        let full = if snapshot { "Snapshot" } else { "All files" };
        let tabs = self.session.has_comparison();
        if tabs {
            for (all, name) in [(false, "Changes"), (true, full)] {
                let tab = self.foil.tab(ui, name, self.session.filter.all == all);
                if all && snapshot {
                    if let Some(rev) = self.session.s.as_ref().and_then(|s| s.right.as_deref()) {
                        tab.clone().on_hover_text(format!(
                            "Browse files in {} · read only",
                            crate::git::ref_label(rev)
                        ));
                    }
                } else if all {
                    tab.clone().on_hover_text(
                        "Browse this folder on disk, including hidden and ignored files",
                    );
                } else if !self.busy
                    && let Some(s) = &self.session.s
                {
                    tab.clone().on_hover_ui(|ui| {
                        ui.label(change_summary(s, &self.session.stats));
                    });
                }
                if tab.clicked() && all != self.session.filter.all {
                    self.show_all(all);
                }
            }
        }
        if snapshot
            && let Some(root) = self.session.location.root()
            && self
                .icons
                .button(ui, Icon::FolderOpen, "", false)
                .on_hover_ui(|ui| {
                    ui.label("Browse files on disk");
                    ui.weak(root.display().to_string());
                })
                .clicked()
        {
            self.on_disk(ui.ctx());
            return;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(6.);
            if (self.busy && !self.session.disk_list()) || self.session.filtering {
                let task = if self.session.filtering {
                    "Filtering files"
                } else {
                    "Reading changes"
                };
                ui.add_sized(vec2(28., 27.), |ui: &mut Ui| spinner(ui, 15.))
                    .on_hover_text(task);
            } else if self
                .icons
                .button(ui, Icon::RefreshCw, "", false)
                .on_hover_text(hint(ui, "Refresh", keys::REFRESH))
                .clicked()
            {
                self.refresh();
            }

            if !tabs {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    self.filter_field(ui)
                });
                return;
            }
            let r = &self.session;
            let listed = r.tree.files.len();
            let count = |variants: Vec<String>| {
                (variants.into_iter()).find(|text| measure(ui, text) <= ui.available_width())
            };
            if !r.filter.all
                && let Some(s) = &r.s
                && (!r.marks.active.is_empty() || r.filter.unreviewed)
            {
                let reviewed = r.marks.active.len();
                let total = s.changes.len();
                let Some(text) = count(vec![
                    format!("{reviewed} of {total} reviewed"),
                    format!("{reviewed}/{total}"),
                    format!("{}%", reviewed * 100 / total.max(1)),
                ]) else {
                    return;
                };
                let progress = ui.add(Label::new(label(text, PLUS)).sense(Sense::click()));
                let tip = format!(
                    "{reviewed} of {total} files reviewed\n{listed} files listed\n\
                     Click to toggle unreviewed changes"
                );
                if progress
                    .on_hover_text(tip)
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    self.session.filter.unreviewed ^= true;
                    self.refilter();
                }
            } else if listed > 0 && (!r.filter.all || r.filter.active()) {
                let long = if listed == 1 {
                    "1 file".into()
                } else {
                    format!("{listed} files")
                };
                if let Some(text) = count(vec![long, listed.to_string()]) {
                    ui.label(label(text, DIM)).on_hover_text("Files listed");
                }
            }
        });
    }

    // Staging elsewhere brings these up at any time. Below the list, they
    // don't move the files under the pointer.
    fn list_notes(&mut self, ui: &mut Ui) {
        fn note(ui: &mut Ui, id: &'static str, button: Button, tip: impl FnOnce(&mut Ui)) -> bool {
            let row = Panel::bottom(id).exact_size(34.).frame(Frame::new());
            row.show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add_space(6.);
                    let button = ui.add(button.frame_when_inactive(false));
                    beside(&button, button.rect.with_max_x(ui.max_rect().right())).show(tip);
                    button.clicked()
                })
                .inner
            })
            .inner
        }
        if !self.session.filter.all
            && let Some(s) = &self.session.s
            && !s.indexed()
            && !s.partial.is_empty()
            && !s.changes.is_empty()
        {
            let count = s.partial.len();
            let text = if count == 1 {
                "1 partially staged file".into()
            } else {
                format!("{count} partially staged files")
            };
            let button = Button::new((
                self.icons.image(Icon::GitCommitHorizontal, ACCENT),
                label(text, ACCENT),
            ));
            let open = note(ui, "staged", button, |ui| {
                ui.label("Review staged changes");
                ui.weak("A commit would include a different version from the one on disk.");
                for path in s.partial.iter().take(6) {
                    ui.label(one_line(path));
                }
                if count > 6 {
                    ui.weak(format!("and {} more", count - 6));
                }
            });
            if open {
                let path = self
                    .session
                    .current
                    .as_ref()
                    .and_then(|h| s.partial.get(&h.path))
                    .or_else(|| s.partial.iter().find(|p| !s.changes.contains_key(*p)))
                    .or_else(|| s.partial.first())
                    .unwrap()
                    .clone();
                self.review_layer(ui.ctx(), Local::Staged, &path);
                return;
            }
        }
        if !self.session.filter.all
            && let Some(conflicts) = self
                .session
                .s
                .as_ref()
                .and_then(|s| s.statuses.get(&'U').copied())
        {
            let active = self.session.filter.kind == Some('U');
            let text = if conflicts == 1 {
                "1 unresolved conflict".into()
            } else {
                format!("{conflicts} unresolved conflicts")
            };
            let button = Button::new((
                self.icons.image(Icon::GitMergeConflict, MINUS),
                label(text, MINUS),
            ))
            .selected(active);
            if note(ui, "conflicts", button, |ui| {
                ui.label("Toggle unresolved conflicts");
            }) {
                let f = &mut self.session.filter;
                f.clear();
                f.all = false;
                f.kind = (!active).then_some('U');
                self.refilter();
            }
        }
    }

    fn file_list(&mut self, ui: &mut Ui) {
        ui.add_space(5.);
        ui.spacing_mut().item_spacing.y = 0.;
        if self.session.rows.is_empty()
            && ((self.busy && self.session.s.is_none()) || self.session.filtering)
        {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.label(label(
                    if self.session.filtering {
                        "Filtering files…"
                    } else {
                        "Loading files…"
                    },
                    DIM,
                ));
            });
            return;
        }
        let all = self.session.filter.all;
        if !all && self.session.s.is_none() {
            return;
        }
        if self.session.rows.is_empty() && self.session.current.is_some() {
            ui.add_space(16.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.vertical(|ui| {
                    ui.set_max_width(ui.available_width() - 8.);
                    ui.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
                    let (title, other) = self.session.empty_list();
                    ui.label(label(title, DIM));
                    ui.add_space(5.);
                    if let Some((name, action)) = other
                        && button(ui, name, true).clicked()
                    {
                        self.run(ui.ctx(), action);
                    }
                });
            });
            return;
        }
        let salt = (
            "tree",
            self.session.location.root(),
            self.session.filter.all,
            self.session.filter.active(),
        );
        let mut area = ScrollArea::vertical().id_salt(salt);
        let top = scroll_top(ui, salt);
        let moved = std::mem::take(&mut self.session.top_moved) as f32 * ROW;
        let reset = self.session.reset_scroll && !self.session.filtering;
        self.session.reset_scroll &= !reset;
        // New files appear at the top of a list that is there, unless the
        // pointer is about to click one of the others.
        let still = top > 0. || ui.rect_contains_pointer(ui.available_rect_before_wrap());
        let mut offset = if !reset && still {
            (top + moved).max(0.)
        } else {
            0.
        };
        if let Some(i) = self.session.scroll_to.take() {
            let y = i as f32 * ROW;
            let height = ui.available_height().max(ROW);
            if y < offset || y + ROW > offset + height {
                offset = (y - height * 0.4).max(0.);
            }
        }
        if offset != top {
            area = area.vertical_scroll_offset(offset);
        }
        let mut selected = None;
        area.auto_shrink([false, false]).show_rows(
            ui,
            ROW,
            self.session.rows.len(),
            |ui, range| {
                self.session.top_row = range.start;
                for i in range {
                    if let Some(action) = self.tree_row(ui, i) {
                        selected = Some((i, action));
                    }
                }
            },
        );
        if let Some((i, action)) = selected {
            let row = &self.session.rows[i];
            let p = row.path.to_string();
            match action {
                Action::History => self.file_history(p, false),
                Action::Patch => self.copy_patch(ui.ctx(), p, None),
                Action::Open(mode) => self.open(self.session.tree_hit(&p), mode),
                Action::FileOnDisk(kind) => {
                    if let Some(root) = self.session.folder(&p, false) {
                        let relative = crate::files::relative(&p);
                        self.jobs.desktop(kind, root.into(), relative.into_owned());
                    }
                }
                Action::OpenFolder => self.open_inside(ui.ctx(), &p),
                Action::SearchFolder => {
                    self.filter_folder(&p);
                    self.dialog(Dialog::Content);
                }
                Action::OnlyFolder => self.filter_folder(&p),
                Action::Toggle => self.fold(Some(p), false),
                Action::Follow => self.follow_row(&p),
                Action::Mark(on) => {
                    let files = self.session.tree.files[row.files.clone()].to_vec();
                    self.mark(&files, on);
                }
            }
        }
    }

    fn tree_row(&self, ui: &mut Ui, i: usize) -> Option<Action> {
        let row = &self.session.rows[i];
        let all = self.session.filter.all;
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let hover = self.hover_rows && ui.rect_contains_pointer(r);
        let id = ui.scope_id().with(("tree-row", &row.path, row.folder));
        let ch = self
            .session
            .s
            .as_ref()
            .filter(|_| !all && !row.folder)
            .and_then(|s| s.changes.get(row.path.as_ref()));
        let files = &self.session.tree.files[row.files.clone()];
        let marks = &self.session.marks;
        let reviewed = self.session.s.as_ref().filter(|_| !all);
        let reviewed = reviewed.and_then(|s| marks.reviewed(s, files));
        let revised = ch.is_some() && marks.changed(row.path.as_ref());
        // Reserve the same trailing slot for status and review, so
        // hovering never covers the file name or its line counts.
        let (body, mark) = r.split_left_right_at_x(r.right() - if all { 0. } else { 32. });
        let res = ui.interact(
            if reviewed.is_some() { body } else { r },
            id,
            Sense::click(),
        );
        // A folder opens for the file on screen. A group stays folded and
        // is highlighted in its place.
        let active = (!row.folder || row.group.is_some() && !row.open)
            && self
                .session
                .current
                .as_ref()
                .is_some_and(|h| files.iter().any(|p| **p == *h.path));
        let paint = ui.painter();
        let ink = self
            .foil
            .row(paint, Surface::File, r, active.then_some(id), hover);
        if let Some(done) = reviewed {
            let mark = ui.interact(mark, id.with("review"), Sense::click());
            let (icon, title) = if done {
                (Icon::CircleCheck, "Mark unreviewed")
            } else if revised {
                (Icon::Check, "Changed since reviewed · Mark reviewed")
            } else {
                (Icon::Check, "Mark reviewed")
            };
            if hover && self.icons.row_action(ui, mark, icon, title) {
                return Some(Action::Mark(!done));
            }
        }
        let muted = row.ignored && !active && !hover;
        if self.tree_nav.row == Some(i) {
            paint.rect_stroke(
                r.shrink(1.),
                4.,
                Stroke::new(1., ACCENT),
                StrokeKind::Inside,
            );
        }
        let at = |x| pos2(r.left() + x, r.center().y);
        let x = (14. + 14. * row.indent as f32).min((r.width() - 160.).clamp(14., 154.));

        if active && self.loading_slowly(ui.ctx()) {
            paint_spinner(ui, Rect::from_center_size(at(x + 4.), Vec2::splat(15.)));
        } else if !row.folder {
            let mut icon = paint.clone();
            if muted {
                icon.set_opacity(0.55);
            }
            self.icons.entry(&icon, &row.path, ch, at(x + 4.), ink.dim);
        }
        let name = one_line(row.name());
        let (dir, name) = if row.folder {
            None
        } else {
            name.rsplit_once('/')
        }
        .unwrap_or(("", &name));
        // What the tooltip has to say, because the row doesn't.
        let mut cut;
        let mut counted = false;
        let target;
        let dir = match &row.link {
            Some(link) => {
                target = format!("→  {link}");
                &target
            }
            None => dir,
        };
        let mut end = if all {
            r.right() - 12.
        } else {
            body.right() - 2.
        };
        if row.folder {
            self.icons.paint(
                paint,
                if row.link.is_some() {
                    Icon::FolderSymlink
                } else if row.open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                at(x + 4.),
                15.,
                if muted { GUTTER } else { ink.dim },
            );
            if reviewed == Some(true) && !hover {
                // Only a conflict can be left without a mark.
                let (icon, color) = if files.iter().all(|p| marks.active.contains(p.as_ref())) {
                    (Icon::CircleCheck, ink.plus)
                } else {
                    (Icon::GitMergeConflict, ink.minus)
                };
                self.icons.paint(paint, icon, mark.center(), 15., color);
            }
            if (!all || self.session.filter.active()) && !files.is_empty() {
                end = paint
                    .text(
                        pos2(end, r.center().y),
                        Align2::RIGHT_CENTER,
                        files.len(),
                        FontId::monospace(11.5),
                        ink.dim,
                    )
                    .left()
                    - 8.;
            }
        } else if let Some(ch) = ch {
            if !hover || reviewed.is_none() {
                let status = match ch.status() {
                    'U' => Some((Icon::GitMergeConflict, ink.minus)),
                    _ if reviewed == Some(true) => Some((Icon::CircleCheck, ink.plus)),
                    _ if revised => Some((Icon::RotateCcwClock, ink.accent)),
                    'D' => Some((Icon::Minus, ink.minus)),
                    'A' => Some((Icon::Plus, ink.plus)),
                    'R' | 'T' => Some((Icon::ArrowRightLeft, ink.accent)),
                    _ => None,
                };
                if let Some((icon, color)) = status {
                    self.icons.paint(paint, icon, mark.center(), 15., color);
                }
            }
            let limit = at(x + 18.).x + measure(ui, name).min(146.) + 6.;
            if let Some(counts) = self.session.stats.get(row.path.as_ref()) {
                let left = line_counts(paint, pos2(end, r.center().y), limit, *counts, &ink);
                counted = left < end;
                end = left;
            } else if ch.deferred && end > limit + 22. {
                self.icons.paint(
                    paint,
                    Icon::Ellipsis,
                    pos2(end - 8., r.center().y),
                    14.,
                    ink.dim,
                );
                end -= 22.;
            }
            if end > limit + 20.
                && self
                    .session
                    .moves
                    .as_ref()
                    .and_then(|m| m.get(row.path.as_ref()))
                    .is_some_and(|links| crate::moves::listed(links).next().is_some())
            {
                self.icons.paint(
                    paint,
                    Icon::Waypoints,
                    pos2(end - 7., r.center().y),
                    15.,
                    ink.accent,
                );
                end -= 20.;
            }
        }
        let color = if muted {
            GUTTER
        } else if all || active || reviewed != Some(true) {
            ink.fg
        } else {
            ink.dim
        };
        let mut clip = r;
        clip.max.x = end;
        let text = paint.with_clip_rect(clip);
        let font = FontId::proportional(13.);
        let name = if let Some(group) = &row.group {
            // The first edits say the most, so only cut the end.
            let names = group.names.join(", ");
            let mut job = text::LayoutJob::simple_singleline(names, font, color);
            job.wrap = text::TextWrapping::truncate_at_width(end - at(x + 18.).x);
            let galley = text.layout_job(job);
            cut = galley.elided;
            galley
        } else {
            let shown = fit(ui, name, end - at(x + 18.).x);
            cut = shown != name;
            text.layout_no_wrap(shown, font, color)
        };
        let label = Align2::LEFT_CENTER.anchor_size(at(x + 18.), name.size());
        text.galley(label.min, name, color);
        let room = end - label.right() - 8.;
        if !dir.is_empty() {
            let shown = fit_at(ui, dir, room, 12.);
            cut |= shown != dir;
            if room > 28. {
                text.text(
                    pos2(label.right() + 8., r.center().y),
                    Align2::LEFT_CENTER,
                    shown,
                    FontId::proportional(12.),
                    ink.dim,
                );
            }
        }

        if res.clicked() {
            return Some(if row.folder && row.link.is_some() {
                Action::Follow
            } else if row.folder {
                Action::Toggle
            } else {
                Action::Open(self.list_mode())
            });
        }
        let mut action = None;
        if row.group.is_none() && (res.secondary_clicked() || res.context_menu_opened()) {
            res.context_menu(|ui| action = self.session.row_menu(ui, row, ch, reviewed));
        } else if hover && res.hovered() {
            let mut info = self.session.row_info(row, ch, counted);
            if cut && row.group.is_none() {
                let path = one_line(&row.path);
                info.insert(
                    0,
                    match &row.link {
                        Some(link) => format!("{path}  →  {}", one_line(link)),
                        None => path.into_owned(),
                    },
                );
            }
            if row.group.is_some() || !info.is_empty() {
                beside(&res, r).show(|ui| {
                    if let Some(group) = &row.group {
                        let full = group.edits.iter().map(|(e, _)| e.to_string());
                        if cut || !full.eq(group.names.iter().cloned()) {
                            edits(ui, group);
                        }
                        ui.weak("Nothing else changes in these files");
                    }
                    for line in info {
                        ui.label(line);
                    }
                });
            }
        }
        action
    }
}

impl Session {
    fn row_menu(
        &self,
        ui: &mut Ui,
        row: &tree::Row,
        ch: Option<&crate::git::Change>,
        reviewed: Option<bool>,
    ) -> Option<Action> {
        let local = !self.snapshot();
        let root = self.folder(&row.path, false).filter(|_| local);
        let mut selected = None;
        ui.set_min_width(180.);
        let mut action = |ui: &mut Ui, title: &str, a: Action| {
            if ui.button(title).clicked() {
                selected = Some(a);
                ui.close();
            }
        };
        if let Some(done) = reviewed {
            let title = if done {
                "Mark unreviewed"
            } else {
                "Mark reviewed"
            };
            action(ui, title, Action::Mark(!done));
            ui.separator();
        }
        if row.folder {
            let relative = crate::files::relative(&row.path);
            if root.is_some_and(|root| root.join(relative).is_dir()) {
                action(ui, "Open this folder separately", Action::OpenFolder);
            }
            // Neither goes through links.
            if row.link.is_none() {
                action(ui, "Search in folder", Action::SearchFolder);
                action(ui, "Filter to folder", Action::OnlyFolder);
            }
        } else if ch.is_some_and(|ch| Mode::only(ch.kind).is_none()) {
            let [before, after] = self.side_labels();
            action(ui, "Show diff", Action::Open(Mode::Compare));
            let only = |name| format!("{name} only");
            action(ui, &only(before), Action::Open(Mode::Previous));
            action(ui, &only(after), Action::Open(Mode::Current));
        }
        if local
            && ch.is_some_and(|c| c.modes[1] == crate::git::GITLINK)
            && self
                .location
                .root()
                .is_some_and(|root| crate::git::nested(root, &row.path))
        {
            action(ui, "Open repository", Action::OpenFolder);
        }
        if !row.folder && self.in_git() && self.tree_hit(&row.path).in_comparison(self.s.as_deref())
        {
            action(ui, "File history", Action::History);
        }
        if local {
            if !row.folder && self.can_open_external(&row.path, ch) {
                action(
                    ui,
                    Desktop::DefaultApp.label(),
                    Action::FileOnDisk(Desktop::DefaultApp),
                );
            }
            action(
                ui,
                Desktop::Reveal.label(),
                Action::FileOnDisk(Desktop::Reveal),
            );
        }
        ui.separator();
        if ch.is_some_and(|c| c.has_patch(false)) {
            action(ui, "Copy file patch", Action::Patch);
        }
        for (name, key, absolute) in [
            ("Copy relative path", Some(row.path.as_ref()), false),
            ("Copy absolute path", root.map(|_| row.path.as_ref()), true),
            (
                "Copy previous path",
                ch.and_then(|c| c.old.as_deref()),
                false,
            ),
        ] {
            if let Some(key) = key
                && ui.button(name).clicked()
            {
                ui.ctx()
                    .copy_text(crate::files::clipboard(key, root.filter(|_| absolute)));
                ui.close();
            }
        }

        selected
    }

    // What the row itself doesn't show.
    fn row_info(
        &self,
        row: &tree::Row,
        ch: Option<&crate::git::Change>,
        counted: bool,
    ) -> Vec<String> {
        let mut info = Vec::new();
        if row.folder && !self.filter.all {
            let (known, counts) = self.tree.counts(row, &self.stats);
            // Files that only moved have no lines to count.
            if row.group.is_none() || counts != Counts::default() {
                info.push(line_summary(row.files.len(), known, counts));
            }
        }
        if row.ignored {
            info.push("Ignored by Git".into());
        }
        let Some(c) = ch else {
            return info;
        };
        let changed = self.marks.changed(&row.path);
        match c.status() {
            _ if let Some(conflict) = c.conflict => info.push(conflict.label().into()),
            // The counts or the old name say so.
            'M' | 'R' => {}
            // A review mark takes the place of the icon.
            'A' | 'D' if !changed && !self.marks.active.contains(&*row.path) => {}
            kind => info.push(change_name(kind).into()),
        }
        if changed {
            info.push("Changed since reviewed".into());
        }
        if !counted
            && let Some(n) = self.stats.get(row.path.as_ref())
            && n.plus + n.minus > 0
        {
            info.push(format!("+{}   −{}", n.plus, n.minus));
        }
        if let Some(old) = &c.old {
            info.push(format!("From   {}", one_line(old)));
        }
        info.extend(viewer::git_info(c));
        if let Some(links) = self.moves.as_ref().and_then(|m| m.get(row.path.as_ref())) {
            let mut links = crate::moves::listed(links);
            info.extend((links.by_ref().take(6)).map(|link| format!("Moved {}", link.label())));
            let more = links.count();
            if more > 0 {
                info.push(format!("+ {more} more"));
            }
        }
        info
    }
}

#[test]
fn a_review_goes_down_the_list_and_the_list_stays_while_a_file_grows() {
    let mut r = Session::new(Location::worktree("shop".into()));
    r.filter.all = false;
    let mut s = Snapshot::default();
    let mut stats = crate::git::Stats::default();
    for (path, plus) in [
        ("a.rs", 3),
        ("b.rs", 9),
        ("c.rs", 0),
        ("d.rs", 5),
        ("e.rs", 2),
        ("f.rs", 1),
    ] {
        // Renamed with its lines in another order.
        let renamed = path == "e.rs";
        let change = crate::git::Change {
            kind: if renamed { 'R' } else { 'A' },
            similarity: renamed.then_some(100),
            ..Default::default()
        };
        s.changes.insert(path.into(), change);
        stats.insert(path.into(), Counts { plus, minus: 0 });
    }
    let s = Arc::new(s);
    r.s = Some(s.clone());
    let list = |r: &mut Session, stats: &crate::git::Stats| {
        let reviewed = &r.marks.active;
        r.tree = (r.filter).build(&s, reviewed, stats, &r.repeats, Order::Size);
        r.stats = Arc::new(stats.clone());
        r.replace_rows(r.tree.rows(&r.expansions[0], false));
    };
    list(&mut r, &stats);
    let mut read = vec![];
    while let Some(path) = r.neighbor(false, Next::Unreviewed) {
        r.marks.active.insert(path.clone());
        read.push(path);
    }
    assert_eq!(read, ["b.rs", "d.rs", "a.rs", "e.rs", "f.rs", "c.rs"]);

    // The first row in view leaves for the top, before anything is drawn.
    (r.reset_scroll, r.top_row) = (false, 1);
    stats.get_mut("d.rs").unwrap().plus = 20;
    list(&mut r, &stats);
    list(&mut r, &stats);
    assert_eq!((r.top_moved, r.top_row), (0, 1));
    stats.get_mut("f.rs").unwrap().plus = 30;
    list(&mut r, &stats);
    list(&mut r, &stats);
    assert_eq!((r.top_moved, r.top_row), (1, 2));
}
