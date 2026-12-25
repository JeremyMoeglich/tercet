//! Back and Forward follow files and comparison choices within a worktree.
//! A run of file visits shares its comparison. Only the boundary needs
//! to remember which revisions to reopen if the rendered review expires.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct History {
    pub files: VecDeque<Visit>,
    comparisons: VecDeque<Comparison>,
}

struct Comparison {
    location: Location,
    inspection: Option<log::Inspection>,
    current: Option<Visit>,
    all: bool,
    files: VecDeque<Visit>,
}

impl History {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.comparisons.is_empty()
    }

    fn cross(&mut self, session: &Session, current: Option<Visit>) {
        self.comparisons.push_back(Comparison {
            location: session.location.clone(),
            inspection: session.inspection.clone(),
            current,
            all: session.list.filter.all,
            files: std::mem::take(&mut self.files),
        });
        self.trim();
    }

    fn trim(&mut self) {
        let count = self.files.len()
            + self
                .comparisons
                .iter()
                .map(|c| 1 + c.files.len())
                .sum::<usize>();
        for _ in 256..count {
            match self.comparisons.front_mut() {
                Some(first) if !first.files.is_empty() => {
                    first.files.pop_front();
                }
                Some(_) => {
                    self.comparisons.pop_front();
                }
                None => {
                    self.files.pop_front();
                }
            }
        }
    }
}

impl Session {
    pub(super) fn worktree_return(&self) -> Option<&Compare> {
        self.location.comparison_root()?;
        let current = self.location.comparison().filter(|c| !c.live())?;
        self.last_working_comparison(current.target != crate::git::INDEX)
    }

    pub(super) fn last_working_comparison(&self, include_staged: bool) -> Option<&Compare> {
        self.history
            .comparisons
            .iter()
            .rev()
            .filter_map(|step| step.location.comparison())
            .find(|cmp| cmp.live() || include_staged && cmp.target == crate::git::INDEX)
    }

    pub(super) fn leave_comparison(&mut self) -> History {
        let mut history = std::mem::take(&mut self.history);
        history.cross(self, self.visit());
        self.forward = History::default();
        history
    }

    pub(super) fn visit(&self) -> Option<Visit> {
        use crate::track::Caret;
        let mut hit = self.current.clone()?;
        let view = &self.view;
        let mut block = self.block;
        let mut position = (view.anchor, view.focus);
        let pending = self.pending.as_ref().map(|a| a.jump);
        let (mut caret, mut context) = (Caret::None, None);
        if let Some(Jump::Restore {
            caret: saved,
            context: near,
            ..
        }) = pending
        {
            (caret, context) = (saved, near);
        } else if let Some(Document::Text(t)) = &self.doc {
            hit.line = None;
            if let Some(reading) = view.capture_reading(t) {
                let (side, line, column) = reading.position();
                caret = view.visible_caret(&reading.text);
                if caret != Caret::None {
                    context = reading.context();
                }
                hit.line = Some(line);
                hit.column = column;
                hit.base = side == 0;
            }
            // Keep the vertical offset of the source position, including
            // an explicit caret that lies just inside the next block.
            if view.reading_page == block {
                position.0 = view.reading;
            } else if caret != Caret::None {
                block = view.reading_page;
                position = (view.reading, Some(view.reading.row));
            }
        }
        Some(Visit {
            hit,
            route: self.route,
            caret,
            context,
            bookmark: self.bookmark.clone(),
            archive: self.archive.clone(),
            within: (self.within())
                .filter(|_| pending.is_none())
                .map(|(_, symbol)| symbol.within.clone())
                .unwrap_or_default(),
            viewport: matches!(pending, None | Some(Jump::Restore { .. })).then_some(position),
            mode: self.file_mode,
            split: view.split,
            options: view.options,
            block,
        })
    }

    // Anchor a series of renames (or an undo) to the same file on
    // the left. A still valid path takes precedence over a rename.
    pub(super) fn follow_renames(&mut self, next: &Snapshot) -> bool {
        let Some(old) = &self.s else { return false };
        if old.left != next.left
            || !(old.statuses.contains_key(&'R') || next.statuses.contains_key(&'R'))
        {
            return false;
        }
        let follow = |hit: &mut Hit| {
            if hit.disk
                || next.changes.contains_key(&hit.path)
                || next.path_key(&hit.path, false).is_some()
            {
                return false;
            }
            let original = old.path_on_side(&hit.path, true);
            let Some(name) = next.path_key(original, true) else {
                return false;
            };
            if name == hit.path {
                return false;
            }
            hit.path = name.into();
            true
        };
        for visit in self.history.files.iter_mut().chain(&mut self.forward.files) {
            // A rename carries the reading position, never edit focus.
            if follow(&mut visit.hit) && matches!(visit.caret, crate::track::Caret::Edit(_)) {
                visit.caret = crate::track::Caret::ReadOnly;
            }
        }
        if !self.current.as_mut().is_some_and(follow) {
            return false;
        }
        self.view.selection = None;
        self.pending = None;
        self.list.reveal = true;
        true
    }

    // A lookup can itself land in a changed file. Only deliberate file
    // opens advance the review. Use the same positions and lifetime as Back.
    pub fn interrupted(&self) -> Option<&Visit> {
        let s = self.s.as_deref()?;
        if self.current.is_none()
            || s.changes.is_empty()
            || matches!(self.route, Route::Gap(_))
            || (self.route == Route::File && self.change().is_some())
        {
            return None;
        }
        // The definition or result may be in this file, past unread changes.
        self.history.files.iter().rev().find(|v| {
            v.route != Route::Lookup
                && (matches!(v.route, Route::Gap(_)) || v.hit.change(Some(s)).is_some())
        })
    }

    pub fn visits(&self) -> impl Iterator<Item = &Visit> {
        self.history
            .files
            .iter()
            .rev()
            .chain(self.forward.files.iter().rev())
    }

    pub fn remember_find(&mut self) {
        let v = &mut self.view;
        if let Some(Document::Text(t)) = &self.doc
            && v.find.first_jump(t, v.rows(t), v.focus)
            && let Some(previous) = self.visit()
        {
            self.remember(previous);
        }
    }

    /// Keep up with where the reader is in a structured viewer.
    pub fn follow_viewer(&mut self) {
        let place = match &mut self.doc {
            Some(Document::Table(table)) => table
                .take_location()
                .map(|place| Bookmark::Table(place.into())),
            Some(Document::Markdown(page)) => page.take_location().map(Bookmark::Markdown),
            Some(Document::Json(explorer)) => explorer.take_location().map(Bookmark::Json),
            Some(Document::Pdf(pages)) => pages.take_location().map(Bookmark::Pdf),
            _ => return,
        };
        let moved = place.is_some() && place.as_ref() != self.bookmark.as_deref();
        if self.view.find.first_move(moved)
            && let Some(previous) = self.visit()
        {
            self.remember(previous);
        }
        if let Some(place) = place {
            self.bookmark = Some(Arc::new(place));
        }
    }

    pub fn remember(&mut self, visit: Visit) {
        self.history.files.push_back(visit);
        self.history.trim();
        self.forward = History::default();
    }

    // Which version it shows, or how.
    fn version(&self, visit: &Visit) -> &str {
        let [before, after] = self.side_labels();
        let format = match (visit.options.format, visit.bookmark.as_deref()) {
            (Format::Auto, Some(Bookmark::Table(_))) => Format::Table,
            (format, _) => format,
        };
        match self.only_for(&visit.hit).unwrap_or(visit.mode) {
            _ if !matches!(format, Format::Auto | Format::Lines | Format::Text) => {
                format.about().short
            }
            _ if visit.hit.external => "Read-only",
            _ if !self.has_comparison() => "",
            _ if !visit.hit.in_comparison(self.s.as_deref()) => "On disk",
            Mode::Previous => before,
            Mode::Current => after,
            Mode::Compare => "Diff",
        }
    }

    // The version is only worth a word where it isn't the one on screen.
    fn visit_row(&self, ui: &mut Ui, visit: &Visit, shown: &str) -> Response {
        let path = visit.archive.location(visit, self.s.as_deref());
        let width = ui.available_width();
        let version = Some(self.version(visit)).filter(|v| *v != shown);
        let within = fit_within(ui, &visit.within, width * 0.5, 13.);
        let mut detail = within.unwrap_or_default();
        if let Some(version) = version.filter(|v| !v.is_empty()) {
            if !detail.is_empty() {
                detail.push_str("  ·  ");
            }
            detail.push_str(version);
        }
        let name = fit(ui, &path, width - measure(ui, &detail) - 34.);
        ui.add(
            Button::new(name)
                .shortcut_text(detail)
                .min_size(vec2(width, 25.)),
        )
        .on_hover_text(path)
    }
}

impl App {
    pub(super) fn open(&mut self, hit: Hit, mode: Mode) {
        self.open_at(hit, mode, None);
    }
    pub(super) fn open_at(&mut self, hit: Hit, mode: Mode, jump: Option<Jump>) {
        self.open_from(hit, mode, jump, self.session.visit(), Route::File);
    }

    pub(super) fn open_lookup(&mut self, hit: Hit, mode: Mode) {
        self.open_from(hit, mode, None, self.session.visit(), Route::Lookup);
    }

    pub(super) fn open_from(
        &mut self,
        mut hit: Hit,
        mode: Mode,
        jump: Option<Jump>,
        previous: Option<Visit>,
        route: Route,
    ) {
        let mode = if hit.disk {
            Mode::Current
        } else if hit.base {
            // Search hits from the left revision use the pre-rename path.
            if let Some(s) = &self.session.s
                && let Some(key) = s.path_key(&hit.path, true)
                && key != hit.path
            {
                hit.path = key.to_owned();
            }
            if mode == Mode::Compare && hit.line.is_some() {
                Mode::Compare
            } else {
                Mode::Previous
            }
        } else if mode == Mode::Compare && hit.change(self.session.s.as_deref()).is_none() {
            Mode::Current
        } else {
            mode
        };
        let snapshot = self.session.s.as_deref();
        let same_file = |v: &Visit| {
            !v.archive.inside()
                && v.hit.path == hit.path
                && (v.hit.disk == hit.disk
                    || v.hit.in_comparison(snapshot) && hit.in_comparison(snapshot))
        };
        if hit.line.is_none() && previous.as_ref().is_some_and(same_file) {
            self.session.route = Route::File;
            let shown = self.session.view.mode;
            // Clicking the current path in the full list need not throw
            // away the diff. It already includes the current version.
            if matches!(
                self.session.doc,
                Some(Document::Error { .. } | Document::Missing)
            ) || (self.session.doc.is_none() && hit.disk && !self.session.disk())
            {
                // A failed or pending Git read does not count as showing
                // the file on disk. Retry through the chosen source.
                self.session.current = Some(hit);
                self.change_mode(mode);
            } else if shown == mode
                || self.session.only().is_some()
                || (self.session.list.filter.all && shown == Mode::Compare && mode == Mode::Current)
            {
                self.interrupt();
            } else if let Some(previous) = previous {
                self.session.remember(previous);
                self.change_mode(mode);
            }
            return;
        }
        // Look in both stacks before navigation clears Forward. An ordinary
        // file open restores the viewport, never a typing target.
        let prior = self.session.visits().find(|v| same_file(v));
        let mut options = prior.map(|v| v.options).unwrap_or_default();
        if hit.line.is_some() {
            if options.format == Format::JsonExplorer {
                options.language = Some(crate::language::Language::JSON);
            }
            // Text here is what the reader chose or what the file has.
            if options.format != Format::Text {
                options.format = Format::Lines;
            }
        }
        // Links between pages keep the reader in the preview.
        if route == Route::Lookup
            && hit.line.is_none()
            && matches!(self.session.doc, Some(Document::Markdown(_)))
            && crate::language::Language::detect(&hit.path, "")
                == crate::language::Language::MARKDOWN
        {
            options.format = Format::Markdown;
        }
        let resume = prior.filter(|v| hit.line.is_none() && jump.is_none() && v.viewport.is_some());
        // Another version has other rows. Use source coordinates instead.
        let jump = jump.or_else(|| {
            let v = resume?;
            if v.mode == mode {
                return None;
            }
            Some(Jump::Restore {
                context: None,
                side: usize::from(mode == Mode::Current || mode == Mode::Compare && !v.hit.base),
                line: v.hit.line?,
                column: v.hit.column,
                caret: Default::default(),
            })
        });
        let next = Visit {
            route,
            hit,
            caret: Default::default(),
            context: None,
            bookmark: prior.and_then(|v| v.bookmark.clone()),
            archive: prior.map(|v| v.archive.clone()).unwrap_or_default(),
            within: String::new(),
            viewport: resume.and_then(|v| v.viewport),
            mode,
            split: resume.map_or(self.preferences.split, |v| v.split),
            options,
            block: resume.map_or(0, |v| v.block),
        };
        if let Some(previous) = previous {
            self.session.remember(previous);
        }
        self.restore_at(next, jump, None);
    }
    pub(super) fn follow(&mut self, link: crate::moves::Link, line: usize) {
        self.open_lookup(
            Hit {
                line: Some(line),
                base: link.side == 1,
                ..Hit::file(link.path)
            },
            Mode::Compare,
        );
        self.session.leave_text();
    }
    pub(super) fn restore(&mut self, visit: Visit) {
        self.restore_at(visit, None, None);
    }
    pub(super) fn restore_at(
        &mut self,
        visit: Visit,
        jump: Option<Jump>,
        from: Option<crate::track::Reading>,
    ) {
        self.edits.leave_file();
        self.interrupt();
        self.focus_after_scan = None;
        self.session.pending = jump
            .or_else(|| {
                let hit = &visit.hit;
                let column = hit.column;
                if visit.viewport.is_some() {
                    return hit
                        .line
                        .filter(|_| visit.caret != crate::track::Caret::None)
                        .map(|line| Jump::Restore {
                            context: visit.context,
                            line,
                            side: usize::from(!hit.base),
                            column,
                            caret: visit.caret,
                        });
                }
                let mode = self.session.only_for(hit).unwrap_or(visit.mode);
                Some(hit.line.map_or(Jump::Start, |line| Jump::Line {
                    side: usize::from(mode != Mode::Previous && !hit.base),
                    line,
                    column,
                }))
            })
            .map(|jump| session::Arrival {
                focus: from.is_none(),
                from,
                ..jump.into()
            });
        let r = &mut self.session;
        let same = r.file_mode == visit.mode
            && (r.current.as_ref())
                .is_some_and(|h| h.disk == visit.hit.disk && h.path == visit.hit.path);
        // A table stays as it is while one of its values is open.
        let around = |place: &archive::Place, options| {
            let entry = place.entry.as_ref();
            entry.map_or(options, |entry| entry.options)
        };
        let start = matches!(r.pending.as_ref().map(|a| a.jump), None | Some(Jump::Start));
        let open = same
            && (self.loading.is_none() || r.archive.entry.is_some())
            && (start || visit.archive.entry.is_some())
            && (r.current.as_ref()).is_some_and(|h| h.external == visit.hit.external)
            && around(&r.archive, r.view.options) == around(&visit.archive, visit.options)
            && r.archive.path == visit.archive.path;
        let table = match r.doc.take() {
            _ if !open => None,
            Some(Document::Table(table)) if r.archive.entry.is_none() => Some(table),
            _ => r.table.take(),
        };
        if same {
            let shared = r
                .archive
                .path
                .iter()
                .zip(&visit.archive.path)
                .take_while(|(a, b)| a == b)
                .count();
            r.archives.truncate(shared + 1);
        } else {
            r.archives.clear();
            r.link = None;
        }
        self.session.route = visit.route;
        self.session.current = Some(visit.hit);
        if (self.session.route == Route::Lookup && self.session.interrupted().is_none())
            || (matches!(self.session.route, Route::Gap(_)) && self.session.change().is_some())
        {
            self.session.route = Route::File;
        }
        self.session.bookmark = visit.bookmark;
        self.session.archive = visit.archive;
        self.session.list.reveal = true;
        if self.session.expand_disk_path() {
            self.filter();
        } else {
            self.session.reveal_file();
        }
        let r = &mut self.session;
        r.view.zoom = Default::default();
        r.view.updates.clear();
        r.file_mode = visit.mode;
        r.view.split = visit.split;
        r.view.options = visit.options;
        r.block = visit.block;
        r.view.preferred_column = None;
        r.view.scroll = Vec2::ZERO;
        r.view.edge = None;
        r.view.offset = None;
        r.view.anchor = visit.viewport.map(|(anchor, _)| anchor).unwrap_or_default();
        r.view.reading = r.view.anchor;
        r.view.reading_page = visit.block;
        r.view.focus = visit.viewport.and_then(|(_, focus)| focus);
        r.view.find.close();
        let entry = r.archive.entry.is_some();
        match (table, &r.current) {
            (Some(mut table), Some(hit)) if !entry => {
                let place = match r.bookmark.as_deref() {
                    Some(Bookmark::Table(place)) => Some(&**place),
                    _ => None,
                };
                table.restore(None, place, None);
                r.view.mode = r.shown_mode(hit);
                r.pending = None;
                r.doc = Some(Document::Table(table));
            }
            (table, _) => {
                r.table = table;
                self.read_current(None);
            }
        }
    }
    pub(super) fn resume_review(&mut self, step: isize) -> bool {
        let Some(mut target) = self.session.interrupted().cloned() else {
            return false;
        };
        if let Some(previous) = self.session.visit() {
            self.session.remember(previous);
        }
        // Stepping always uses the diff. A one-sided view has different
        // display rows, so use its source position for that transition.
        if step != 0 && target.mode != Mode::Compare {
            target.hit.disk = false;
            target.mode = Mode::Compare;
            target.viewport = None;
        }
        self.restore(target);
        self.session.leave_text();
        self.queued_changes = step;
        true
    }

    pub(super) fn compare_to(&mut self, ctx: &Context, location: Location, how: Switch) {
        if self.session.location == location && self.session.inspection.is_none() {
            self.close();
            return;
        }
        let history = self.session.leave_comparison();
        self.switch(ctx, location, how);
        self.session.history = history;
        self.session.forward = History::default();
    }

    // The original comparison might also have been opened during a
    // detour, for example to look at the working copy of a commit.
    pub(super) fn end_inspection(&mut self, ctx: &Context) {
        let Some(i) = &self.session.inspection else {
            return;
        };
        self.return_to_comparison(ctx, i.original.clone());
    }

    pub(super) fn return_to_comparison(&mut self, ctx: &Context, location: Location) {
        let original = self
            .session
            .history
            .comparisons
            .iter()
            .rev()
            .find(|c| c.inspection.is_none() && c.location == location)
            .map(|c| (c.all, c.current.clone()));
        self.compare_to(ctx, location, Switch::Compare);
        if let Some((all, visit)) = original {
            self.restore_comparison(all, visit);
        }
    }

    fn restore_comparison(&mut self, all: bool, file: Option<Visit>) {
        if self.session.list.filter.all != all {
            self.show_all(all);
        }
        if let Some(visit) = file
            && self.session.visit().as_ref() != Some(&visit)
        {
            self.restore(visit);
        }
    }

    // Transfer skipped visits without opening intermediate files. A jump
    // to the previous comparison can skip the rest of the file list.
    pub(super) fn navigate(&mut self, ctx: &Context, forward: bool, steps: usize) {
        let mut current = self.session.visit();
        let r = &mut self.session;
        let (from, to) = if forward {
            (&mut r.forward, &mut r.history)
        } else {
            (&mut r.history, &mut r.forward)
        };
        let count = from.files.len();
        if steps > count && from.comparisons.is_empty() {
            if !forward {
                self.end_inspection(ctx);
            }
            return;
        }
        for file in from.files.drain(count.saturating_sub(steps)..).rev() {
            if let Some(previous) = current.replace(file) {
                to.files.push_back(previous);
            }
        }
        if steps <= count {
            if let Some(file) = current {
                self.restore(file);
            }
            return;
        }
        let target = from.comparisons.pop_back().unwrap();
        from.files = target.files;
        let (from, mut to) = (std::mem::take(from), std::mem::take(to));
        to.cross(&self.session, current);
        let how = if target.inspection.is_some() {
            Switch::Inspect
        } else {
            Switch::Compare
        };
        self.switch(ctx, target.location, how);
        self.session.inspection = target.inspection;
        let r = &mut self.session;
        (r.history, r.forward) = if forward { (to, from) } else { (from, to) };
        self.restore_comparison(target.all, target.current);
    }

    pub(super) fn history_button(&mut self, ui: &mut Ui, forward: bool) {
        let r = &self.session;
        let (visits, icon, title, key) = if forward {
            (&r.forward, Icon::ArrowRight, "Forward", keys::FORWARD)
        } else {
            (&r.history, Icon::ArrowLeft, "Back", keys::BACK)
        };
        let comparison = visits.comparisons.back();
        let visits = &visits.files;
        let enabled = self.available(commands::Action::Navigate(forward));
        let button = ui
            .add_enabled_ui(enabled, |ui| self.icons.button(ui, icon, "", false))
            .inner;
        if !enabled {
            return;
        }
        let button = button.on_hover_ui(|ui| {
            ui.label(hint(ui, title, key));
            if let Some(v) = visits.back() {
                ui.label(label(v.archive.location(v, r.s.as_deref()), FG));
            } else if let Some(c) = comparison {
                ui.label(self.subjects.label(&c.location));
            } else if let Some(i) = &self.session.inspection {
                ui.label(i.return_to());
            }
            ui.label(label("Right-click for history", DIM));
        });
        let mut steps = button.clicked().then_some(1);
        if !visits.is_empty() || comparison.is_some() {
            button.context_menu(|ui| {
                ui.set_width((ui.ctx().content_rect().width() - 24.).min(450.));
                if let Some(c) = comparison {
                    let title = self.subjects.label(&c.location);
                    if ui.add(Button::new(title).truncate()).clicked() {
                        steps = Some(visits.len() + 1);
                        ui.close();
                    }
                    if !visits.is_empty() {
                        ui.separator();
                    }
                }
                let here = r.visit();
                let shown = here.as_ref().map_or("", |v| r.version(v));
                let list = ScrollArea::vertical().max_height(300.);
                list.show_rows(ui, 25., visits.len(), |ui, rows| {
                    for i in rows {
                        if r.visit_row(ui, &visits[visits.len() - i - 1], shown)
                            .clicked()
                        {
                            steps = Some(i + 1);
                            ui.close();
                        }
                    }
                });
            });
        }
        if let Some(steps) = steps {
            self.navigate(ui.ctx(), forward, steps);
        }
    }
}
