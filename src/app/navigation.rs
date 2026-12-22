//! The project, checkout and comparison are independent choices. Only a
//! checkout can change files, and it always has its own confirmation.
use super::*;

// Leave both revision names visible, letting a short name donate its space.
pub(super) fn fit_pair(ui: &Ui, left: &str, join: &str, right: &str, width: f32) -> String {
    let room = width - measure(ui, join);
    let r = measure(ui, right).min((room - measure(ui, left)).max(room * 0.62));
    format!("{}{}{}", fit(ui, left, room - r), join, fit(ui, right, r))
}

impl App {
    fn location_bar(&mut self, ui: &mut Ui, compact: bool) -> Response {
        let location = &self.review.location;
        let hosted = location.remote().is_some();
        let branch = if hosted {
            if self.review.tracking.matches == Some(true) {
                "Checked out"
            } else {
                "Worktrees"
            }
        } else if location.repository() {
            "Worktrees"
        } else {
            self.review
                .s
                .as_ref()
                .map_or("Worktrees", |s| s.branch.as_str())
        };
        // A short project, branch or comparison leaves room for the others.
        // Each dropdown also needs space for its icon, chevron and padding.
        const DROPDOWN: f32 = 70.;
        let room = ui.available_width();
        let name = location
            .comparison()
            .map(|cmp| cmp.label())
            .unwrap_or_default();
        let comparison = if hosted { room } else { measure(ui, &name) };
        let width = if self.inspection.is_some() {
            room * 0.25
        } else if location.folder() {
            room * 0.72
        } else if location.comparison().is_none() {
            room * 0.36
        } else {
            let labels = room - 3. * DROPDOWN;
            (labels * 0.26).max(labels - measure(ui, branch) - comparison)
        };
        let repo = fit(ui, &location.name(), width);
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
                self.dialog == Some(Dialog::Scopes),
            )
            .on_hover_ui(|ui| {
                ui.label(location.address().as_ref());
                ui.label(hint(ui, "Open folder, review or saved scope", keys::SCOPES));
            });
        self.scope_button = project.rect;
        if self.inspection.is_some() {
            self.inspection_controls(ui, compact);
            return project;
        }
        let Some(cmp) = location.comparison() else {
            if hosted {
                self.server_toolbar(ui, compact);
            } else if let Some(root) = location.root()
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
        let labels = ui.available_width() - 2. * DROPDOWN;
        let branch_width = (labels * 0.44).max(labels - comparison);
        let worktrees = self
            .icons
            .dropdown(
                ui,
                Icon::GitBranch,
                &fit(ui, branch, branch_width),
                self.dialog == Some(Dialog::Trees),
            )
            .on_hover_ui(|ui| {
                if hosted {
                    ui.label("Reviewing committed files");
                    ui.label(label(location.address(), DIM));
                } else if cmp.shared() {
                    ui.label(label(
                        format!("Local history in {}", location.address()),
                        DIM,
                    ));
                } else {
                    ui.label(branch);
                }
                ui.label(hint(ui, "Worktrees and local branches", keys::WORKTREES));
            })
            .clicked();
        if hosted {
            if worktrees {
                self.dialog(Dialog::Trees);
            }
            self.server_toolbar(ui, compact);
            return project;
        }
        let space = ui.available_width() - DROPDOWN;
        let title = if comparison <= space || cmp.snapshot_only() || cmp.base == crate::git::PARENT
        {
            fit(ui, &name, space)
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
                } else {
                    Icon::GitCompare
                },
                &title,
                popup,
            )
            .on_hover_ui(|ui| {
                ui.label(&name);
                self.review.endpoints(ui, Mode::Compare);
                ui.label(hint(ui, "Change start", keys::BASE));
                ui.label(hint(ui, "Change end", keys::TARGET));
            });
        if worktrees {
            self.dialog(Dialog::Trees);
        }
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
        if let Some(id) = self.review.single_commit() {
            if ui
                .add(
                    Button::new("Commit details…")
                        .right_text(label(crate::git::ref_label(id), DIM)),
                )
                .clicked()
            {
                picked = Some(CommitDetails);
            }
            if self.inspection.is_some() {
                if ui.button("Keep commit as pinned scope").clicked() {
                    picked = Some(PinScope);
                }
                if location.root().is_some()
                    && ui
                        .add(
                            Button::new("Worktrees and local branches…")
                                .shortcut_text(ui.ctx().format_shortcut(&keys::WORKTREES)),
                        )
                        .clicked()
                {
                    picked = Some(Open(Dialog::Trees));
                }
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
        } else if self.inspection.is_none()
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
                "All files at a revision",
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
