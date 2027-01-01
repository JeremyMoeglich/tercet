//! Apply completed work in order. Jobs discard superseded requests.
//! The window only checks facts about what is currently displayed.
use super::*;

impl App {
    pub(super) fn receive(&mut self, ctx: &Context) {
        while let Some(event) = self.jobs.next_event() {
            self.apply(ctx, event);
        }
    }

    // Most files are ready within milliseconds. Take one in the frame that
    // asked for it, since an empty page in between is a visible flash.
    pub(super) fn settle(&mut self, ctx: &Context) {
        let Some((since, _)) = self.loading else {
            return;
        };
        let until = since + Duration::from_millis(50);
        while self.session.doc.is_none()
            && self.loading.is_some()
            && let Some(event) = self.jobs.event_before(until)
        {
            self.apply(ctx, event);
        }
    }

    // What was asked for meanwhile failed, and only what has changed since is
    // read by itself. Files on disk were read when the reader connected.
    fn connected_again(&mut self) {
        let r = &self.session;
        if r.list.all() && !r.disk_list() {
            self.list_files();
        }
        if !self.session.disk() && matches!(self.session.doc, Some(Document::Error { .. })) {
            self.load(None);
        }
        if matches!(
            self.dialog,
            Some(Dialog::Paths | Dialog::Content | Dialog::Uses)
        ) && !self.picker.error.is_empty()
        {
            self.refresh_picker(Duration::ZERO);
        }
    }

    fn apply(&mut self, ctx: &Context, event: Event) {
        match event {
            Event::Folder(result) => {
                self.picker.searching = false;
                self.lookup = None;
                match result {
                    Ok(Some((location, file))) => {
                        self.opened(ctx, location, file);
                    }
                    Ok(None) => self.picker.focus = true,
                    Err(e) if self.dialog.is_some() => {
                        self.picker.error = e;
                        self.picker.focus = true;
                    }
                    Err(e) => self.warn(e),
                }
            }
            Event::Browse(start) => {
                self.picker.searching = false;
                self.browse(ctx, &start);
            }
            Event::Log(result) => {
                self.picker.searching = false;
                match result {
                    Ok((page, reviewed)) => self.log_loaded(ctx, page, reviewed),
                    Err(error) => self.picker.error = error,
                }
            }
            Event::Revisions(rows) => {
                self.revisions_loaded(rows);
            }
            Event::Range(result) => {
                self.range_ready(ctx, result);
            }
            Event::DefaultBranch(branch) => {
                self.session.default_branch = branch;
            }
            Event::DiskWatch(error) => {
                // A lost connection speaks for itself.
                let lost = self.session.offline().is_some();
                self.session.disk_warning = error.filter(|_| !lost);
            }
            Event::Disk(changes) => {
                let r = &self.session;
                let file = (r.current.as_ref().filter(|h| h.disk))
                    .and_then(|h| Some(r.location.root()?.join(h.relative())));
                let target = r.link.as_ref().and_then(|link| link.file.clone());
                let update = [file, target]
                    .iter()
                    .flatten()
                    .any(|path| changes.touches(path));
                let paths = r.disk_list() && changes.structural();
                self.refresh_results(true, paths, r.search.disk);
                if paths {
                    self.list_files();
                }
                if self.session.disk() {
                    self.sources_changed(changes);
                }
                if update {
                    self.load(None);
                }
            }
            Event::Ignored(paths) => self.session.list.ignored(paths),
            Event::Filtered(tree, rows, more) => {
                if !self.session.location.scanned() && (tree.warning.is_none() || !rows.is_empty())
                {
                    self.activate_place();
                }
                self.files_listed(ctx, tree, rows, more);
            }
            Event::Unlisted(reason) => self.not_listed(reason),
            Event::Snapshot {
                snapshot: s,
                changes,
                tree_changed,
                findings,
                since,
            } => {
                self.follow_commits(&s, since);
                if self.session.location.preview() {
                    self.session.tracking.next = None;
                    self.session.counted = false;
                }
                self.apply_snapshot(ctx, s, changes, tree_changed, findings);
                let lost = |(issue, _): &mut _| matches!(issue, crate::jobs::Issue::Connection);
                if self.session.issue.take_if(lost).is_some() {
                    self.connected_again();
                }
            }
            Event::Compared(findings) => {
                if self.compared(findings) {
                    self.changes_reordered();
                }
                self.begin();
            }
            Event::Marks(check) => {
                if self.session.marks.checked(check) {
                    self.marks_changed();
                }
                self.begin();
            }
            Event::Reviewed(active, revised) => {
                self.session.marks.hear(active, revised);
                self.marks_changed();
                self.begin();
            }
            Event::NotMarked(s, files, on, reason) => {
                // Another connection says itself which ones there are.
                let follow = |s: &Snapshot| s.there.map(|(follow, _)| follow);
                if self.session.s.as_deref().and_then(follow) == follow(&s) {
                    self.session.marks.take_back(&files, on);
                    self.marks_changed();
                }
                self.warn(reason);
            }
            Event::Error(msg) => self.warn(msg),
            Event::Message(msg) => self.message(msg),
            Event::Current => self.preview_ready(),
            Event::Done(issue) => {
                if matches!(issue, Some((crate::jobs::Issue::Program, _)))
                    && self.session.s.is_none()
                    && !self.session.list.all()
                    && self.session.comparison().is_some_and(Compare::live)
                {
                    self.show_all(true);
                }
                self.session.issue = issue;
                self.busy = false;
                if self.session.location.host().is_some() {
                    // No scan will open it now, but it can still be in memory.
                    let waits = self.session.doc.is_none() && self.loading.is_none();
                    if waits && self.session.offline().is_some() {
                        self.load(None);
                    }
                    self.session.marks.stop_waiting();
                    self.begin();
                }
                if self.session.location.preview() {
                    self.session.tracking.defer();
                }
                // Say why there is nothing to search.
                if self.session.s.is_none()
                    && matches!(self.dialog, Some(Dialog::Paths | Dialog::Content))
                {
                    self.refresh_picker(Duration::ZERO);
                }
            }
            Event::Neighbor(text) => self.neighbor(text),
            Event::Progress(name, Some(status)) => {
                self.progress
                    .entry(name)
                    .or_insert_with(|| (Instant::now(), String::new()))
                    .1 = status;
            }
            Event::Progress(name, None) => {
                self.progress.remove(&name);
            }
            Event::Levels(project, state) => self.levels.received(&project, state),
            Event::Hover(text) => {
                if let Some(hover) = &mut self.session.view.hover
                    && hover.requested
                {
                    hover.text = Some(text);
                }
            }
            Event::Link(link) => {
                if let Some(hover) = &mut self.session.view.hover
                    && hover.requested
                {
                    hover.link = link;
                }
            }
            Event::Open(link) => self.link_found(link),
            Event::File(file) => self.loaded(ctx, file),
            Event::Outline(result) => {
                self.picker.searching = false;
                match result {
                    Ok(outline) => self.outline_received(outline),
                    Err(e) => {
                        self.picker.outline = Default::default();
                        self.picker.error = e;
                    }
                }
            }
            Event::Results(hits, origin) => {
                self.search_results(ctx, origin, hits, false);
                self.picker.growing = false;
            }
            Event::Missed(missed) => self.session.search.missed = Some(missed),
            Event::Around(places) => self.session.search.place(places),
            Event::Partial(hits) => self.partial_results(ctx, hits),
            Event::Definitions(hits) => self.definitions_found(ctx, hits),
            Event::Uses(uses) => self.show_uses(uses),
            Event::Followed(found) => self.uses_followed(ctx, found),
            Event::Prepared(result) => self.checkout_ready(result),
            Event::CheckedOut(result) => self.checkout_finished(ctx, result),
            Event::CheckoutMatches(matches) => self.session.tracking.matches = Some(matches),
            Event::ServerTip(tip) => self.session.tracking.checked(tip),
            Event::Clone(root) => self.session.tracking.clone = root,
            Event::Remotes(result) => {
                self.picker.searching = false;
                match result {
                    Ok(list) => self.set_remotes(list),
                    Err(e) => self.picker.error = e,
                }
            }
            Event::Listing(result) => {
                self.picker.searching = false;
                match result {
                    Ok(list) => self.listing_received(list),
                    Err(e) => self.picker.error = e,
                }
            }
            Event::Subjects(subjects) => self.subjects.learn(subjects),
            Event::ProjectBranches(names) => {
                self.picker.branches = Some(names);
                self.picker.keys.reveal = !self.picker.list.query.is_empty();
            }
            Event::Worktrees(result) => {
                self.picker.searching = false;
                match result {
                    Ok(list) => {
                        self.picker.checkouts = list;
                        self.picker.keys.reveal = true;
                    }
                    Err(e) => self.picker.error = e,
                }
            }
            Event::Summary(root, status) => {
                if let Some(w) = self
                    .picker
                    .checkouts
                    .trees
                    .iter_mut()
                    .find(|w| w.root == root)
                {
                    w.summary = status
                }
            }
        }
    }
}
