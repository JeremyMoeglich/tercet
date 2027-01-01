//! Choose a project, its worktree and the comparison to read.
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

impl Session {
    pub(super) fn viewed_branch(&self) -> Option<&str> {
        let view = self.location.comparison().filter(|c| c.automatic())?;
        view.target.strip_prefix("refs/heads/")
    }

    /// Whether this shows what is on disk, or staged for the next commit of
    /// the branch there.
    fn shows_disk(&self) -> bool {
        let view = self.location.comparison();
        view.is_some_and(|view| view.live() || view.target == crate::git::INDEX)
    }

    pub(super) fn worktree_label(&self) -> Option<&str> {
        self.location.comparison()?;
        if matches!(self.location, Location::Checkout { .. }) {
            return Some(match self.tracking.matches {
                Some(true) => "Checked out",
                Some(false) => "Saved revision",
                None => "Worktree",
            });
        }
        self.s
            .as_ref()
            .map(|s| s.branch.as_str())
            .filter(|b| !b.is_empty())
    }
}

impl App {
    // The header below names the file. Say where it is and offer the
    // project around it, which brings search, definitions and changes.
    fn single_file_bar(&mut self, ui: &mut Ui) -> Option<commands::Action> {
        use commands::Action::*;
        let mut action = None;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if self
                .icons
                .button(ui, Icon::Keyboard, "", false)
                .on_hover_text(hint(ui, "Commands and shortcuts", keys::COMMANDS))
                .clicked()
            {
                action = Some(Open(Dialog::Commands));
            }
            let icon = if self.session.worktree.is_some() {
                Icon::GitBranch
            } else {
                Icon::FolderOpen
            };
            let title = self.session.around();
            if self
                .icons
                .button(ui, icon, title, false)
                .on_hover_text("Continue here with the file list, search and definitions")
                .clicked()
            {
                action = Some(OpenAround);
            }
            self.history_button(ui, true);
            self.history_button(ui, false);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let location = &self.session.location;
                let folder = location.root().unwrap_or(Path::new(""));
                let room = ui.available_width() - 60.;
                let (title, path) = if let Some(pair) = location.pair() {
                    let [before, after] = pair.names();
                    let title = fit_pair(ui, &before, " → ", &after, room);
                    (title, location.address())
                } else {
                    let path = folder.to_string_lossy();
                    let short = dirs::home_dir()
                        .and_then(|home| folder.strip_prefix(home).ok())
                        .map_or_else(
                            || path.to_string(),
                            |rest| Path::new("~").join(rest).display().to_string(),
                        );
                    (fit(ui, &short, room), path)
                };
                let open = self.dialog == Some(Dialog::Places);
                let button = self
                    .icons
                    .dropdown(ui, Icon::File, &title, open)
                    .on_hover_ui(|ui| {
                        ui.label(path);
                        ui.label(hint(ui, "Open another place", keys::PLACES));
                    });
                self.place_button = button.rect;
                if button.clicked() {
                    action = Some(Open(Dialog::Places));
                }
            });
        });
        action
    }

    fn location_bar(&mut self, ui: &mut Ui, compact: bool) -> Option<Dialog> {
        let location = &self.session.location;
        let hosted = location.remote().is_some();
        let cmp = self.session.comparison();
        let commit = self.session.s.as_ref().and_then(|s| s.commit.as_ref());
        let comparison = match (cmp, commit) {
            (_, Some(commit)) if !hosted => Name::commit(&commit.subject, &commit.id),
            (Some(cmp), _) if !hosted => cmp.label().into(),
            _ => String::new().into(),
        };
        let name = location.name();
        let comparison_width = measure(ui, &comparison.text);
        let room = ui.available_width();
        let dropdown = Icons::around_title(ui);
        let branch = self.session.worktree_label();
        let labels = room - 2. * dropdown;
        let width = if self.session.inspection.is_some() {
            room * if branch.is_some() { 0.45 } else { 0.25 }
        } else if location.folder() || location.pair().is_some() {
            room * 0.72
        } else if hosted {
            labels * 0.43 + if branch.is_some() { 30. } else { 0. }
        } else {
            // A short comparison leaves more space for the project and branch.
            (labels * 0.54).max(labels - comparison_width)
        };
        let icon = if self.places.pinned(&self.session) {
            Icon::Pin
        } else {
            Icon::FolderOpen
        };
        let projects = self.dialog == Some(Dialog::Places);
        let mut open = None;
        let project = if let Some(branch) = branch {
            let active;
            let checkout = matches!(location, Location::Checkout { .. });
            let branch = if !self.session.shows_disk() && !checkout {
                active = format!("On disk · {branch}");
                &active
            } else if let Some(s) = self.session.s.as_ref().filter(|s| !s.operation.is_empty()) {
                active = format!("{branch} · {}", s.operation);
                &active
            } else {
                branch
            };
            let (repo, target) = pair(ui, &name, branch, width - 40.);
            let project = self.icons.button(ui, icon, &repo, projects);
            ui.add_space(-ui.spacing().item_spacing.x);
            let worktree = self
                .icons
                .dropdown(
                    ui,
                    Icon::GitBranch,
                    &target,
                    self.dialog == Some(Dialog::Trees),
                )
                .on_hover_ui(|ui| {
                    ui.label(branch);
                    ui.label(location.address().as_ref());
                    ui.label(hint(ui, "Worktrees and local branches", keys::WORKTREES));
                });
            if worktree.clicked() {
                open = Some(Dialog::Trees);
            }
            project
        } else {
            let repo = if let Some(pair) = location.pair() {
                let [before, after] = pair.names();
                fit_pair(ui, &before, " → ", &after, width)
            } else if location.preview() && self.session.inspection.is_none() {
                fit_pair(ui, &name, "   ·   ", "Preview", width)
            } else {
                fit(ui, &name, width)
            };
            self.icons.dropdown(ui, icon, &repo, projects)
        }
        .on_hover_ui(|ui| {
            ui.label(location.address().as_ref());
            if let Some(connection) = location.host().and_then(crate::ssh::ready) {
                let received = crate::theme::size_label(connection.received());
                ui.label(format!("{received} received so far"));
            }
            ui.label(hint(ui, "Open another place", keys::PLACES));
        });
        self.place_button = project.rect;
        if project.clicked() {
            open = Some(Dialog::Places);
        }
        if self.session.inspection.is_some() {
            self.inspection_controls(ui, compact);
            return open;
        }
        if hosted {
            self.server_toolbar(ui);
            return open;
        }
        let Some(cmp) = cmp else {
            // For two folders, what they have in common.
            let other = location.pair().map(|pair| pair.before.as_path());
            if let Some(root) = location.root()
                && let Some(parent) = root
                    .ancestors()
                    .skip(1)
                    .find(|dir| other.is_none_or(|other| other.starts_with(dir)))
            {
                ui.label(label(
                    fit(ui, &parent.to_string_lossy(), ui.available_width() - 12.),
                    DIM,
                ))
                .on_hover_text(location.address());
            }
            return open;
        };
        let space = ui.available_width() - dropdown;
        let title = if commit.is_some() {
            comparison.text.clone()
        } else if comparison_width <= space || cmp.snapshot_only() || cmp.automatic() {
            fit(ui, &comparison.text, space)
        } else if crate::git::branch_ref(&cmp.target) && crate::git::branch_ref(&cmp.base) {
            fit_pair(
                ui,
                &cmp.branch_label(),
                " since ",
                crate::git::ref_label(&cmp.base),
                space,
            )
        } else if let Some(layer) = comparison.text.strip_suffix(" changes") {
            fit(ui, layer, space)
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
                (&*title, comparison.note(ui, space)),
                popup,
            )
            .on_hover_ui(|ui| {
                if commit.is_some() {
                    return self.session.about_commit(ui);
                }
                ui.label(&comparison.text);
                self.session.endpoints(ui, Mode::Compare);
                ui.label(hint(ui, "Choose start", keys::BASE));
                ui.label(hint(ui, "Choose end", keys::TARGET));
            });
        self.comparison_popup(ui, &chooser);
        open
    }

    pub(super) fn comparison_popup(&mut self, ui: &Ui, chooser: &Response) {
        self.revision_button = chooser.rect;
        if let Some(action) = menu_at(chooser, 351., |ui| self.comparison_menu(ui)).flatten() {
            self.run(ui.ctx(), action);
        } else if chooser.clicked() && matches!(self.dialog, Some(Dialog::Revisions(_))) {
            self.close();
        }
    }

    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let compact = ui.available_width() < 1150.;
            if ui.available_width() < 780. {
                ui.spacing_mut().item_spacing.x = 2.;
                ui.spacing_mut().button_padding.x = 4.;
            }
            if self.session.location.single_file().is_some() {
                match self.single_file_bar(ui) {
                    Some(commands::Action::Open(d)) if self.dialog == Some(d) => self.close(),
                    Some(action) => self.run(ui.ctx(), action),
                    None => {}
                }
                return;
            }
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
                    if d == Dialog::Commands {
                        self.levels_button(ui);
                    }
                }
                self.history_button(ui, true);
                self.history_button(ui, false);
                if let Some(d) = ui
                    .with_layout(Layout::left_to_right(Align::Center), |ui| {
                        self.location_bar(ui, compact)
                    })
                    .inner
                {
                    if self.dialog == Some(d) {
                        self.close();
                    } else {
                        self.dialog(d);
                    }
                }
            });
        });
    }

    fn comparison_menu(&self, ui: &mut Ui) -> Option<commands::Action> {
        use commands::Action::*;
        ui.spacing_mut().interact_size.y = 28.;
        ui.spacing_mut().button_padding = vec2(9., 4.);
        let mut picked = None;
        let location = &self.session.location;
        if let Some(id) = self.session.single_commit() {
            let id = label(crate::git::ref_label(id), DIM);
            if ui
                .add(Button::new(commands::title(CommitDetails)).right_text(id))
                .clicked()
            {
                picked = Some(CommitDetails);
            }
            ui.separator();
        }
        if let Some(remote) = location.remote() {
            for action in [OnServer, Open(Dialog::Checkout)] {
                if self.command_item(ui, action, None) {
                    picked = Some(action);
                }
            }
            let title = format!("{} & branches…", remote.project.provider.review_name());
            if ui
                .add(Button::new(title).shortcut_text(ui.ctx().format_shortcut(&keys::SERVER)))
                .clicked()
            {
                picked = Some(Open(Dialog::Server));
            }
            if location.comparison().is_some() {
                ui.separator();
            }
        }
        let mut separate = false;
        for (i, view) in self.places.saved(&self.session).iter().enumerate() {
            let current = view.same_view(location);
            let name = match view.remote() {
                Some(_) if current => continue,
                Some(remote) => {
                    format!("Back to {} · {}", remote.project.name(), remote.label()).into()
                }
                None => self.subjects.name(view),
            };
            let button = Button::new(&*name.text)
                .truncate()
                .shortcut_text(&*name.id)
                .selected(current);
            if ui.add(button).on_hover_text(name.to_string()).clicked() {
                picked = Some(Saved(i));
            }
            separate = true;
        }
        if separate {
            ui.separator();
        }
        if let Some(cmp) = self.session.comparison() {
            picked = self.local_options(ui, cmp).or(picked);
        }
        if self.session.s.is_some() {
            ui.separator();
            if ui
                .add(
                    Button::new(self.commit_list().0)
                        .shortcut_text(ui.ctx().format_shortcut(&keys::COMMITS)),
                )
                .clicked()
            {
                picked = Some(Commits);
            }
        }
        if self.command_item(ui, SaveComparison, None) {
            picked = Some(SaveComparison);
        }
        picked
    }

    fn local_options(&self, ui: &mut Ui, cmp: &Compare) -> Option<commands::Action> {
        use commands::Action::*;
        let mut picked = None;
        let mut local = false;
        if let Some((base, _)) = &self.session.default_branch {
            local = self
                .session
                .location
                .comparison()
                .is_some_and(Compare::auto_worktree);
            let branch = crate::git::ref_label(base);
            let info = format!("Since {} · includes edits", fit(ui, branch, 94.));
            if ui
                .add(
                    Button::new("Branch changes")
                        .right_text(label(info, DIM))
                        .selected(local),
                )
                .on_hover_text(format!(
                    "From the split with {branch} to disk. Follows the closest shared commit with the local or last fetched default branch."
                ))
                .clicked()
            {
                picked = Some(BranchChanges);
            }
        }
        for layer in [Local::All, Local::Staged, Local::Unstaged] {
            let view = layer.comparison();
            let (title, help) = match layer {
                Local::All => (
                    view.label(),
                    "The net change from HEAD to disk, including untracked files. Staged and unstaged edits can cancel out.",
                ),
                Local::Staged => (
                    format!(" {}", view.label()),
                    "What would go in a commit now",
                ),
                Local::Unstaged => (
                    format!(" {}", view.label()),
                    "Edits since staging, including untracked files",
                ),
            };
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
                        .selected(selected && self.session.location.remote().is_none()),
                )
                .on_hover_text(help)
                .clicked()
            {
                picked = Some(Working(layer));
            }
        }
        ui.separator();
        let single = cmp.base == crate::git::PARENT;
        let snapshot = cmp.snapshot_only();
        for (mode, detail, selected) in [
            (Pick::Commit, "Against its first parent", single),
            (
                Pick::Range,
                "Choose start and end",
                !local && !single && !snapshot,
            ),
            (Pick::Snapshot, "Files at a revision", snapshot),
        ] {
            let choose = Open(Dialog::Revisions(mode));
            if ui
                .add(
                    Button::new(commands::title(choose))
                        .right_text(label(detail, DIM))
                        .selected(selected && self.session.location.remote().is_none()),
                )
                .clicked()
            {
                picked = Some(choose);
            }
        }
        picked
    }
}
