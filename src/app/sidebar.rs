use super::*;
use tree::Order;

const ROW: f32 = 27.;

impl Review {
    pub(super) fn empty_list(&self) -> &'static str {
        if self.filter.unreviewed
            && self
                .s
                .as_ref()
                .is_some_and(|s| self.reviewed.len() == s.changes.len() && !s.changes.is_empty())
        {
            "All changes reviewed"
        } else if self.tree.warning.is_some() {
            "Some files could not be listed"
        } else if self.filter.active() {
            "No matching files"
        } else if self.disk_list() {
            "This folder is empty"
        } else if self.filter.all {
            "This snapshot is empty"
        } else {
            "No changes in this comparison"
        }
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
        self.scroll_to = self
            .rows
            .iter()
            .position(|row| !row.folder && *row.path == hit.path);
    }

    // Visit the filtered tree in display order, independent of which
    // folders are folded. Remember both ends so navigation can wrap.
    fn neighbor(&self, back: bool, unreviewed: bool) -> Option<String> {
        let current = self
            .current
            .as_ref()
            .filter(|h| h.disk == self.disk_list())
            .map(|h| h.path.as_str());
        let (mut first, mut last, mut before, mut after) = (None, None, None, None);
        let mut passed = false;
        self.tree.visit(&mut |path| {
            if Some(path) == current {
                passed = true;
            } else if !unreviewed || !self.reviewed.contains_key(path) {
                first.get_or_insert(path);
                last = Some(path);
                if passed {
                    after.get_or_insert(path);
                } else {
                    before = Some(path);
                }
            }
        });
        if back {
            before.or(last)
        } else {
            after.or(first)
        }
        .map(str::to_owned)
    }
}

impl App {
    pub(super) fn filter(&mut self) {
        let r = &mut self.review;
        if let Some(files) = r.files(r.disk_list()) {
            if r.reveal {
                r.expand_disk_path();
            }
            r.filtering = true;
            self.jobs.filter(
                files,
                r.filter.clone(),
                r.stats.clone(),
                r.expansions[r.folds()].clone(),
                if r.filter.unreviewed {
                    r.reviewed.keys().cloned().collect()
                } else {
                    Default::default()
                },
            );
        } else {
            r.filtering = false;
            self.jobs.clear_filter();
        }
    }

    pub(super) fn refilter(&mut self) {
        self.tree_cursor = None;
        self.open_filtered = false;
        self.review.expansions[1] = Default::default();
        self.review.reset_scroll = true;
        self.review.reveal = !self.review.filter.active();
        self.filter();
    }

    pub(super) fn show_all(&mut self, all: bool) {
        let r = &mut self.review;
        r.filter.all = all;
        r.filter.kind = None;
        r.filter.unreviewed = false;
        r.filter.hide_deferred = false;
        r.rows.clear();
        r.tree = Default::default();
        if r.search.disk != r.disk_list() {
            r.search.invalidate();
        }
        self.refilter();
    }

    pub(super) fn reveal_current(&mut self) {
        self.sidebar_hidden = false;
        let r = &mut self.review;
        r.reveal = true;
        let all = r.disk() || r.change().is_none();
        if r.filter.all != all {
            r.filter.clear();
            self.show_all(all);
        } else if r.filter.active() || r.expand_disk_path() {
            r.filter.clear();
            self.refilter();
        } else {
            r.reveal_file();
        }
    }

    pub(super) fn fold(&mut self, path: Option<String>, open: bool) {
        let r = &mut self.review;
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
        if self.review.filter.all {
            Mode::Current
        } else {
            self.preferred_mode
        }
    }

    pub(super) fn step_file(&mut self, back: bool, unreviewed: bool) {
        if let Some(path) = self.review.neighbor(back, unreviewed) {
            self.open(self.review.tree_hit(&path), self.list_mode());
        }
    }

    pub(super) fn mark(&mut self, path: &str, advance: bool) {
        if let Err(e) = self.review.mark(path, advance) {
            self.problem = format!("Could not mark {path} as reviewed · {e}");
            return;
        }
        if advance {
            self.step_file(false, true);
        }
        if self.review.filter.unreviewed {
            self.filter();
        }
    }

    pub(super) fn mark_current(&mut self, advance: bool) {
        if let Some(hit) = self.review.current.clone() {
            self.mark(&hit.path, advance);
        }
    }

    fn filter_menu(&mut self, ui: &mut Ui) {
        ui.set_min_width(204.);
        if !self.review.filter.all {
            let f = &mut self.review.filter;
            let mut changed = false;
            for (kind, title) in [
                (None, "Any change"),
                (Some('M'), "Modified"),
                (Some('A'), "Added"),
                (Some('D'), "Deleted"),
                (Some('R'), "Renamed"),
                (Some('T'), "Type changed"),
                (Some('U'), "Unresolved conflicts"),
            ] {
                changed |= ui.selectable_value(&mut f.kind, kind, title).changed();
            }
            ui.separator();
            changed |= ui
                .checkbox(&mut f.unreviewed, "Unreviewed changes")
                .changed();
            changed |= ui
                .checkbox(&mut f.hide_deferred, "Hide generated files")
                .on_hover_text("Also hides file types whose counts were deferred in bulk imports")
                .changed();
            ui.separator();
            for (order, label) in [
                (Order::Folders, "Folder tree"),
                (Order::Paths, "Flat list by path"),
                (Order::Size, "Largest changes first"),
            ] {
                let item = ui.selectable_value(&mut f.order, order, label);
                changed |= item.changed();
                if order == Order::Size {
                    item.on_hover_text(
                        "Sort by added and removed lines. Files without counts come last.",
                    );
                }
            }
            if changed {
                self.refilter();
            }
            ui.separator();
        }
        if self.review.filter.all || self.review.filter.order == Order::Folders {
            for (open, name) in [(false, "Collapse all"), (true, "Expand all")] {
                if ui.button(name).clicked() {
                    self.fold(None, open);
                    ui.close();
                }
            }
        }
        if ui.button("Reveal current file").clicked() {
            self.reveal_current();
            ui.close();
        }
        if ui
            .button(if self.review.filter.all && !self.review.filter.active() {
                "Copy visible file paths"
            } else {
                "Copy listed paths"
            })
            .clicked()
        {
            let mut list = String::new();
            self.review.tree.visit(&mut |p| {
                if !list.is_empty() {
                    list.push('\n');
                }
                list.push_str(p);
            });
            ui.ctx().copy_text(list);
            ui.close();
        }
    }

    pub(super) fn choose_row(&mut self) {
        if self.review.filtering {
            self.open_filtered = true;
            return;
        }
        let rows = &self.review.rows;
        let row = self
            .tree_cursor
            .take()
            .and_then(|i| rows.get(i))
            .or_else(|| rows.iter().find(|r| !r.folder))
            .or_else(|| rows.first());
        if let Some(row) = row {
            if row.folder {
                self.fold(Some(row.path.to_string()), false);
                self.focus_filter = true;
            } else {
                self.open(self.review.tree_hit(&row.path), self.list_mode());
            }
        }
    }

    fn filter_field(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add_space(7.);
            Frame::new()
                .fill(FIELD)
                .stroke(Stroke::new(
                    1.,
                    if self.review.filter.active() {
                        ACCENT
                    } else {
                        BORDER
                    },
                ))
                .corner_radius(5)
                .inner_margin(Margin::symmetric(5, 2))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 10.);
                    ui.spacing_mut().item_spacing.x = 2.;
                    ui.horizontal(|ui| {
                        let menu = self
                            .icons
                            .button(ui, Icon::ListFilter, "", self.review.filter.active())
                            .on_hover_text(if self.review.filter.all {
                                "Organize files"
                            } else {
                                "Filter changes and organize the tree"
                            });
                        Popup::menu(&menu).show(|ui| self.filter_menu(ui));
                        let f = &mut self.review.filter;
                        let hint_text = if f.unreviewed {
                            "Unreviewed changes"
                        } else if f.hide_deferred {
                            "Generated files hidden"
                        } else {
                            match f.kind {
                                Some('A') => "Added files",
                                Some('D') => "Deleted files",
                                Some('M') => "Modified files",
                                Some('R') => "Renamed files",
                                Some('T') => "Type changed",
                                Some('U') => "Unresolved conflicts",
                                _ if !f.all && f.order == Order::Size => "Largest changes first",
                                _ if !f.all && f.order == Order::Paths => "Flat list by path",
                                _ => "Filter files and folders",
                            }
                        };
                        let id = Id::unique("filter");
                        if !ui.memory(|m| m.has_focus(id)) {
                            self.tree_cursor = None;
                        } else if let Some(last) = self.review.rows.len().checked_sub(1) {
                            let step = list_step(ui, 10);
                            if step != 0 {
                                let row = self.tree_cursor.map_or_else(
                                    || {
                                        if step > 0 {
                                            (step as usize - 1).min(last)
                                        } else {
                                            (last + 1).saturating_add_signed(step)
                                        }
                                    },
                                    |n| n.saturating_add_signed(step).min(last),
                                );
                                self.tree_cursor = Some(row);
                                self.review.scroll_to = Some(row);
                            }
                        }
                        let mut field = TextEdit::singleline(&mut f.query)
                            .frame(Frame::NONE)
                            .id(id)
                            .hint_text(hint_text)
                            .desired_width((ui.available_width() - 28.).max(40.))
                            .show(ui);
                        let response = field.response.response.on_hover_text(hint(
                            ui,
                            "Filter paths · Commas combine terms, ! excludes, ./ matches from the root",
                            keys::TREE_FILTER,
                        ));
                        if self.focus_filter {
                            response.request_focus();
                            field.state.cursor.set_char_range(Some(
                                text::CCursorRange::select_all(&field.galley),
                            ));
                            field.state.store(ui.ctx(), response.id);
                            self.focus_filter = false;
                        }
                        let clear = f.active()
                            && ui
                                .add(Button::image(self.icons.image(Icon::X, DIM)).frame(false))
                                .on_hover_text("Clear filters")
                                .clicked();
                        if clear {
                            f.clear();
                        }
                        if clear || response.changed() {
                            self.refilter();
                        }
                        if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            self.choose_row();
                        }
                    });
                });
        });
    }

    pub(super) fn sidebar(&mut self, ui: &mut Ui) {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 43.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(6.);
                let snapshot = self.review.snapshot();
                let full = if snapshot { "Snapshot" } else { "All files" };
                for (all, name) in [(false, "Changes"), (true, full)] {
                    if !all && (self.review.location.folder() || self.review.location.snapshot_only()) { continue; }
                    let tab = self.foil.tab(
                        ui,
                        Surface::TreeTab,
                        name,
                        self.review.filter.all == all,
                        Sense::click(),
                    );
                    if all && snapshot {
                        if let Some(rev) = self.review.s.as_ref().and_then(|s|s.right.as_deref()) {
                            tab.clone().on_hover_text(format!("Browse files in {} · read only", crate::git::ref_label(rev)));
                        }
                    } else if all {
                        tab.clone().on_hover_text("Browse this folder on disk, including hidden and ignored files");
                    } else if !self.busy
                        && let Some(s) = &self.review.s
                    {
                        tab.clone().on_hover_ui(|ui| {
                            ui.label(change_summary(s, &self.review.stats));
                        });
                    }
                    if tab.clicked() && all != self.review.filter.all {
                        self.show_all(all);
                    }
                }
                if snapshot && let Some(root)=self.review.worktree() && self.icons.button(ui,Icon::FolderOpen,"",false)
                    .on_hover_text(format!("Open on disk in a separate scope · {}",root.display())).clicked() {
                    self.on_disk(ui.ctx());
                    return;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(6.);
                    if (self.busy && !self.review.disk_list()) || self.review.filtering {
                        ui.add_sized(vec2(34., 27.), Spinner::new().size(15.).color(ACCENT))
                            .on_hover_text(if self.review.filtering {
                                "Filtering files"
                            } else {
                                "Reading changes"
                            });
                    } else if self
                        .icons
                        .button(ui, Icon::RefreshCw, "", false)
                        .on_hover_text(hint(ui, "Refresh", keys::REFRESH))
                        .clicked()
                    {
                        self.refresh();
                    }
                    if self.review.filter.all {
                        if self.review.filter.active() && self.review.tree.total > 0 {
                            ui.label(label(self.review.tree.total.to_string(), DIM)).on_hover_text("Matching files");
                        }
                    } else if let Some(s) = &self.review.s {
                        let reviewed = self.review.reviewed.len();
                        let count = if reviewed > 0 {
                            format!("{reviewed}/{}", s.changes.len())
                        } else {
                            self.review.tree.total.to_string()
                        };
                        if ui.available_width() >= 8. * count.len() as f32 + 4. {
                            let text = format!("{reviewed} of {} files reviewed\n{} files listed\nClick to toggle unreviewed changes", s.changes.len(), self.review.tree.total);
                            if ui.add(Label::new(label(count, if reviewed != 0 { PLUS } else { DIM })).sense(Sense::click()))
                                .on_hover_text(text).on_hover_cursor(CursorIcon::PointingHand).clicked()
                            {
                                self.review.filter.all = false;
                                self.review.filter.unreviewed ^= true;
                                self.refilter();
                            }
                        }
                    }
                });
            },
        );
        if !self.review.filter.all
            && let Some(conflicts) = self
                .review
                .s
                .as_ref()
                .map(|s| s.conflicts)
                .filter(|n| *n > 0)
        {
            ui.horizontal(|ui| {
                ui.add_space(6.);
                let active = self.review.filter.kind == Some('U');
                let text = if conflicts == 1 {
                    "1 unresolved conflict".into()
                } else {
                    format!("{conflicts} unresolved conflicts")
                };
                if ui
                    .add(
                        Button::new((
                            self.icons.image(Icon::GitMergeConflict, MINUS),
                            label(text, MINUS),
                        ))
                        .selected(active)
                        .frame_when_inactive(false),
                    )
                    .on_hover_text("Toggle unresolved conflicts")
                    .clicked()
                {
                    let f = &mut self.review.filter;
                    f.clear();
                    f.all = false;
                    f.kind = (!active).then_some('U');
                    self.refilter();
                }
            });
        }
        self.filter_field(ui);
        ui.add_space(5.);
        enum Action {
            Toggle,
            OnlyFolder,
            SearchFolder,
            FolderScope,
            Review,
            History,
            Patch,
            Open(Mode),
            Reveal,
        }
        let mut selected = None;
        ui.spacing_mut().item_spacing.y = 0.;
        if self.review.rows.is_empty()
            && ((self.busy && self.review.s.is_none()) || self.review.filtering)
        {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.label(label(
                    if self.review.filtering {
                        "Filtering files…"
                    } else {
                        "Loading files…"
                    },
                    DIM,
                ));
            });
            return;
        }
        let all = self.review.filter.all;
        let local = !self.review.snapshot();
        let s = self.review.s.as_ref().filter(|_| !all);
        if !all && s.is_none() {
            return;
        }
        if let Some(warning) = &self.review.tree.warning {
            ui.add(Label::new(label(warning, MINUS)).truncate())
                .on_hover_text(warning);
        }
        if self.review.rows.is_empty() {
            ui.add_space(16.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.label(label(self.review.empty_list(), DIM));
            });
        }
        let salt = (
            "tree",
            self.review.location.root(),
            self.review.filter.all,
            self.review.filter.active(),
        );
        let mut area = ScrollArea::vertical().id_salt(salt);
        let reset = self.review.reset_scroll && !self.review.filtering;
        if reset {
            area = area.vertical_scroll_offset(0.);
            self.review.reset_scroll = false;
        }
        if let Some(i) = self.review.scroll_to.take() {
            let id = ui.make_persistent_id(IdSalt::new(salt));
            let offset =
                scroll_area::State::load(ui.ctx(), id).map_or(0., |s| s.clamped_offset().y);
            let y = i as f32 * ROW;
            let height = ui.available_height().max(ROW);
            if reset || y < offset || y + ROW > offset + height {
                area = area.vertical_scroll_offset((y - height * 0.4).max(0.));
            }
        }
        area.auto_shrink([false, false])
            .show_rows(ui, ROW, self.review.rows.len(), |ui, range| {
                for i in range {
                    let row = &self.review.rows[i];
                    let (r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                    let hover = ui.rect_contains_pointer(r);
                    // Register distinct hit regions even before hover so the
                    // first press goes to the right action on a fast pointer.
                    let id = ui.scope_id().with(("tree-row", &row.path, row.folder));
                    let (body, reveal) =
                        r.split_left_right_at_x(r.right() - if local { 30. } else { 0. });
                    let (body, open) = body.split_left_right_at_x(
                        body.right() - if row.folder || all { 0. } else { 26. },
                    );
                    let ch = s
                        .filter(|_| !row.folder)
                        .and_then(|s| s.changes.get(row.path.as_ref()));
                    let reviewed =
                        ch.is_some() && self.review.reviewed.contains_key(row.path.as_ref());
                    let (body, mark) = body
                        .split_left_right_at_x(body.right() - if ch.is_some() { 26. } else { 0. });
                    let mark = ch.map(|_| ui.interact(mark, id.with("review"), Sense::click()));
                    let res = ui.interact(body, id, Sense::click());
                    let reveal =
                        local.then(|| ui.interact(reveal, id.with("reveal"), Sense::click()));
                    let open = (!row.folder && !all)
                        .then(|| ui.interact(open, id.with("current"), Sense::click()));
                    let active = !row.folder
                        && self.review.current.as_ref().is_some_and(|h| {
                            h.path == *row.path
                                && (h.disk == self.review.disk_list()
                                    || (all
                                        && self
                                            .review
                                            .s
                                            .as_ref()
                                            .is_some_and(|s| s.right.is_none())))
                        });
                    let paint = ui.painter();
                    let ink = self.foil.row(paint, Surface::File, r, active, hover);
                    let muted = row.ignored && !active && !hover;
                    if self.tree_cursor == Some(i) {
                        paint.rect_stroke(
                            r.shrink(1.),
                            4.,
                            Stroke::new(1., ACCENT),
                            StrokeKind::Inside,
                        );
                    }
                    let at = |x| pos2(r.left() + x, r.center().y);
                    let x = 14. + 14. * row.indent.min(10) as f32;

                    if active && self.loading {
                        Spinner::new()
                            .color(ink.accent)
                            .paint_at(ui, Rect::from_center_size(at(x + 4.), Vec2::splat(15.)));
                    } else if !row.folder {
                        let mut icon = paint.clone();
                        if muted {
                            icon.set_opacity(0.55);
                        }
                        self.icons.file(&icon, &row.path, at(x + 4.), ink.dim);
                    }
                    let mut end = r.right() - 12.;
                    if row.folder {
                        self.icons.paint(
                            paint,
                            if row.open {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            at(x + 4.),
                            15.,
                            if muted { GUTTER } else { ink.dim },
                        );
                    }
                    if hover {
                        if let Some(reveal) = reveal
                            && self.icons.row_action(
                                ui,
                                reveal,
                                Icon::FolderOpen,
                                "Reveal in file explorer",
                            )
                        {
                            selected = Some((row.path.to_string(), Action::Reveal));
                        }
                        if let Some(open) = open {
                            let (icon, title, mode) = if ch.is_some_and(|c| c.kind == 'D') {
                                (Icon::FileClock, "Open in Previous", Mode::Previous)
                            } else {
                                (Icon::FileText, "Open in Current", Mode::Current)
                            };
                            if self.icons.row_action(ui, open, icon, title) {
                                selected = Some((row.path.to_string(), Action::Open(mode)));
                            }
                        }
                        if let Some(mark) = mark {
                            let (icon, title) = if reviewed {
                                (Icon::CircleCheck, "Mark unreviewed")
                            } else {
                                (Icon::Check, "Mark reviewed")
                            };
                            if self.icons.row_action(ui, mark, icon, title) {
                                selected = Some((row.path.to_string(), Action::Review));
                            }
                        }
                        end = body.right() - 4.;
                    } else if row.folder && (!all || self.review.filter.active()) && row.count > 0 {
                        let count = row.count.to_string();
                        end = paint
                            .text(
                                pos2(end, r.center().y),
                                Align2::RIGHT_CENTER,
                                count,
                                FontId::monospace(11.5),
                                if all { ink.dim } else { ink.accent },
                            )
                            .left()
                            - 8.;
                    } else if let Some(ch) = ch {
                        let (icon, color) = match ch.status() {
                            'U' => (Icon::GitMergeConflict, ink.minus),
                            _ if reviewed => (Icon::CircleCheck, ink.plus),
                            'D' => (Icon::Minus, ink.minus),
                            'A' => (Icon::Plus, ink.plus),
                            'R' => (Icon::ArrowRightLeft, ink.accent),
                            _ => (Icon::Pencil, ink.accent),
                        };
                        self.icons
                            .paint(paint, icon, pos2(end - 6., r.center().y), 16., color);
                        end -= 22.;
                        if let Some(c) = self.review.stats.get(row.path.as_ref()) {
                            for (n, sign, col) in
                                [(c.minus, "−", ink.minus), (c.plus, "+", ink.plus)]
                            {
                                if n > 0 {
                                    end = paint
                                        .text(
                                            pos2(end, r.center().y),
                                            Align2::RIGHT_CENTER,
                                            format!("{sign}{n}"),
                                            FontId::monospace(11.5),
                                            col,
                                        )
                                        .left()
                                        - 6.;
                                }
                            }
                        } else if ch.deferred {
                            self.icons.paint(
                                paint,
                                Icon::Ellipsis,
                                pos2(end - 8., r.center().y),
                                14.,
                                ink.dim,
                            );
                            end -= 22.;
                        }
                    }
                    if !all
                        && !hover
                        && !row.folder
                        && self.review.moves.contains_key(row.path.as_ref())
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
                    let color = if muted {
                        GUTTER
                    } else if all || active || row.folder || !reviewed {
                        ink.fg
                    } else {
                        ink.dim
                    };
                    let mut clip = r;
                    clip.max.x = end;
                    let text = paint.with_clip_rect(clip);
                    let (dir, name) = if row.folder {
                        None
                    } else {
                        row.name().rsplit_once('/')
                    }
                    .unwrap_or(("", row.name()));
                    let label = text.text(
                        at(x + 18.),
                        Align2::LEFT_CENTER,
                        name,
                        FontId::proportional(13.5),
                        color,
                    );
                    if !dir.is_empty() && label.right() + 12. < end {
                        text.text(
                            at(label.right() + 8.),
                            Align2::LEFT_CENTER,
                            dir,
                            FontId::proportional(12.),
                            ink.dim,
                        );
                    }
                    if res.clicked() {
                        selected = Some((
                            row.path.to_string(),
                            if row.folder {
                                Action::Toggle
                            } else {
                                Action::Open(self.list_mode())
                            },
                        ));
                    }
                    if res.secondary_clicked() || res.context_menu_opened() {
                        res.context_menu(|ui| {
                            ui.set_min_width(180.);
                            let mut action = |ui: &mut Ui, title: &str, a: Action| {
                                if ui.button(title).clicked() {
                                    selected = Some((row.path.to_string(), a));
                                    ui.close();
                                }
                            };
                            if row.folder {
                                if local {
                                    action(ui, "Open folder as scope", Action::FolderScope);
                                }
                                action(ui, "Search in folder", Action::SearchFolder);
                                action(ui, "Filter to folder", Action::OnlyFolder);
                            } else if !all {
                                if let Some(ch) = ch {
                                    action(
                                        ui,
                                        if reviewed {
                                            "Mark unreviewed"
                                        } else {
                                            "Mark reviewed"
                                        },
                                        Action::Review,
                                    );
                                    ui.separator();
                                    if Mode::only(ch.kind).is_none() {
                                        action(ui, "Open in Compare", Action::Open(Mode::Compare));
                                    }
                                }
                                if ch.is_none_or(|c| c.kind != 'D') {
                                    action(ui, "Open in Current", Action::Open(Mode::Current));
                                }
                                if ch.is_none_or(|c| c.kind != 'A') {
                                    action(ui, "Open in Previous", Action::Open(Mode::Previous));
                                }
                                action(ui, "File history", Action::History);
                            }
                            if local {
                                action(ui, "Reveal in file explorer", Action::Reveal);
                            }
                            ui.separator();
                            if !all && !row.folder && ch.is_some_and(|c| c.has_patch(false)) {
                                action(ui, "Copy file patch", Action::Patch);
                            }
                            for (name, value) in
                                [
                                    ("Copy relative path", Some(row.path.to_string())),
                                    (
                                        "Copy absolute path",
                                        self.review.location.root().filter(|_| local).map(|p| {
                                            p.join(row.path.as_ref()).display().to_string()
                                        }),
                                    ),
                                    ("Copy previous path", ch.and_then(|c| c.old.clone())),
                                ]
                            {
                                if let Some(text) = value
                                    && ui.button(name).clicked()
                                {
                                    ui.ctx().copy_text(text);
                                    ui.close();
                                }
                            }
                        });
                    }
                    if !res.hovered() {
                        continue;
                    }
                    if row.folder && !all {
                        res.on_hover_ui(|ui| {
                            ui.label(row.path.as_ref());
                            let (known, counts) =
                                self.review.tree.counts(&row.path, &self.review.stats);
                            ui.label(line_summary(row.count, known, counts));
                        });
                        continue;
                    }
                    res.on_hover_text(if let Some(c) = ch {
                        let state = match c.status() {
                            'A' => "Added",
                            'D' => "Deleted",
                            'R' => "Renamed",
                            'M' => "Modified",
                            'T' => "Type changed",
                            'U' => "Unresolved conflict",
                            _ => "Changed",
                        };
                        let mut tip = format!("{state}   {}", row.path);
                        if let Some(old) = &c.old {
                            tip.push_str(&format!("\nFrom   {old}"));
                        }
                        if let Some(info) = viewer::git_info(c) {
                            tip.push_str(&format!("\n{info}"));
                        }
                        if let Some(links) = self.review.moves.get(row.path.as_ref()) {
                            for link in links.iter().take(6) {
                                tip.push('\n');
                                tip.push_str(&link.label());
                            }
                            if links.len() > 6 {
                                tip.push_str(&format!("\n+ {} more", links.len() - 6));
                            }
                        }
                        tip
                    } else if row.ignored {
                        format!("{}\nIgnored by Git", row.path)
                    } else {
                        row.path.to_string()
                    });
                }
            });
        if let Some((p, action)) = selected {
            match action {
                Action::History => self.file_history(p, false),
                Action::Patch => self.copy_patch(ui.ctx(), p, None),
                Action::Open(mode) => self.open(self.review.tree_hit(&p), mode),
                Action::Reveal | Action::FolderScope => {
                    let Some(root) = self.review.location.root() else {
                        return;
                    };
                    let relative = crate::files::relative(&p, self.review.disk_list());
                    if matches!(action, Action::Reveal) {
                        self.jobs.reveal(root.into(), relative.into_owned());
                    } else {
                        self.select_scope(
                            ui.ctx(),
                            scopes::Scope::new(Location::local(root.join(relative), None)),
                        );
                    }
                }
                Action::SearchFolder => self.search_folder(p),
                Action::OnlyFolder => {
                    self.review.filter.query = format!("./{p}/");
                    self.refilter();
                }
                Action::Toggle => self.fold(Some(p), false),
                Action::Review => self.mark(&p, false),
            }
        }
    }
}
