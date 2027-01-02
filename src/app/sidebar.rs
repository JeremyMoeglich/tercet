use super::*;
use crate::{git::Counts, repeats::Group};
use tree::Order;

pub(super) const ROW: f32 = 27.;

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
    Levels,
    SearchFolder,
    OpenFolder,
    Mark(bool),
    History,
    Patch,
    Open(Mode),
    FileOnDisk(Desktop),
}

// Hide both counts together before they squeeze out the file name.
pub(super) fn line_counts(p: &Painter, mut at: Pos2, limit: f32, n: Counts, ink: &RowInk) -> f32 {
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
    pub(super) fn empty_list(&self) -> (String, Option<(String, commands::Action)>) {
        use commands::Action::*;
        let hidden = &self.list.tree().hidden;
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
        let title = if self.list.tree().warning.is_some() {
            "Some files could not be listed"
        } else if self.list.filter().active() {
            "No matching files"
        } else if self.disk_list() {
            "This folder is empty"
        } else if self.list.all() {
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
}

impl App {
    pub(super) fn follow_row(&mut self, path: &str) {
        let root = self.session.location.root();
        let target = root.map(|root| root.join(crate::files::relative(path)));
        match target.and_then(|path| crate::open::canonical(&path).ok()) {
            Some(folder) => self.open_target(crate::links::Target::Folder(folder)),
            None => self.message(format!("{path} leads nowhere")),
        }
    }

    fn filter_menu(&mut self, ui: &mut Ui) {
        if !self.session.list.all()
            && let Some(s) = &self.session.s
        {
            let mut f = self.session.list.filter().clone();
            let mut changed = false;
            let mut order = self.preferences.order;
            if s.statuses.len() > 1 || f.kind.is_some() {
                let kinds = s.statuses.iter().map(|(&kind, &count)| (Some(kind), count));
                for (kind, count) in std::iter::once((None, s.total())).chain(kinds) {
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
                        "Sort by what is left in red and green, code before tests before data",
                    );
                }
            }
            if order != self.preferences.order {
                self.sort(order);
            } else if changed {
                self.refilter(|old| *old = f);
            }
            ui.separator();
        }
        if self.session.list.tree().has_folders() {
            for (open, name) in [(false, "Collapse all"), (true, "Expand all")] {
                if ui.button(name).clicked() {
                    self.refold(|f| f.set_all(open));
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
        if !self.session.list.tree().files.is_empty()
            && ui
                .button(
                    if self.session.lists_on_demand() && !self.session.list.filter().active() {
                        "Copy visible file paths"
                    } else {
                        "Copy listed paths"
                    },
                )
                .clicked()
        {
            let mut list = String::new();
            for p in &self.session.list.tree().files {
                if !list.is_empty() {
                    list.push('\n');
                }
                list.push_str(&crate::files::clipboard(p, None));
            }
            ui.ctx().copy_text(list);
            ui.close();
        }
    }

    fn filter_field(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add_space(7.);
            let border = if self.session.list.filter().active() {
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
        let actions =
            (!r.list.all() && r.s.is_some()) || r.current.is_some() || !r.list.rows().is_empty();
        let menu = ui
            .add_enabled_ui(actions, |ui| {
                self.icons
                    .button(
                        ui,
                        Icon::ListFilter,
                        "",
                        r.list.filter().restricts_changes(),
                    )
                    .on_hover_text(if r.list.all() {
                        "Organize files"
                    } else {
                        "Filter changes and organize the tree"
                    })
            })
            .inner;
        if actions {
            menu_at(&menu, 204., |ui| self.filter_menu(ui));
        }
        let f = self.session.list.filter();
        let mut query = f.query.clone();
        let restricted = f.restricts_changes();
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
            self.session.list.cursor.capture(ui);
        }
        let edit = query_field(&mut query)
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
        let text = !query.is_empty();
        let clear = (text || restricted)
            && ui
                .add(Button::image(self.icons.image(Icon::X, DIM)).frame(false))
                .on_hover_text(if text {
                    "Clear path filter"
                } else {
                    "Clear change filters"
                })
                .clicked();
        if clear {
            self.refilter(|f| if text { f.query.clear() } else { f.clear() });
        } else if response.changed() {
            self.refilter(|f| f.query = query);
        }
        self.tree_input(&response);
    }

    /// Returns where its list ends.
    pub(super) fn sidebar(&mut self, ui: &mut Ui) -> f32 {
        ui.style_mut().interaction.selectable_labels = false;
        if self.focus_filter
            || (ui.rect_contains_pointer(ui.max_rect()) && ui.input(|i| i.pointer.any_pressed()))
        {
            self.session.leave_text();
        }
        // What stands in it changes while files load. The list stays in place.
        let tabs = self.session.has_comparison();
        let size = vec2(ui.available_width(), if tabs { 43. } else { 48. });
        let (_, rect) = ui.allocate_space(size);
        let header = UiBuilder::new()
            .max_rect(rect.with_max_y(rect.top() + 43.))
            .layout(Layout::left_to_right(Align::Center));
        self.tree_header(&mut ui.new_child(header));
        if tabs {
            self.filter_field(ui);
        }
        self.list_notes(ui);
        let end = ui.available_rect_before_wrap().bottom();
        self.file_list(ui);
        end
    }

    fn tree_header(&mut self, ui: &mut Ui) {
        let snapshot = self.session.snapshot();
        let full = if snapshot { "Snapshot" } else { "All files" };
        let tabs = self.session.has_comparison();
        if tabs {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.add_space(7.);
            for (all, name) in [(false, "Changes"), (true, full)] {
                let tab = self.foil.tab(ui, name, self.session.list.all() == all);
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
                        if self.session.partial {
                            ui.label(
                                "There are too many changed lines to mark all that only moved.",
                            );
                        }
                    });
                }
                if tab.clicked() && all != self.session.list.all() {
                    self.show_all(all);
                }
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.spacing_mut().button_padding.x = 6.;
            ui.add_space(7.);
            let searching = self.session.list.searching().is_some();
            if (self.busy && !self.session.disk_list())
                || self.session.list.filtering()
                || searching
            {
                let task = if self.session.list.applying_filter() || searching {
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

            if !tabs {
                let size = vec2(ui.available_width(), 33.);
                ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
                    ui.reset_style();
                    self.filter_field(ui)
                });
                return;
            }
            let r = &self.session;
            let listed = r.list.tree().files.len();
            let count = |variants: Vec<String>| {
                (variants.into_iter()).find(|text| measure(ui, text) <= ui.available_width())
            };
            if !r.list.all()
                && let Some(s) = &r.s
                && (!r.marks.active.is_empty() || r.list.filter().unreviewed)
            {
                let reviewed = r.marks.active.len();
                let total = s.total();
                let Some(text) = count(vec![
                    format!("{reviewed} of {total} reviewed"),
                    format!("{reviewed}/{total}"),
                    format!("{}%", reviewed * 100 / total.max(1)),
                ]) else {
                    return;
                };
                let tip = format!(
                    "{reviewed} of {total} files reviewed\n{listed} files listed\n\
                     Click to toggle unreviewed changes"
                );
                if link(ui, label(text, PLUS)).on_hover_text(tip).clicked() {
                    self.refilter(|f| f.unreviewed ^= true);
                }
            } else if listed > 0 && (!r.list.all() || r.list.filter().active()) {
                let arriving = (r.s.as_ref())
                    .filter(|s| s.coming > 0 && !r.list.all() && !r.list.filter().active());
                let long = if let Some(s) = arriving {
                    format!("{listed} of {} files", s.total())
                } else if listed == 1 {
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
        // Most searches are through before anybody could read this.
        const SLOW: Duration = Duration::from_millis(300);
        if let Some(since) = self.session.list.searching() {
            if let Some(wait) = SLOW.checked_sub(since.elapsed()) {
                ui.ctx().request_repaint_after(wait);
            } else {
                let row = Panel::bottom("searching")
                    .exact_size(34.)
                    .frame(Frame::new());
                row.show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.add_space(14.);
                        spinner(ui, 15.);
                        ui.label(label("Searching the folders further down…", DIM));
                    });
                });
            }
        }
        if !self.session.list.all()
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
        if !self.session.list.all()
            && let Some(conflicts) = self
                .session
                .s
                .as_ref()
                .and_then(|s| s.statuses.get(&'U').copied())
        {
            let active = self.session.list.filter().kind == Some('U');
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
                self.refilter(|f| {
                    f.clear();
                    f.kind = (!active).then_some('U');
                });
            }
        }
    }

    fn file_list(&mut self, ui: &mut Ui) {
        ui.add_space(5.);
        ui.spacing_mut().item_spacing.y = 0.;
        if self.session.list.rows().is_empty()
            && ((self.busy && self.session.s.is_none())
                || self.session.list.filtering()
                || self.session.list.searching().is_some())
        {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.label(label(
                    if self.session.list.applying_filter() {
                        "Filtering files…"
                    } else {
                        "Loading files…"
                    },
                    DIM,
                ));
            });
            return;
        }
        let all = self.session.list.all();
        if !all && self.session.s.is_none() {
            return;
        }
        if self.session.list.rows().is_empty() && self.session.current.is_some() {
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
            self.session.list.all(),
            self.session.list.filter().active(),
        );
        let mut area = ScrollArea::vertical().id_salt(salt);
        let top = scroll_top(ui, salt);
        // A note can lie over the end of it.
        let height = ui.available_height() - status::NOTE;
        let still = ui.rect_contains_pointer(ui.available_rect_before_wrap());
        let offset = self.session.list.scroll(top, height, still);
        if offset != top {
            area = area.vertical_scroll_offset(offset);
        }
        let mut selected = None;
        area.auto_shrink([false, false]).show_rows(
            ui,
            ROW,
            self.session.list.rows().len() + (status::NOTE / ROW).ceil() as usize,
            |ui, range| {
                self.session.list.top_row = range.start;
                for i in range.start..range.end.min(self.session.list.rows().len()) {
                    if let Some(action) = self.tree_row(ui, i) {
                        selected = Some((i, action));
                    }
                }
            },
        );
        if let Some((i, action)) = selected {
            let row = &self.session.list.rows()[i];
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
                Action::Levels => {
                    if let Some(root) = self.session.folder(&p, false) {
                        self.levels.open(root.join(crate::files::relative(&p)));
                    }
                }
                Action::Toggle => self.refold(|f| f.toggle(p)),
                Action::Follow => self.follow_row(&p),
                Action::Mark(on) => {
                    let files = self.session.list.tree().files[row.files.clone()].to_vec();
                    self.mark(&files, on);
                }
            }
        }
    }

    fn tree_row(&self, ui: &mut Ui, i: usize) -> Option<Action> {
        let row = &self.session.list.rows()[i];
        let all = self.session.list.all();
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let hover = self.hover_rows && ui.rect_contains_pointer(r) && !status::pointed_at(ui.ctx());
        let id = ui.scope_id().with(("tree-row", &row.path, row.folder));
        let ch = self
            .session
            .s
            .as_ref()
            .filter(|_| !all && !row.folder)
            .and_then(|s| s.changes.get(row.path.as_ref()));
        let files = &self.session.list.tree().files[row.files.clone()];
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
        if self.session.list.cursor.row == Some(i) {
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
            if (!all || self.session.list.filter().active()) && !files.is_empty() {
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
            // A shortened name can still be told apart. Nobody sees that counts
            // are missing.
            let limit = at(x + 18.).x + measure(ui, name).min(80.) + 6.;
            let mut unread = false;
            if let Some(counts) = self.session.stats.get(row.path.as_ref()) {
                let left = line_counts(paint, pos2(end, r.center().y), limit, *counts, &ink);
                counted = left < end;
                unread = !counted && *counts != Counts::default();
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
            // On its own, the icon says that code only moved.
            if end > limit + 20.
                && !unread
                && self
                    .session
                    .overlaps
                    .get(row.path.as_ref())
                    .is_some_and(|o| crate::moves::listed(&o.links).next().is_some())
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
        let away = self.location.host().is_some();
        let local = !self.snapshot() && !away;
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
            let shown = away && !self.snapshot();
            if shown || root.is_some_and(|root| root.join(relative).is_dir()) {
                action(ui, "Open this folder separately", Action::OpenFolder);
            }
            // Neither goes through links.
            if row.link.is_none() {
                action(ui, "Search in folder", Action::SearchFolder);
                action(ui, "Filter to folder", Action::OnlyFolder);
                if !self.snapshot() {
                    action(ui, "What its code may do…", Action::Levels);
                }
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
        if row.folder && !self.list.all() {
            let (known, counts) = self.list.tree().counts(row, &self.stats);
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
        if let Some(overlap) = self.overlaps.get(row.path.as_ref()) {
            let mut links = crate::moves::listed(&overlap.links);
            info.extend((links.by_ref().take(6)).map(crate::moves::Link::label));
            let more = links.count();
            if more > 0 {
                info.push(format!("+ {more} more"));
            }
        }
        info
    }
}
