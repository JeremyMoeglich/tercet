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
            if let Some((side, line, column)) = view.source_position(t) {
                hit.line = (caret != Caret::None).then_some(line);
                hit.column = column;
                hit.base = side == 0;
            }
            // The caret can be in the next block with the top of
            // the viewport still in this one. Resume on its own page.
            if caret != Caret::None && view.reading_page != block {
                block = view.reading_page;
                position = (view.reading, Some(view.reading.row));
            }
        }
        Some(Visit {
            hit,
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

    pub fn visits(&self) -> impl Iterator<Item = &Visit> {
        self.history.iter().rev().chain(self.forward.iter().rev())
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
            _ if visit.hit.disk => "On disk",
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
    pub(super) fn open_at(&mut self, mut hit: Hit, mode: Mode, jump: Option<Jump>) {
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
        let previous = self.review.visit();
        if hit.line.is_none()
            && previous
                .as_ref()
                .is_some_and(|v| v.hit.path == hit.path && v.hit.disk == hit.disk)
        {
            if self.review.view.mode == mode || self.review.only().is_some() {
                self.close();
            } else if let Some(previous) = previous {
                self.review.remember(previous);
                self.change_mode(mode);
            }
            return;
        }
        // Look in both stacks before navigation clears Forward. An ordinary
        // file open restores the viewport, never a typing target.
        let prior = self
            .review
            .visits()
            .find(|v| v.hit.disk == hit.disk && v.hit.path == hit.path);
        let mut options = prior.map(|v| v.options).unwrap_or_default();
        if hit.line.is_some() {
            if options.format == Format::JsonExplorer {
                options.language = Some(crate::language::Language::JSON);
            }
            options.format = Format::Text;
        }
        let split = self.review.view.split;
        let resume = prior.filter(|v| {
            hit.line.is_none()
                && jump.is_none()
                && v.mode == mode
                && (mode != Mode::Compare || v.split == split)
        });
        let next = Visit {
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
    fn restore_at(&mut self, visit: Visit, jump: Option<Jump>) {
        self.edits.leave_file();
        self.close();
        self.review.pending = jump
            .or_else(|| {
                let hit = &visit.hit;
                let column = hit.column;
                if visit.viewport.is_some() {
                    return hit.line.map(|line| Jump::History {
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
        self.review.current = Some(visit.hit);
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
        r.view.focus = visit.viewport.and_then(|(_, focus)| focus);
        r.view.find.close();
        self.load(None);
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
