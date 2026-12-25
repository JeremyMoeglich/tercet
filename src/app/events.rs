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

    fn apply(&mut self, ctx: &Context, event: Event) {
        match event {
            Event::Found(result) => {
                if let Some(Document::Text(t)) = &self.session.doc {
                    let view = &mut self.session.view;
                    view.find.receive(result, t, view.rows(t), view.top());
                }
            }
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
                self.session.disk_warning = error;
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
                    self.filter();
                }
                if self.session.disk() {
                    self.sources_changed(changes);
                }
                if update {
                    self.load(None);
                }
            }
            Event::Ignored(paths) => {
                for (i, path) in paths {
                    if let Some(row) = self.session.rows.get_mut(i)
                        && row.path == path
                    {
                        row.ignored = true;
                    }
                }
            }
            Event::Filtered(tree, rows) => {
                if !self.session.location.scanned() && (tree.warning.is_none() || !rows.is_empty())
                {
                    self.activate_place();
                }
                self.tree_nav.reanchor(ctx, &self.session.rows, &rows);
                self.session.tree = tree;
                self.session.replace_rows(rows);
                self.session.filtering = false;
                self.session.reveal_file();
                self.begin();
                if let Some(cursor) = self.tree_nav.row {
                    self.session.scroll_to = Some(cursor);
                }
            }
            Event::Snapshot {
                snapshot: s,
                changes,
                tree_changed,
                repeats,
                commits,
            } => {
                self.commits_arrived(&s, commits);
                if self.session.location.preview() {
                    self.session.tracking.next = None;
                    self.session.moves = None;
                }
                self.apply_snapshot(ctx, s, changes, tree_changed, repeats);
            }
            // A scan can produce several snapshots. The same review can
            // already be displaying a newer one.
            Event::Repeats(snapshot, repeats) => {
                if self.session.shows(&snapshot) {
                    let regroup = !repeats.same_files(&self.session.repeats);
                    self.session.repeats = Arc::new(repeats);
                    if regroup {
                        self.relist();
                    }
                }
            }
            Event::Moves(snapshot, links) => {
                if self.session.shows(&snapshot) {
                    self.session.moves = Some(links);
                }
            }
            Event::Marks(check) => {
                if self.session.marks.checked(check) && self.session.filter.hides_reviewed() {
                    self.filter();
                }
                self.begin();
            }
            Event::Stats(stats) => {
                let first = !std::mem::replace(&mut self.session.counted, true);
                match stats {
                    Ok(stats) => {
                        let sort = self.preferences.order == tree::Order::Size
                            && *self.session.stats != stats;
                        self.session.stats = Arc::new(stats);
                        if sort {
                            self.session.reset_scroll |= first && !self.session.filter.all;
                            self.relist();
                        }
                    }
                    // The last ones are better than none.
                    Err(e) => self.warn(format!("Line counts unavailable · {e}")),
                }
                self.begin();
            }
            Event::Error(msg) => self.warn(msg),
            Event::Message(msg) => self.message(msg),
            Event::Current => self.preview_ready(),
            Event::Done(issue) => {
                if matches!(issue, Some((crate::jobs::Issue::Program, _)))
                    && self.session.s.is_none()
                    && !self.session.filter.all
                    && self.session.comparison().is_some_and(Compare::live)
                {
                    self.show_all(true);
                }
                self.session.issue = issue;
                self.busy = false;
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
