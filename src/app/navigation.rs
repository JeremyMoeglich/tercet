//! The first menu chooses where to read, the second what to compare.
//! Changes on disk always have their own checkout confirmation.
use super::*;

// Keep both names visible. Give a short name's spare space to the other.
fn pair(ui: &Ui, left: &str, right: &str, room: f32) -> (String, String) {
    let r = measure(ui, right).min((room - measure(ui, left)).max(room * 0.62));
    (fit(ui, left, room - r), fit(ui, right, r))
}

pub(super) fn fit_pair(ui: &Ui, left: &str, join: &str, right: &str, width: f32) -> String {
    let (a, b) = pair(ui, left, right, width - measure(ui, join));
    format!("{a}{join}{b}")
}

impl App {
    fn location_bar(&mut self, ui: &mut Ui, compact: bool) -> Response {
        let location = &self.review.location;
        let hosted = location.remote().is_some();
        let cmp = location.comparison();
        let comparison = cmp
            .filter(|_| !hosted)
            .map(Compare::label)
            .unwrap_or_default();
        let name = location.name();
        let comparison_width = measure(ui, &comparison);
        let room = ui.available_width();
        const DROPDOWN: f32 = 70.;
        let mut branch = None;
        let repo = if self.review.inspection.is_some() {
            fit(ui, &name, room * 0.25)
        } else if location.folder() {
            fit(ui, &name, room * 0.72)
        } else if hosted {
            let state = if location.preview() {
                "Preview"
            } else if self.review.tracking.matches == Some(true) {
                "Checked out"
            } else {
                "Saved revision"
            };
            fit_pair(ui, &name, "   ·   ", state, (room - 2. * DROPDOWN) * 0.43)
        } else {
            // A short comparison leaves more space for the project and branch.
            let labels = room - 2. * DROPDOWN;
            let width = (labels * 0.54).max(labels - comparison_width);
            match &self.review.s {
                Some(s) if !s.branch.is_empty() => {
                    let (name, label) = pair(ui, &name, &s.branch, width - 28.);
                    branch = Some(label);
                    name
                }
                _ => fit(ui, &name, width),
            }
        };
        let project = self
            .icons
            .dropdown(
                ui,
                if self.scopes.pinned(&self.review) {
                    Icon::Pin
                } else {
                    Icon::FolderOpen
                },
                &repo,
                branch.as_deref(),
                matches!(self.dialog, Some(Dialog::Scopes | Dialog::Trees)),
            )
            .on_hover_ui(|ui| {
                ui.label(location.address().as_ref());
                if branch.is_some()
                    && let Some(s) = &self.review.s
                {
                    ui.label(&s.branch);
                }

                ui.label(hint(ui, "Open project or saved view", keys::SCOPES));
                if cmp.is_some() {
                    ui.label(hint(ui, "Worktrees and local branches", keys::WORKTREES));
                }
            });
        self.scope_button = project.rect;
        if self.review.inspection.is_some() {
            self.inspection_controls(ui, compact);
            return project;
        }
        if hosted {
            self.server_toolbar(ui);
            return project;
        }
        let Some(cmp) = cmp else {
            if let Some(root) = location.root()
                && let Some(parent) = root.parent()
            {
                ui.label(label(
                    fit(ui, &parent.to_string_lossy(), ui.available_width() - 12.),
                    DIM,
                ))
                .on_hover_text(root.display().to_string());
            }
            return project;
        };
        let space = ui.available_width() - DROPDOWN;
        let title =
            if comparison_width <= space || cmp.snapshot_only() || cmp.base == crate::git::PARENT {
                fit(ui, &comparison, space)
            } else if cmp.live() && crate::git::branch_ref(&cmp.base) {
                fit_pair(ui, "Since", " ", crate::git::ref_label(&cmp.base), space)
            } else {
                fit_pair(
                    ui,
                    crate::git::ref_label(&cmp.base),
                    " → ",
                    crate::git::ref_label(&cmp.target),
                    space,
                )
            };
        let popup = matches!(self.dialog, Some(Dialog::Revisions(_)));
        let chooser = self
            .icons
            .dropdown(
                ui,
                if cmp.snapshot_only() {
                    Icon::ListTree
                } else if cmp.base == crate::git::PARENT {
                    Icon::GitCommitHorizontal
                } else {
                    Icon::GitCompare
                },
                &title,
                None,
                popup,
            )
            .on_hover_ui(|ui| {
                ui.label(&comparison);
                self.review.endpoints(ui, Mode::Compare);
                ui.label(hint(ui, "Change start", keys::BASE));
                ui.label(hint(ui, "Change end", keys::TARGET));
            });
        self.comparison_popup(ui, &chooser);
        project
    }

    pub(super) fn comparison_popup(&mut self, ui: &Ui, chooser: &Response) {
        self.revision_button = chooser.rect;
        if let Some(action) = Popup::menu(chooser)
            .show(|ui| self.comparison_menu(ui))
            .and_then(|r| r.inner)
        {
            self.run(ui.ctx(), action);
        } else if chooser.clicked() && matches!(self.dialog, Some(Dialog::Revisions(_))) {
            self.close();
        }
    }

    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let compact = ui.available_width() < 1150.;
            if self
                .icons
                .button(ui, Icon::PanelLeft, "", self.sidebar_hidden)
                .on_hover_text(hint(ui, "Toggle sidebar", keys::SIDEBAR))
                .clicked()
            {
                self.sidebar_hidden ^= true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (icon, title, key, d) in [
                    (
                        Icon::Keyboard,
                        "Commands and shortcuts",
                        keys::COMMANDS,
                        Dialog::Commands,
                    ),
                    (
                        Icon::Search,
                        "Search in files",
                        keys::SEARCH,
                        Dialog::Content,
                    ),
                    (Icon::FileSearch, "Go to file", keys::FILES, Dialog::Paths),
                ] {
                    let text = if compact || d == Dialog::Commands {
                        ""
                    } else {
                        title
                    };
                    if self
                        .icons
                        .button(ui, icon, text, self.dialog == Some(d))
                        .on_hover_text(hint(ui, title, key))
                        .clicked()
                    {
                        self.dialog(d);
                    }
                }
                self.history_button(ui, true);
                self.history_button(ui, false);
                let project = ui
                    .with_layout(Layout::left_to_right(Align::Center), |ui| {
                        self.location_bar(ui, compact)
                    })
                    .inner;
                if project.clicked() {
                    if self.dialog == Some(Dialog::Scopes) {
                        self.close();
                    } else {
                        self.dialog(Dialog::Scopes);
                    }
                }
            });
        });
    }

    fn comparison_menu(&self, ui: &mut Ui) -> Option<commands::Action> {
        use commands::Action::*;
        ui.spacing_mut().interact_size.y = 28.;
        ui.spacing_mut().button_padding = vec2(9., 4.);
        ui.set_min_width(347.);
        let mut picked = None;
        let location = &self.review.location;
        if let Some(id) = self.review.toolbar_commit() {
            if ui
                .add(
                    Button::new(if self.review.single_commit().is_some() {
                        "Commit details…"
                    } else {
                        "Head commit…"
                    })
                    .right_text(label(crate::git::ref_label(id), DIM)),
                )
                .clicked()
            {
                picked = Some(CommitDetails);
            }
            if self.review.inspection.is_some()
                && ui.button("Keep commit as pinned scope").clicked()
            {
                picked = Some(PinScope);
            }
            ui.separator();
        }
        if let Some(remote) = location.remote() {
            let title = format!("{} & branches…", remote.project.provider.review_name());
            if ui
                .add(Button::new(title).shortcut_text(ui.ctx().format_shortcut(&keys::SERVER)))
                .clicked()
            {
                picked = Some(Open(Dialog::Server));
            }
            if ui.button("Copy server link").clicked() {
                ui.ctx().copy_text(remote.url());
            }
            if location.comparison().is_some() {
                ui.separator();
            }
        } else if self.review.inspection.is_none()
            && let Some(remote) = self.previous_checkout()
        {
            let title = format!("Back to {} · {}", remote.project.name(), remote.label());
            if ui
                .add(
                    Button::new(fit(ui, &title, 246.))
                        .shortcut_text(ui.ctx().format_shortcut(&keys::PREVIOUS_SCOPE)),
                )
                .clicked()
            {
                picked = Some(PreviousScope);
            }
            ui.separator();
        }
        if let Some(cmp) = location.comparison() {
            picked = self.local_options(ui, cmp).or(picked);
        }
        if self.review.s.is_some() {
            ui.separator();
            if ui
                .add(
                    Button::new(self.review.commit_list().0)
                        .shortcut_text(ui.ctx().format_shortcut(&keys::COMMITS)),
                )
                .clicked()
            {
                picked = Some(Commits);
            }
        }
        picked
    }

    fn local_options(&self, ui: &mut Ui, cmp: &Compare) -> Option<commands::Action> {
        use commands::Action::*;
        let mut picked = None;
        let mut local = false;
        if let Some(base) = self.review.default_branch {
            local = cmp.live() && cmp.base == base;
            let info = format!("Since {} · includes edits", crate::git::ref_label(base));
            if ui
                .add(
                    Button::new("Branch changes")
                        .right_text(label(info, DIM))
                        .selected(local),
                )
                .on_hover_text("Commits since the branch point plus staged and unstaged changes")
                .clicked()
            {
                picked = Some(BranchChanges);
            }
        }
        for layer in [Local::All, Local::Staged, Local::Unstaged] {
            let view = layer.comparison();
            let title = view.label();
            let detail = format!(
                "{}  →  {}",
                crate::git::ref_label(&view.base),
                crate::git::ref_label(&view.target)
            );
            let selected = &view == cmp;
            local |= selected;
            if ui
                .add(
                    Button::new(title)
                        .right_text(label(detail, DIM))
                        .selected(selected && self.review.location.remote().is_none()),
                )
                .clicked()
            {
                picked = Some(Working(layer));
            }
        }
        ui.separator();
        let single = cmp.base == crate::git::PARENT;
        let snapshot = cmp.snapshot_only();
        for (mode, title, detail, selected) in [
            (
                Pick::Commit,
                "One commit…",
                "Against its first parent",
                single,
            ),
            (
                Pick::Range,
                "Compare revisions…",
                "Choose start and end",
                !local && !single && !snapshot,
            ),
            (
                Pick::Snapshot,
                "Browse a snapshot…",
                "Files at a revision",
                snapshot,
            ),
        ] {
            if ui
                .add(
                    Button::new(title)
                        .right_text(label(detail, DIM))
                        .selected(selected && self.review.location.remote().is_none()),
                )
                .clicked()
            {
                picked = Some(Open(Dialog::Revisions(mode)));
            }
        }
        picked
    }
}
