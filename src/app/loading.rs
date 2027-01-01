//! Apply snapshots and file reads without losing the user's place.
//! A refresh can supersede a read without superseding a navigation.
use super::*;
use crate::{
    document::{Request, Text},
    jobs::Loaded,
    overlap::Findings,
    watch::Changes,
};

impl Session {
    // Once open, preserve the layout and caret even if an edit
    // removes the last hunk.
    pub(super) fn shown_mode(&self, hit: &Hit) -> Mode {
        if let Some(entry) = &self.archive.entry
            && let Some(mode) = entry.only
        {
            mode
        } else if self.file_mode != Mode::Compare || self.change().is_some() {
            self.only().unwrap_or(self.file_mode)
        } else if self.doc.is_some() {
            self.view.mode
        } else if hit.base {
            Mode::Previous
        } else {
            Mode::Current
        }
    }

    fn gutter(&self, ctx: &Context, text: &Arc<Text>) -> Option<crate::gutter::Gutter> {
        if text.file_info.member || self.view.mode != Mode::Current || self.change().is_none() {
            return None;
        }
        crate::gutter::Gutter::start(
            ctx,
            self.s.as_ref()?,
            &self.current.as_ref()?.path,
            text,
            self.view.options,
        )
    }
}

impl App {
    /// Whether the list of files is different with them.
    pub(super) fn compared(&mut self, findings: anyhow::Result<Findings>) -> bool {
        let r = &mut self.session;
        let first = !std::mem::replace(&mut r.counted, true);
        let mut found = match findings {
            Ok(found) => found,
            // The last ones are better than none.
            Err(e) => {
                self.warn(format!("Line counts unavailable · {e:#}"));
                return false;
            }
        };
        let regroup = !found.repeats.same_files(&r.repeats);
        let sort = self.preferences.order == tree::Order::Size && *r.remaining != found.remaining;
        if sort && first && !r.list.all() {
            r.list.start_at_top();
        }
        if let (Some(Document::Text(t)), Some(hit)) = (&r.doc, &r.current)
            && let Some(new) = found.overlaps.get_mut(&hit.path)
        {
            Arc::make_mut(new).wait_for(t.version, r.overlaps.remove(&hit.path));
        }
        r.stats = Arc::new(found.stats);
        r.remaining = Arc::new(found.remaining);
        r.repeats = Arc::new(found.repeats);
        r.overlaps = found.overlaps;
        r.partial = found.partial;
        regroup || sort
    }

    pub(super) fn apply_snapshot(
        &mut self,
        ctx: &Context,
        s: Arc<Snapshot>,
        changes: Changes,
        tree_changed: bool,
        findings: Option<anyhow::Result<Findings>>,
    ) {
        self.activate_place();
        self.read_marks();
        let r = &mut self.session;
        if let Some(resolved) = &s.automatic
            && resolved.view.live()
        {
            r.default_branch = (resolved.view.base != "HEAD")
                .then(|| s.revision(true))
                .flatten()
                .map(|fork| (resolved.view.base.clone(), fork.to_owned()));
        }
        let renamed = tree_changed && r.follow_renames(&s);
        if renamed {
            self.edits.leave_file();
        }
        if tree_changed {
            r.follow_gap(&s);
            r.list.changes_outdated();
        }
        let old = r.s.as_deref();
        let reload = renamed
            || r.current
                .as_ref()
                .is_some_and(|hit| old.is_none_or(|old| changes.affects(old, &s, &hit.path)));
        let same_version = old.is_some_and(|old| old.right == s.right);
        let text_changed = old.is_none_or(|old| r.search.affected(old, &s, tree_changed));
        if let Some(Document::Json(explorer)) = &mut r.doc {
            explorer.refresh_schema(|path| old.is_none_or(|old| changes.affects(old, &s, path)));
        }
        let count = r.marks.active.len();
        if r.location.host().is_some() {
            r.marks.follow_there(&s);
        } else if let Some(check) = r.marks.refresh(&s, &changes) {
            self.jobs.check_marks(s.clone(), check);
        }
        let marks_changed = count != r.marks.active.len();
        // The disk behind a fixed version isn't watched. Another version is
        // the time to make up for that.
        self.sources_changed(if same_version { changes } else { Changes::All });
        // Line counts, the order by size and moves stay until this snapshot's
        // replace them, so the page doesn't change color twice.
        let r = &mut self.session;
        if let Some(findings) = findings {
            self.compared(findings);
        } else if tree_changed && let Some(old) = &r.s {
            Arc::make_mut(&mut r.repeats).keep(old, &s);
        }
        if self.session.s.is_none() {
            // The folder stood in for it until now.
            self.picker.growing = true;
            let r = &mut self.session;
            r.search.disk &= r.list.all() || r.search.named();
        }
        self.session.s = Some(s.clone());
        if self.session.snapshot_only() && !self.session.list.all() {
            self.show_all(true);
        } else if tree_changed {
            self.list_files();
        } else if marks_changed {
            self.marks_changed();
        }
        self.refresh_results(false, tree_changed, text_changed);
        // Whatever a scan opens, the reader may be waiting for another place.
        let lookup = self.lookup.take();
        // A fresh review worktree has no changes yet. Carry the
        // selected file across so the first edit can start there.
        let focus = self.focus_after_scan.take_if(|focus| {
            // It can still be among those that are on their way.
            let missing = |hit: &Hit| !s.changes.contains_key(&hit.path);
            s.coming == 0 || !matches!(focus, Focus::File(hit, _) if missing(hit))
        });
        if let Some(Focus::Source(source)) = focus {
            self.read_source(source, false);
        } else if let Some(Focus::Position(file)) = focus {
            self.open_position(file);
        } else if let Some(Focus::Reading(visit, text)) = focus {
            self.restore(*visit);
            if let Some(text) = text {
                self.session.doc = Some(Document::Text(text));
                self.load(None);
            }
        } else if let Some(Focus::File(hit, jump)) = focus
            && !self
                .session
                .current
                .as_ref()
                .is_some_and(|h| !h.disk && h.path == hit.path)
            && (s.changes.contains_key(&hit.path)
                || (s.right.is_none()
                    || self.session.inspection.is_some()
                    || self.session.snapshot_only())
                    && s.path_key(&hit.path, false).is_some())
        {
            let mode = if s.changes.contains_key(&hit.path) {
                Mode::Compare
            } else {
                Mode::Current
            };
            // Whatever this comparison had open before was never the goal.
            self.open_from(*hit, mode, jump, None, Route::File);
            self.session.leave_text();
        } else if self.session.current.is_none()
            && s.changes.is_empty()
            && self.session.location.single_file().is_some()
        {
            self.open_pair(Default::default());
        } else if reload {
            let r = &mut self.session;
            if !r.disk() {
                self.load(None);
            } else if let Some(Document::Text(t)) = &r.doc {
                // Optional Git results can arrive after the file opened.
                // Keep the text, layout and selection owned by the disk view.
                r.view.gutter = r.gutter(ctx, t);
            }
        }
        self.lookup = lookup;
    }

    pub(super) fn load(&mut self, page: Option<Page>) {
        if page.is_none() {
            self.session.archives.clear();
            self.session.table = None;
        }
        self.read_current(page)
    }

    pub(super) fn read_current(&mut self, page: Option<Page>) {
        let ahead = if page.is_some() {
            vec![]
        } else if self.session.location.host().is_some() {
            self.text_ahead().into_iter().collect()
        } else {
            self.images_ahead()
        };
        let r = &mut self.session;
        let Some(hit) = &r.current else { return };
        if r.files(hit.disk).is_none() {
            return;
        }

        let mode = r.shown_mode(hit);
        if r.view.mode != mode {
            r.archives.clear();
            r.doc = None;
            r.view.mode = mode;
            r.view.preferred_column = None;
        }
        if page.is_none() && r.doc.is_none() {
            r.view.gutter = None;
            r.view.paging = Default::default();
        }
        r.view.hover = None;
        self.jobs.cancel_hover();
        let loading = if page.is_some() {
            Loading::Page
        } else {
            Loading::File
        };
        self.loading = Some((Instant::now(), loading));
        let jump = r.pending.as_ref().map(|a| a.jump);
        let Some(request) = r.request() else { return };
        let request = Request {
            ignore_space: self.preferences.ignore_space,
            bookmark: r.bookmark.clone(),
            jump,
            block: if matches!(jump, Some(Jump::Start)) {
                0
            } else {
                r.block
            },
            reading: match &r.doc {
                Some(Document::Text(t)) if jump.is_none() && page.is_none() => {
                    r.view.capture_reading(t)
                }
                _ => r.pending.as_ref().and_then(|a| a.from.clone()),
            },
            clips: match &r.doc {
                Some(Document::Images(pics)) => pics.clips(),
                _ => Default::default(),
            },
            page,
            ..request
        };
        self.jobs.load(request, ahead);
    }

    /// Load what is too large to come from another computer by itself.
    pub(super) fn download(&mut self) {
        self.session.download = self.session.current.as_ref().map(|hit| hit.path.clone());
        self.load(None);
    }

    pub(super) fn cancel_download(&mut self) {
        self.session.download = None;
        self.load(None);
    }

    pub(super) fn choose_mode(&mut self, mode: Mode) {
        if let Some(previous) = self.session.visit() {
            self.session.remember(previous);
        }
        self.session.route = Route::File;
        self.change_mode(mode);
    }

    pub(super) fn change_mode(&mut self, mode: Mode) {
        self.interrupt();
        let r = &mut self.session;
        r.pending = match &r.doc {
            // Both revisions share page numbers, playback time and most text.
            Some(
                Document::Images(_) | Document::Pdf(_) | Document::Font(_) | Document::Markdown(_),
            ) => None,
            Some(Document::Table(_)) => {
                r.view.options.format = Format::Table;
                None
            }
            Some(Document::Text(t)) => Some(r.view.version_jump(t, mode).unwrap_or(Jump::Start)),
            _ => Some(Jump::Start),
        }
        .map(Into::into);
        if let Some(file) = &mut r.current {
            // Previous and Diff explicitly request Git content.
            file.disk &= mode == Mode::Current;
            file.base = mode == Mode::Previous;
            file.line = None;
        }
        r.file_mode = mode;
        r.view.preferred_column = None;
        r.doc = None;
        self.load(None);
    }

    pub(super) fn text_services(&self, t: &Arc<Text>) {
        let r = &self.session;
        let lang = r.view.options.language_of(t.file_info);
        if t.is_hex() {
            return;
        }
        self.jobs.highlight(t, lang);
        if t.book.is_none()
            && t.file_info.source_lines()
            && r.view.mode != Mode::Previous
            && crate::lsp::supported(lang)
            && let Some(hit) = &r.current
            && let Some(files) = r.project()
        {
            self.jobs.prepare(files, hit.relative().into_owned(), lang);
        }
    }

    pub(super) fn neighbor(&mut self, text: Arc<Text>) {
        if let Some(Document::Text(t)) = &self.session.doc
            && t.page.abs_diff(text.page) == 1
        {
            let side = usize::from(text.page > t.page);
            if self.session.view.paging.neighbors[side].is_none() {
                self.text_services(&text);
                self.session.view.paging.neighbors[side] = Some(text);
            }
        }
    }

    pub(super) fn loaded(&mut self, ctx: &Context, file: Loaded) {
        let Loaded {
            mut doc,
            remap,
            jump,
            archives,
            bookmark,
            above,
            link,
            table,
        } = file;
        self.session.link = link;
        self.session.download = None;
        self.session.passwords.settle();
        if table.is_some() {
            self.session.table = table;
        }
        // A live refresh may have started before the last move.
        if bookmark != self.session.bookmark {
            doc.restore(jump, self.session.bookmark.as_deref(), None);
        }
        if let (Document::Images(new), Some(Document::Images(old))) =
            (&mut doc, &mut self.session.doc)
        {
            new.follow(old);
        }
        if let (Document::Font(new), Some(Document::Font(old))) = (&mut doc, &mut self.session.doc)
        {
            new.follow(old);
        }
        self.session.archive.follow(&archives);
        self.session.archives = archives;
        let loading = self.loading.take().map(|(_, loading)| loading);
        let mut arrival = self.session.pending.take();
        if let Some(arrival) = &mut arrival
            && !arrival.typed.is_empty()
        {
            self.pending_input.splice(0..0, arrival.typed.drain(..));
            ctx.request_repaint();
        }
        // A new query, Escape or reversing direction can leave the
        // latest match in the block that's still on screen.
        if let Some(Loading::Match(page)) = loading {
            if self.session.view.find.destination() != Some(page) {
                return;
            }
            self.session.remember_find();
        }
        // Wrapping to the first or last hunk in a paged diff crosses
        // a file boundary when there are more files to review.
        if let (Some(Loading::Page), Some(Jump::Change { back }), Document::Text(t)) =
            (loading, jump, &doc)
            && (t.page == self.session.block || (t.page > self.session.block) == back)
            && self.cross_file(back)
        {
            return;
        }
        let r = &mut self.session;
        let matched = r.current.as_mut().and_then(|hit| {
            hit.line = None;
            hit.take_match()
        });
        let old = match &r.doc {
            Some(Document::Text(t)) => Some(t),
            _ => None,
        };
        let (text, block) = match &doc {
            Document::Text(t) => (Some(t), t.page),
            Document::Images(pics) => (None, pics.position()),
            // It may come back.
            Document::Missing => (None, r.block),
            _ => (None, 0),
        };
        let pair = old.zip(text);
        let same = pair.is_some_and(|(a, b)| Arc::ptr_eq(a, b));
        let land = |view: &mut View, t: &Text, jump| {
            view.land(t, jump, matched.as_deref());
            if arrival.as_ref().is_some_and(|a| !a.focus) {
                view.release_cursor();
            }
        };
        if same && let (Some(t), Some(jump)) = (text, jump) {
            land(&mut r.view, t, jump);
            return;
        }
        if let (Some(t), Some(hit)) = (text, &r.current)
            && let Some(overlap) = r.overlaps.get_mut(&hit.path)
        {
            let versions = [old.and_then(|t| t.version), t.version];
            Arc::make_mut(overlap).follow(versions, |line| remap.as_ref()?.newer(line, t));
        }
        let previous_block = std::mem::replace(&mut r.block, block);
        let mut stopped = None;
        let mut undo_changed = false;
        if let Some((old, new)) = pair
            && let (Some(a), Some(b)) = (&old.book, &new.book)
            && Arc::ptr_eq(a, b)
        {
            r.view.change_page(old, new);
        } else {
            // Page turns reuse the whole-file gutter. A replacement needs
            // its own comparison, even if the path hasn't changed.
            r.view.gutter = text.and_then(|t| r.gutter(ctx, t));
            r.view.paging = Default::default();
            if let (Some(map), Some(t)) = (remap, text) {
                undo_changed = old.is_some_and(|before| self.edits.follow(r, before, t));
                let active = |view: &View| {
                    view.selection
                        .is_some_and(|s| s.kind == SelectionKind::Active)
                };
                let typing = t.editable && active(&r.view);
                if pair.is_some()
                    && r.route == Route::File
                    && r.change().is_some()
                    && let (Some(hit), Some(version)) = (&r.current, t.version)
                    && !r.marks.matches(&hit.path, version)
                {
                    r.view.track_updates(t, &map);
                } else {
                    r.view.updates.clear();
                }
                r.view.track(t, &map);
                if typing && !active(&r.view) {
                    stopped = Some(edit::hint(&r.view, t));
                }
                r.view.find.refresh();
            } else if same {
                r.view.find.refresh();
            } else {
                r.view.updates.clear();
                if text.is_none() && r.doc.is_some() {
                    r.view.find.refresh();
                } else {
                    r.view.find.invalidate();
                }
                r.view.layouts = Default::default();
                r.view.symbols = Default::default();
                r.view.selection = None;
                r.view.occurrences = Default::default();
            }
        }
        if let Some(t) = text {
            if let Some(jump) = jump {
                land(&mut r.view, t, jump);
            } else if old.is_none() {
                r.view.resume(t, previous_block);
                if r.doc.is_some() {
                    // The file went away and came back, maybe much shorter.
                    r.view.anchor.restore();
                }
            }
            self.text_services(t);
        }
        if !same {
            // What the pointer found while loading belongs to the old text.
            self.session.view.hover = None;
            self.jobs.cancel_hover();
        }
        if let (None, Document::Table(new), Some(Document::Table(old))) =
            (jump, &mut doc, &mut self.session.doc)
        {
            new.keep(old);
        }
        self.session.doc = Some(doc);
        if let Some(text) = above {
            self.neighbor(text);
        }
        self.session.settle_format();
        if stopped.is_some() {
            self.edits.refuse();
        }
        if undo_changed {
            self.message("File changed at your last edit · Undo no longer available".into());
        } else if let Some(hint) = stopped {
            self.message(format!("File changed on disk · {hint}"));
        }
        if self.dialog == Some(Dialog::Symbols) {
            self.load_outline();
        }
    }
}
