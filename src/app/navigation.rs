//! The project, checkout and comparison are independent choices. Only a
//! checkout can change files, and it always has its own confirmation.
use super::*;

pub(super) fn measure(ui: &Ui, text: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(13.), FG)
        .size()
        .x
}

// Leave both revision names visible, letting a short name donate its space.
pub(super) fn fit_pair(ui: &Ui, left: &str, join: &str, right: &str, width: f32) -> String {
    let room = width - measure(ui, join);
    let r = measure(ui, right).min((room - measure(ui, left)).max(room * 0.62));
    format!("{}{}{}", fit(ui, left, room - r), join, fit(ui, right, r))
}

// Keep the branch prefix and its distinguishing suffix. Clip at grapheme
// boundaries so a long or non-ASCII ref can't cover the navigation controls.
pub(super) fn fit(ui: &Ui, text: &str, width: f32) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if measure(ui, text) <= width {
        return text.to_owned();
    }
    let mut parts = text.grapheme_indices(true);
    let (mut start, mut end) = (0, text.len());
    ui.fonts_mut(|fonts| {
        let font = FontId::proportional(13.);
        let mut room = width - fonts.glyph_width(&font, '…');
        while let Some((pos, grapheme)) = if start <= text.len() - end {
            parts.next()
        } else {
            parts.next_back()
        } {
            room -= grapheme
                .chars()
                .map(|c| fonts.glyph_width(&font, c))
                .sum::<f32>();
            if room < 0. {
                break;
            }
            if pos == start {
                start += grapheme.len();
            } else {
                end = pos;
            }
        }
    });
    format!("{}…{}", &text[..start], &text[end..])
}

impl App {
    fn comparison_toolbar(&mut self, ui: &mut Ui, compact: bool) {
        let location = &self.review.location;
        let hosted = location.remote().is_some();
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
            return;
        };
        let branch = if hosted {
            if self.review.tracking.matches == Some(true) {
                "Checked out"
            } else {
                "Worktrees"
            }
        } else if cmp.shared() {
            "Worktrees"
        } else {
            self.review
                .s
                .as_ref()
                .map_or("Worktrees", |s| s.branch.as_str())
        };
        // The two dropdowns share the space between the project name and
        // the navigation buttons. Reserve the chevrons and icons.
        let reserve = 78.;
        let branch_width = (ui.available_width() - reserve - 70.) * 0.40;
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
            return;
        }
        let name = cmp.label();
        let space = ui.available_width() - reserve;
        let title =
            if !cmp.snapshot_only() && cmp.base != crate::git::PARENT && measure(ui, &name) > space
            {
                fit_pair(
                    ui,
                    crate::git::ref_label(&cmp.base),
                    " → ",
                    crate::git::ref_label(&cmp.target),
                    space,
                )
            } else {
                fit(ui, &name, space)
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
                if let Some(s) = &self.review.s {
                    let before = crate::git::ref_label(&s.left);
                    let after = crate::git::ref_label(s.right.as_deref().unwrap_or_default());
                    if cmp.snapshot_only() {
                        ui.label(label(after, DIM));
                    } else {
                        ui.label(label(format!("{before}  →  {after}"), DIM));
                    }
                }
                ui.label(hint(ui, "Change start", keys::BASE));
                ui.label(hint(ui, "Change end", keys::TARGET));
            });
        if worktrees {
            self.dialog(Dialog::Trees);
        }
        self.comparison_popup(ui, &chooser);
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
            let repo = fit(
                ui,
                &self.review.location.name(),
                (ui.available_width() * 0.10).min(260.),
            );
            let project = self.icons.dropdown(
                ui,
                if self.scopes.pinned(&self.review) {
                    Icon::Pin
                } else {
                    Icon::FolderOpen
                },
                if repo.is_empty() { "Scopes" } else { &repo },
                self.dialog == Some(Dialog::Scopes),
            );
            self.scope_button = project.rect;
            if project
                .on_hover_text(hint(ui, "Open folder, review or saved scope", keys::SCOPES))
                .clicked()
            {
                if self.dialog == Some(Dialog::Scopes) {
                    self.close();
                } else {
                    self.dialog(Dialog::Scopes);
                }
            }
            if self.review.location.empty() {
                return;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (icon, title, tip, key, d) in [
                    (
                        Icon::Keyboard,
                        "",
                        "Commands and shortcuts",
                        keys::COMMANDS,
                        Dialog::Commands,
                    ),
                    (
                        Icon::Search,
                        "Search",
                        "Search in files",
                        keys::SEARCH,
                        Dialog::Content,
                    ),
                    (
                        Icon::FileSearch,
                        "Files",
                        "Go to file",
                        keys::FILES,
                        Dialog::Paths,
                    ),
                ] {
                    let text = if compact { "" } else { title };
                    if self
                        .icons
                        .button(ui, icon, text, self.dialog == Some(d))
                        .on_hover_text(hint(ui, tip, key))
                        .clicked()
                    {
                        self.dialog(d);
                    }
                }
                for (forward, icon, hint, enabled) in [
                    (
                        true,
                        Icon::ArrowRight,
                        hint(ui, "Forward", keys::FORWARD),
                        !self.review.forward.is_empty(),
                    ),
                    (
                        false,
                        Icon::ArrowLeft,
                        hint(ui, "Back", keys::BACK),
                        !self.review.history.is_empty() || self.inspection.is_some(),
                    ),
                ] {
                    if ui
                        .add_enabled_ui(enabled, |ui| self.icons.button(ui, icon, "", false))
                        .inner
                        .on_hover_text(hint)
                        .clicked()
                    {
                        self.navigate(ui.ctx(), forward);
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    self.comparison_toolbar(ui, compact)
                });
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
        } else if let Some(remote) = self.previous_checkout() {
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
                    Button::new(self.review.history_title())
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
                Pick::After,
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
