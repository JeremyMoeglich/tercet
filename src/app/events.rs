//! Apply completed work in order. Jobs discard superseded requests.
//! The window only checks facts about what is currently displayed.
use super::*;

impl App {
    pub(super) fn receive(&mut self, ctx: &Context) {
        while let Some(event) = self.jobs.next_event() {
            match event {
                Event::Found(result) => {
                    if let Some(Document::Text(t)) = &self.review.doc {
                        let view = &mut self.review.view;
                        view.find.receive(result, t, view.rows(t), view.top());
                    }
                }
                Event::Folder(result) => {
                    self.searching = false;
                    match result {
                        Ok(Some(location)) => self.switch(ctx, location, Switch::Recent),
                        Ok(None) => self.focus = true,
                        Err(e) if self.dialog.is_some() => {
                            self.search_error = e;
                            self.focus = true;
                        }
                        Err(e) => self.warn(e),
                    }
                }
                Event::Log(result) => {
                    self.searching = false;
                    match result {
                        Ok(commits) => {
                            self.log.loaded(commits, &self.query, &mut self.chosen);
                            self.focus |= self.chosen != 0;
                        }
                        Err(error) => self.search_error = error,
                    }
                }
                Event::Revisions(rows) => {
                    self.revisions_loaded(rows);
                }
                Event::Range(result) => {
                    self.range_ready(ctx, result);
                }
                Event::DefaultBranch(branch) => {
                    self.review.default_branch = branch;
                }
                Event::Qualified(location) => {
                    if self.review.location == location {
                        continue;
                    }
                    self.review.location = location;
                    if let Some(Dialog::Revisions(pick)) = self.dialog {
                        self.load_revisions(pick);
                    }
                }
                Event::DiskWatch(error) => {
                    self.review.disk_warning = error;
                }
                Event::Disk(changes) => {
                    let r = &self.review;
                    let update = r.current.as_ref().is_some_and(|h| {
                        h.disk
                            && r.location
                                .root()
                                .is_some_and(|root| changes.touches(&root.join(h.relative())))
                    });
                    let paths = r.disk_list() && changes.structural();
                    self.refresh_results(paths, r.search.disk);
                    if paths {
                        self.filter();
                    }
                    if self.review.disk() {
                        self.sources_changed(changes);
                    }
                    if update {
                        self.load(None);
                    }
                }
                Event::Ignored(paths) => {
                    for (i, path) in paths {
                        if let Some(row) = self.review.rows.get_mut(i)
                            && row.path == path
                        {
                            row.ignored = true;
                        }
                    }
                }
                Event::Filtered(tree, rows) => {
                    if self.review.location.folder() && (tree.warning.is_none() || !rows.is_empty())
                    {
                        self.activate_scope();
                    }
                    self.tree_nav.reanchor(ctx, &self.review.rows, &rows);
                    self.review.tree = tree;
                    self.review.rows = rows;
                    self.review.filtering = false;
                    self.review.reveal_file();
                    if let Some(cursor) = self.tree_nav.row {
                        self.review.scroll_to = Some(cursor);
                    }
                }
                Event::Snapshot {
                    snapshot: s,
                    changes,
                    tree_changed,
                } => {
                    if self.review.location.preview() {
                        self.review.tracking.next = None;
                    }
                    self.apply_snapshot(ctx, s, changes, tree_changed);
                }
                Event::Moves(snapshot, links) => {
                    // A scan can produce several snapshots. The same review
                    // can already be displaying a newer one.
                    if self
                        .review
                        .s
                        .as_ref()
                        .is_some_and(|s| snapshot.ptr_eq(&Arc::downgrade(s)))
                    {
                        self.review.moves = Some(links);
                    }
                }
                Event::Marks(check) => {
                    if self.review.marks.checked(check) && self.review.filter.hides_reviewed() {
                        self.filter();
                    }
                }
                Event::Stats(stats) => {
                    let reorder = self.review.filter.order == tree::Order::Size
                        && *self.review.stats != stats;
                    self.review.stats = Arc::new(stats);
                    if reorder {
                        if self.review.filter.all {
                            self.review.change_order = Default::default();
                        } else {
                            self.filter();
                        }
                    }
                }
                Event::Error(msg) => self.warn(msg),
                Event::Current => self.preview_ready(),
                Event::Done(issue) => {
                    if matches!(issue, Some((crate::jobs::Issue::Git, _)))
                        && self.review.s.is_none()
                        && !self.review.filter.all
                        && self.review.comparison().is_some_and(Compare::live)
                    {
                        self.show_all(true);
                    }
                    self.review.issue = issue;
                    self.busy = false;
                    if self.review.location.preview() {
                        self.review.tracking.defer();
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
                    if let Some(hover) = &mut self.review.view.hover
                        && hover.requested
                    {
                        hover.text = Some(text);
                    }
                }
                Event::File(file) => self.loaded(ctx, file),
                Event::Outline(result) => {
                    self.searching = false;
                    match result {
                        Ok(mut outline) => {
                            outline.filter(&self.query);
                            self.outline = outline;
                        }
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Results(hits, origin) => {
                    self.search_results(ctx, origin, hits);
                }
                Event::Prepared(result) => self.checkout_ready(ctx, result),
                Event::CheckedOut(result) => self.checkout_finished(ctx, result),
                Event::CheckoutMatches(matches) => self.review.tracking.matches = Some(matches),
                Event::ServerTip(tip) => self.review.tracking.checked(tip),
                Event::Remotes(result) => {
                    self.searching = false;
                    match result {
                        Ok(list) => self.set_remotes(list),
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Listing(result) => {
                    self.searching = false;
                    match result {
                        Ok(list) => self.server.received(list, &self.query),
                        Err(e) => self.search_error = e,
                    }
                }
                Event::ProjectBranches(names) => {
                    self.project_branches = Some(names);
                    self.picker_keys.reveal = !self.query.is_empty();
                }
                Event::Worktrees(result) => {
                    self.searching = false;
                    match result {
                        Ok(list) => {
                            self.checkouts = list;
                            self.picker_keys.reveal = true;
                        }
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Summary(root, status) => {
                    if let Some(w) = self.checkouts.trees.iter_mut().find(|w| w.root == root) {
                        w.summary = status
                    }
                }
            }
        }
    }
}
