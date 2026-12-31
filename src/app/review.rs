//! Going through the changes and marking what has been read.
use super::*;
use crate::{
    document::Request,
    format::FileInfo,
    git::{COMPARED, Counts},
    language::Language,
    repeats::Group,
};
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

    /// Whether every change a filter lists is reviewed. None without a
    /// filter, or if nothing can be marked.
    pub(super) fn listed_reviewed(&self) -> Option<bool> {
        let listed = self.list.filter().active() && !self.list.all() && !self.list.filtering();
        let s = self.s.as_ref().filter(|_| listed)?;
        self.marks.reviewed(s, &self.list.tree().files)
    }

    // The files listed with the open one because they repeat its edit.
    fn repeated(&self) -> Option<(&Group, &[Arc<str>])> {
        self.list.changes()?.repeated(&self.current.as_ref()?.path)
    }

    pub(super) fn unreviewed_repeats(&self) -> usize {
        let files = self.repeated().map_or(&[][..], |(_, files)| files);
        let unreviewed = |p: &&Arc<str>| !self.marks.active.contains(p.as_ref());
        files.iter().filter(unreviewed).count()
    }

    pub(super) fn filtering_changes(&self) -> bool {
        if self.list.all() {
            self.list.changes().is_none() && self.s.as_ref().is_some_and(|s| !s.changes.is_empty())
        } else {
            self.list.filtering()
        }
    }

    pub(super) fn follow_gap(&mut self, next: &Snapshot) {
        let Some(hit) = &self.current else { return };
        if hit.change(Some(next)).is_some() {
            if matches!(self.route, Route::Gap(_)) {
                self.route = Route::File;
            }
        } else if self.route == Route::File && self.change().is_some() {
            let index = self
                .list
                .changes()
                .into_iter()
                .flat_map(|t| &t.files)
                .take_while(|p| p.as_ref() != hit.path)
                .filter(|p| next.changes.contains_key(p.as_ref()))
                .count();
            self.route = Route::Gap(index);
        }
    }

    // A file that only moved, an empty one that came or went and one without
    // lines whose name belongs to no viewer, because it opens as Hex.
    fn nothing_to_read(&self, path: &str) -> bool {
        let Some(s) = &self.s else { return true };
        let Some(change) = s.changes.get(path) else {
            return true;
        };
        let nothing = match self.stats.get(path) {
            // To Git, a file with its lines in another order is 100% the same.
            Some(counts) if *counts != Counts::default() => return false,
            Some(_) => matches!(change.kind, 'A' | 'D'),
            None => {
                let likely = FileInfo::expect(path);
                likely.format == Format::Text
                    && likely.language == Language::PLAIN
                    && s.changes.len() <= COMPARED
                    && change.countable()
            }
        };
        nothing || change.moved()
    }

    fn position(&self, tree: &Tree, listed: bool) -> Option<usize> {
        match self.route {
            Route::Gap(at) if !listed || !self.list.all() => Some(at),
            _ => tree.position(&self.current.as_ref()?.path),
        }
    }

    // The step to this changed file leads past the end of the list.
    fn starts_over(&self, back: bool, path: &str) -> bool {
        self.list.changes().is_some_and(|tree| {
            let steps = self.position(tree, false).zip(tree.position(path));
            steps.is_some_and(|(at, next)| (next < at) != back)
        })
    }

    pub(super) fn neighbor(&self, back: bool, next: Next) -> Option<String> {
        let listed = next == Next::Listed;
        let tree = if listed {
            self.list.tree()
        } else {
            self.list.changes()?
        };
        let current = self.current.as_ref().map(|h| h.path.as_str());
        // Page shortcuts follow the displayed list. If the file isn't in
        // it, keep our place even after a lookup or a change of filters.
        let at = self.position(tree, listed);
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
    /// What decides where a review begins is still on its way.
    pub(super) fn beginning(&self) -> bool {
        let r = &self.session;
        let unsorted = !r.counted && self.preferences.order == Order::Size;
        !r.list.all() && r.s.is_some() && (r.list.filtering() || r.marks.checking() || unsorted)
    }

    // A review begins at the top of the list, or where it was left.
    pub(super) fn begin(&mut self) {
        let r = &self.session;
        if r.current.is_some() || r.list.all() || self.beginning() {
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
            let files = self.session.list.tree().files.clone();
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

    pub(super) fn mark(&mut self, files: &[Arc<str>], on: bool) {
        self.read_marks();
        let r = &mut self.session;
        let Some(s) = &r.s else { return };
        let away = r.location.host().is_some();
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
        if away {
            let read = read.map(|(path, version)| (path.to_owned(), version));
            let new = files
                .iter()
                .filter(|p| r.marks.active.contains(&***p) != on);
            let new: Vec<_> = new.cloned().collect();
            let paths = files.iter().map(|path| path.to_string()).collect();
            self.jobs.mark(s.clone(), paths, new, on, read);
            r.marks.expect(files, on);
        } else if let Some(check) = r.marks.set(s, files, on, read, &r.repeats) {
            self.jobs.check_marks(s.clone(), check);
        }
        self.marks_changed();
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

    // Only while this window owns the place.
    pub(super) fn read_marks(&mut self) {
        let r = &mut self.session;
        // Another computer keeps its own.
        if r.location.host().is_some() {
            return;
        }
        if let Err(e) = r.marks.read(&crate::marks::dir(), &r.location) {
            self.warn(format!("Review marks won’t be saved · {e}"));
        }
    }

    /// Save them before the reader goes elsewhere or closes the window.
    pub(super) fn leave_marks(&mut self) {
        // Rarely more than an instant, since most have been looked at by now.
        let start = Instant::now();
        let late = || start.elapsed() > Duration::from_millis(500);
        let r = &mut self.session;
        if let Some(s) = &r.s {
            r.marks.finish(s, &late);
        }
        self.save_marks();
    }

    pub(super) fn save_marks(&mut self) {
        if let Err(e) = self.session.marks.save() {
            self.warn(format!("Could not save review marks · {e}"));
        }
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
        if next == Next::Change && self.session.starts_over(back, &hit.path) {
            let end = if back { "last" } else { "first" };
            self.message(format!("Continuing at the {end} change"));
        }
        self.open_at(hit, mode, jump);
        true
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

    /// The next file on another computer, so that the step to it doesn't wait.
    pub(super) fn text_ahead(&self) -> Option<Request> {
        let order = if self.follows_changes() {
            Next::Change
        } else {
            return None;
        };
        let (hit, mode) = self.next_file(false, order)?;
        let format = FileInfo::expect(&hit.path).format;
        let text = matches!(format, Format::Text | Format::Markdown);
        let files = self.session.files(hit.disk).filter(|_| text)?;
        Some(Request::new(files, hit.path, mode))
    }

    pub(super) fn follows_changes(&self) -> bool {
        let r = &self.session;
        r.change().is_some()
            || matches!(r.route, Route::Gap(_))
            || r.current.as_ref().is_some_and(|hit| !hit.disk)
                && (r.file_mode == Mode::Compare || matches!(r.doc, Some(Document::Missing)))
    }

    pub(super) fn can_step_change(&self) -> bool {
        let r = &self.session;
        r.viewer_changes() == Some(true)
            || r.interrupted().is_some()
            || r.change().is_some()
                && (r.archive.entry.is_some() || matches!(&r.doc, Some(Document::Text(_))))
            || !r.archives.is_empty()
                && [false, true]
                    .into_iter()
                    .any(|back| r.adjacent_member(back, true).is_some())
            // Accept a step while a large change order is being rebuilt. It
            // waits for that and the file read.
            || r.filtering_changes()
            || r.neighbor(false, Next::Change).is_some()
    }

    pub(super) fn cross_file(&mut self, back: bool) -> bool {
        if self.session.archive.entry.is_some() {
            // Go on from this cell.
            self.visit_member(None, self.session.archive.outer(), Jump::Start);
            if self.loading.is_none() {
                self.step_change(back);
            } else {
                self.queued_changes += if back { -1 } else { 1 };
            }
            return true;
        }
        if let Some((depth, name)) = self.session.adjacent_member(back, true) {
            self.visit_member(Some(name), depth, Jump::Change { back });
            return true;
        }
        self.step_file(back, Next::Change)
    }

    // A step starts from what is on screen. Wait for the file, a later block
    // or the frame that shows the last one, so that none is passed unseen.
    pub(super) fn can_step_now(&self) -> bool {
        let r = &self.session;
        self.loading.is_none()
            && !r.filtering_changes()
            && !matches!(&r.doc, Some(Document::Text(t)) if !r.view.settled(t))
    }

    pub(super) fn step_changes(&mut self, mut count: isize) {
        if count != 0 && self.loading.is_none() && self.resume_review(count) {
            return;
        }
        while count != 0 && self.can_step_now() {
            self.step_change(count < 0);
            count -= count.signum();
        }
        self.queued_changes += count;
    }

    fn step_change(&mut self, back: bool) {
        let r = &mut self.session;
        if let Some(stepped) = r.step_viewer(back, false) {
            if !stepped && !self.cross_file(back) {
                self.session.step_viewer(back, true);
            }
            return;
        }
        // Added or deleted as a whole.
        let whole = r.only().or(r.entry_only()).is_some();
        let marked = r.view.mode != Mode::Current || r.view.gutter.is_some();
        let Some(Document::Text(t)) = r
            .doc
            .as_ref()
            .filter(|_| r.change().is_some() && (whole || marked))
        else {
            self.cross_file(back);
            return;
        };
        let t = t.clone();
        if r.view.mode == Mode::Previous && !whole {
            // Previous has no gutter. Map the reading position into the
            // diff before advancing so the current file isn't skipped.
            self.choose_mode(Mode::Compare);
            self.queued_changes = if back { -1 } else { 1 };
            return;
        }
        if r.view.step(&t, back) {
            return;
        }
        let jump = if let Some(gutter) = &r.view.gutter {
            let Some(here) = r.view.standing_line(&t, back) else {
                return;
            };
            let last = if t.book.as_ref().is_none_or(|b| b.at_end(1, t.page)) {
                t.number(1, t.lines[1].len().saturating_sub(1))
            } else {
                usize::MAX
            };
            let complete = gutter.complete();
            let next = gutter.next(here, back, last);
            if next.is_none_or(|line| if back { line >= here } else { line <= here })
                && (!complete || self.cross_file(back))
            {
                return;
            }
            let Some(line) = next else {
                return;
            };
            Jump::Gutter { line, back }
        } else {
            Jump::Change { back }
        };
        if whole && self.cross_file(back) {
            return;
        }
        if let Some(book) = &t.book {
            let target = Page(book.clone(), t.page);
            self.session.pending = Some(jump.into());
            self.load(Some(target));
        } else if !matches!(jump, Jump::Change { .. }) || !self.cross_file(back) {
            self.session.view.land(&t, jump, None);
        }
    }
}

#[test]
fn a_review_goes_down_the_list_and_leaves_files_with_nothing_to_read_for_last() {
    let mut r = Session::new(Location::worktree("shop".into()));
    r.list.refilter(None, |f| f.all = false);
    let mut s = Snapshot::default();
    let mut stats = Stats::default();
    let files = [
        ("a.rs", Some(3)),
        ("b.rs", Some(9)),
        ("c.rs", Some(0)),
        ("d.rs", Some(5)),
        ("e.ttf", None),
        ("f.png", None),
        ("g.txt", Some(1)),
    ];
    for (path, plus) in files {
        // Renamed with its lines in another order.
        let renamed = path == "d.rs";
        let change = crate::git::Change {
            kind: if renamed { 'R' } else { 'A' },
            similarity: renamed.then_some(100),
            ..Default::default()
        };
        s.changes.insert(path.into(), change);
        if let Some(plus) = plus {
            stats.insert(path.into(), Counts { plus, minus: 0 });
        }
    }
    let none = Default::default();
    let lines = stats.iter().map(|(path, c)| (path.clone(), c.plus));
    let tree = (r.list.filter()).build(&s, &none, &lines.collect(), &r.repeats, Order::Size);
    r.list.receive(&Context::default(), tree, vec![]);
    r.stats = Arc::new(stats);
    r.s = Some(Arc::new(s));
    let mut read = vec![];
    while let Some(path) = r.neighbor(false, Next::Unreviewed) {
        r.marks.active.insert(path.clone());
        read.push(path);
    }
    assert_eq!(
        read,
        ["b.rs", "d.rs", "a.rs", "g.txt", "f.png", "c.rs", "e.ttf"]
    );
    r.current = Some(Hit::file("d.rs"));
    assert!(!r.starts_over(false, "g.txt") && !r.starts_over(true, "b.rs"));
    assert!(r.starts_over(false, "b.rs") && r.starts_over(true, "g.txt"));
}
