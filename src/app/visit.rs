//! File navigation stays in the scope. Reuse the two history stacks for
//! recent files and reading positions, including visits ahead of us.
use super::*;

impl Review {
    pub(super) fn visit(&self) -> Option<Visit> {
        use crate::track::Caret;
        let mut hit = self.current.clone()?;
        let view = &self.view;
        let mut block = self.block;
        let mut position = (view.anchor, view.focus);
        let mut caret = Caret::None;
        if let Some(Document::Text(t)) = &self.doc {
            caret = view.visible_caret(t);
            hit.line = None;
            if let Some((side, line, column)) = view.reading_position(t) {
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
            via_result: self.via_result,
            caret,
            json: self.json.clone(),
            viewport: matches!(
                self.pending.map(|a| a.jump),
                None | Some(Jump::History { .. })
            )
            .then_some(position),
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
            // The new path can carry our reading position, never an
            // implicit typing target.
            hit.line = None;
            true
        };
        for visit in self.history.iter_mut().chain(&mut self.forward) {
            follow(&mut visit.hit);
        }
        if !self.current.as_mut().is_some_and(follow) {
            return false;
        }
        self.view.selection = None;
        self.pending = None;
        self.reveal = true;
        true
    }

    // A lookup can itself land in a changed file. Only deliberate file
    // opens advance the review. Use the same positions and lifetime as Back.
    pub fn interrupted(&self) -> Option<&Visit> {
        let current = self.current.as_ref()?;
        let s = self.s.as_deref()?;
        if s.changes.is_empty() || (!self.via_result && self.change().is_some()) {
            return None;
        }
        let last = self
            .history
            .iter()
            .rev()
            .find(|v| !v.via_result && v.hit.change(Some(s)).is_some())?;
        (last.hit.path != current.path).then_some(last)
    }

    pub fn visits(&self) -> impl Iterator<Item = &Visit> {
        self.history.iter().rev().chain(self.forward.iter().rev())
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

    pub fn remember(&mut self, visit: Visit) {
        if self.history.len() >= 256 {
            self.history.pop_front();
        }
        self.history.push_back(visit);
        self.forward.clear();
    }

    fn visit_row(&self, ui: &mut Ui, visit: &Visit) -> Response {
        let [before, after] = self.side_labels();
        let version = match self.only_for(&visit.hit).unwrap_or(visit.mode) {
            _ if visit.options.format == Format::JsonExplorer => "Explorer",
            _ if !self.location.has_comparison() => "",
            _ if !visit.hit.in_comparison(self.s.as_deref()) => "On disk",
            Mode::Previous => before,
            Mode::Current => after,
            Mode::Compare => "Diff",
        };
        let path = visit.hit.location(self.s.as_deref());
        let width = ui.available_width();
        let name = fit(ui, &path, width - measure(ui, version) - 34.);
        ui.add(
            Button::new(name)
                .shortcut_text(version)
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
        self.open_from(hit, mode, jump, self.review.visit());
    }

    pub(super) fn open_from(
        &mut self,
        mut hit: Hit,
        mode: Mode,
        jump: Option<Jump>,
        previous: Option<Visit>,
    ) {
        let mode = if hit.disk {
            Mode::Current
        } else if hit.base {
            // Search hits from the left revision use the pre-rename path.
            if let Some(s) = &self.review.s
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
        } else if mode == Mode::Compare && hit.change(self.review.s.as_deref()).is_none() {
            Mode::Current
        } else {
            mode
        };
        let snapshot = self.review.s.as_deref();
        let same_file = |v: &Visit| {
            v.hit.path == hit.path
                && (v.hit.disk == hit.disk
                    || v.hit.in_comparison(snapshot) && hit.in_comparison(snapshot))
        };
        if hit.line.is_none() && previous.as_ref().is_some_and(same_file) {
            self.review.via_result = false;
            let shown = self.review.view.mode;
            // Clicking the current path in the full list need not throw
            // away the diff. It already includes the current version.
            if matches!(
                self.review.doc,
                Some(Document::Error(_) | Document::Missing)
            ) || (self.review.doc.is_none() && hit.disk && !self.review.disk())
            {
                // A failed or pending Git read does not count as showing
                // the file on disk. Retry through the chosen source.
                self.review.current = Some(hit);
                self.change_mode(mode);
            } else if shown == mode
                || self.review.only().is_some()
                || (self.review.filter.all && shown == Mode::Compare && mode == Mode::Current)
            {
                self.close();
            } else if let Some(previous) = previous {
                self.review.remember(previous);
                self.change_mode(mode);
            }
            return;
        }
        // Look in both stacks before navigation clears Forward. An ordinary
        // file open restores the viewport, never a typing target.
        let prior = self.review.visits().find(|v| same_file(v));
        let mut options = prior.map(|v| v.options).unwrap_or_default();
        if hit.line.is_some() {
            if options.format == Format::JsonExplorer {
                options.language = Some(crate::language::Language::JSON);
            }
            options.format = Format::Text;
        }
        let split = self.review.view.split;
        let resume = prior.filter(|v| hit.line.is_none() && jump.is_none() && v.viewport.is_some());
        // When the layout differs, use source coordinates instead of a
        // display row from a different projection of this file.
        let jump = jump.or_else(|| {
            let v = resume?;
            if v.mode == mode && (mode != Mode::Compare || v.split == split) {
                return None;
            }
            Some(Jump::Version {
                side: usize::from(mode == Mode::Current || mode == Mode::Compare && !v.hit.base),
                line: v.hit.line?,
                column: v.hit.column,
                caret: Default::default(),
            })
        });
        let next = Visit {
            via_result: hit.mark.is_some(),
            hit,
            caret: Default::default(),
            json: prior.and_then(|v| v.json.clone()),
            viewport: resume.and_then(|v| v.viewport),
            mode,
            split,
            options,
            block: resume.map_or(0, |v| v.block),
        };
        if let Some(previous) = previous {
            self.review.remember(previous);
        }
        self.restore_at(next, jump);
    }
    pub(super) fn follow(&mut self, link: crate::moves::Link, line: usize) {
        let mode = if link.side == 0 {
            Mode::Current
        } else {
            Mode::Previous
        };
        self.open(
            Hit {
                line: Some(line),
                ..Hit::file(link.key)
            },
            mode,
        );
        self.review.leave_text();
    }
    pub(super) fn restore(&mut self, visit: Visit) {
        self.restore_at(visit, None);
    }
    pub(super) fn restore_at(&mut self, visit: Visit, jump: Option<Jump>) {
        self.edits.leave_file();
        self.close();
        self.review.pending = jump
            .or_else(|| {
                let hit = &visit.hit;
                let column = hit.column;
                if visit.viewport.is_some() {
                    return hit
                        .line
                        .filter(|_| visit.caret != crate::track::Caret::None)
                        .map(|line| Jump::History {
                            page: visit.block,
                            line,
                            base: hit.base,
                            column,
                            caret: visit.caret,
                        });
                }
                let mode = self.review.only_for(hit).unwrap_or(visit.mode);
                Some(hit.line.map_or(Jump::Start, |line| Jump::Line {
                    side: usize::from(mode != Mode::Previous && !hit.base),
                    line,
                    column,
                }))
            })
            .map(Into::into);
        self.review.via_result = visit.via_result;
        self.review.current = Some(visit.hit);
        if self.review.via_result && self.review.interrupted().is_none() {
            self.review.via_result = false;
        }
        self.review.json = visit.json;
        self.review.reveal = true;
        if self.review.expand_disk_path() {
            self.filter();
        } else {
            self.review.reveal_file();
        }
        let r = &mut self.review;
        r.view.zoom = Default::default();
        r.doc = None;
        r.file_mode = visit.mode;
        r.view.split = visit.split;
        r.view.options = visit.options;
        r.block = visit.block;
        r.view.preferred_column = None;
        r.view.scroll = Vec2::ZERO;
        r.view.offset = None;
        r.view.anchor = visit.viewport.map(|(anchor, _)| anchor).unwrap_or_default();
        r.view.reading = r.view.anchor;
        r.view.reading_page = visit.block;
        r.view.focus = visit.viewport.and_then(|(_, focus)| focus);
        r.view.find.close();
        self.load(None);
    }
    pub(super) fn resume_review(&mut self, step: isize) -> bool {
        let Some(mut target) = self.review.interrupted().cloned() else {
            return false;
        };
        if let Some(previous) = self.review.visit() {
            self.review.remember(previous);
        }
        // Stepping always uses the diff. A one-sided view has different
        // display rows, so use its source position for that transition.
        if step != 0 && target.mode != Mode::Compare {
            target.hit.disk = false;
            target.mode = Mode::Compare;
            target.viewport = None;
        }
        self.restore(target);
        self.review.leave_text();
        self.queued_changes = step;
        true
    }

    // Transfer the skipped visits to the opposite stack without opening
    // intermediate files or starting jobs for them.
    pub(super) fn navigate(&mut self, ctx: &Context, forward: bool, steps: usize) {
        if !forward && self.review.history.is_empty() {
            self.end_inspection(ctx);
            return;
        }
        let Some(mut target) = self.review.visit() else {
            return;
        };
        let (from, to) = if forward {
            (&mut self.review.forward, &mut self.review.history)
        } else {
            (&mut self.review.history, &mut self.review.forward)
        };
        if steps > from.len() {
            return;
        }
        for visit in from.drain(from.len() - steps..).rev() {
            to.push_back(target);
            target = visit;
        }
        self.restore(target);
    }

    pub(super) fn history_button(&mut self, ui: &mut Ui, forward: bool) {
        let r = &self.review;
        let (visits, icon, title, key) = if forward {
            (&r.forward, Icon::ArrowRight, "Forward", keys::FORWARD)
        } else {
            (&r.history, Icon::ArrowLeft, "Back", keys::BACK)
        };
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
                ui.label(label(v.hit.location(r.s.as_deref()), FG));
                ui.label(label("Right-click for history", DIM));
            } else if let Some(i) = &self.inspection {
                ui.label(i.return_to());
            }
        });
        let mut steps = button.clicked().then_some(1);
        if !visits.is_empty() {
            button.context_menu(|ui| {
                ui.set_width(330.);
                let list = ScrollArea::vertical().max_height(300.);
                list.show_rows(ui, 25., visits.len(), |ui, rows| {
                    for i in rows {
                        if r.visit_row(ui, &visits[visits.len() - i - 1]).clicked() {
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
