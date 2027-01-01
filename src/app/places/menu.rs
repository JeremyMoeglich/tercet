//! Open a recent place or a new one, from the welcome screen or Ctrl+O.
use super::{path::Typed, *};
use std::borrow::Cow;

const ROW: f32 = 52.;

impl Entry {
    fn worktree(&self) -> Option<&Path> {
        let root = self.location.comparison_root()?;
        (!self.location.comparison()?.shared()).then_some(root)
    }
}

// Titles and branch names describe what we can show now. They are never
// written to the list, and opening it makes no server requests.
struct Item<'a> {
    entry: &'a Entry,
    name: Cow<'a, str>,
    target: String,
    detail: String,
}

impl<'a> Item<'a> {
    fn new(
        entry: &'a Entry,
        tree: Option<&'a crate::git::WorktreeLabel>,
        session: Option<&Session>,
        view: String,
    ) -> Self {
        let location = &entry.location;
        let (name, target, detail) = if let Some(remote) = location.remote() {
            let mut target = remote.label();
            if let Some(pr) = session.and_then(Session::pull_request) {
                target.push_str("   ");
                target.push_str(&pr.title);
            }
            let detail = match location.comparison() {
                Some(cmp) => format!("At {}", crate::git::ref_label(&cmp.target)),
                None => format!("Preview · {}", remote.project.provider.name()),
            };
            (remote.project.name().into(), target, detail)
        } else if let Some(tree) = tree {
            let detail = match location.comparison() {
                Some(cmp) if cmp.live() && crate::git::branch_ref(&cmp.base) => {
                    format!("Since {}", crate::git::ref_label(&cmp.base))
                }
                _ => view,
            };
            let name = match location.host() {
                Some(host) => format!("{} · {}", tree.project, crate::host::name(host)).into(),
                None => tree.project.as_str().into(),
            };
            (name, tree.branch.clone(), detail)
        } else {
            (location.name(), view, String::new())
        };
        Self {
            entry,
            name,
            target,
            detail,
        }
    }

    fn matches(&self, words: &Words) -> bool {
        let location = &self.entry.location;
        let address = location.address();
        let comparison = location
            .comparison()
            .filter(|c| !c.auto_worktree())
            .map(|c| (c.label(), &c.base, &c.target));
        let shown = [&*self.name, &self.target, &self.detail, &address];
        let compared = comparison
            .iter()
            .flat_map(|(label, base, target)| [&**label, base, target]);
        words.matches(shown.into_iter().chain(compared))
    }
}

pub(super) enum Choice {
    Open(Location),
    Pin(Entry),
    Forget(Entry),
    Folder(Folder),
    Link(crate::remote::Link),
    Browse(Dialog),
    Undo,
}

pub(super) fn field() -> Id {
    Id::unique("place")
}

impl App {
    pub(in crate::app) fn load_places(&mut self) {
        self.places = Places::load();
        self.name_commits();
        let roots: std::collections::BTreeSet<_> = self
            .places
            .0
            .iter()
            .filter_map(|s| Some(s.worktree()?.to_owned()))
            .collect();
        if roots.is_empty() {
            self.picker.branches = Some(Default::default());
        } else {
            self.jobs.project_branches(roots);
        }
    }

    pub(in crate::app) fn open_folder(&mut self, request: Folder) {
        if self.dialog.is_some() {
            self.interrupt();
            self.picker.error.clear();
            self.picker.searching = true;
            self.picker.branches.get_or_insert_default();
        } else {
            self.look_up(Lookup::Place);
        }
        self.jobs.folder(request);
    }

    pub(in crate::app) fn place_picker(&mut self, ctx: &Context) {
        let (choice, dismiss) = if self.session.location.empty() {
            let home = list_modal(ctx, Id::unique("welcome"))
                .backdrop_color(Color32::TRANSPARENT)
                .show(ctx, |ui| {
                    ui.set_width(picker_width(ctx, 594.));
                    self.place_list(ui)
                });
            (home.inner, ctx.input(|i| i.key_pressed(Key::Escape)))
        } else {
            let anchor = self.place_button;
            let opening = self.picker.focus;
            let menu = anchored(ctx, Id::unique("places"), anchor, false, 532., |ui| {
                self.place_list(ui)
            });
            (
                menu.inner,
                dismiss_picker(ctx, opening, anchor, &menu.response),
            )
        };
        match choice {
            Some(Choice::Link(link)) => self.open_link(ctx, link),
            Some(Choice::Browse(d)) => self.dialog(d),
            Some(Choice::Open(location)) => self.select_place(ctx, location),
            Some(Choice::Pin(entry)) => self.pin(&entry),
            Some(Choice::Forget(entry)) => self.forget(ctx, entry),
            Some(Choice::Folder(request)) => self.open_folder(request),
            Some(Choice::Undo) => self.undo_forget(ctx),
            // What was typed stays when Esc only stops the wait.
            None if dismiss && self.lookup.is_some() => self.interrupt(),
            None if dismiss => self.close(),
            None => {}
        }
    }

    fn choose_folder(&self) -> Choice {
        let root = self.folder_here();
        Choice::Folder(Folder::Choose(root.parent().unwrap_or(root).to_owned()))
    }

    fn choose_file(&self) -> Choice {
        Choice::Folder(Folder::ChooseFile(self.folder_here().to_owned()))
    }

    // A dialog can only show this computer.
    fn folder_here(&self) -> &Path {
        let root = self.session.location.root();
        root.filter(|root| !crate::host::away(root))
            .unwrap_or_else(|| Path::new("."))
    }

    fn place_actions(&self, ui: &mut Ui, home: bool) -> Option<Choice> {
        let mut pick = None;
        let wide = ui.available_width() > 500.;
        ui.horizontal(|ui| {
            let worktrees = self.session.location.comparison().is_some()
                && self.session.worktree_label().is_none();
            let branches = if wide {
                "Worktrees & branches…"
            } else {
                "Worktrees…"
            };
            if !worktrees {
                if wide {
                    ui.label(RichText::new("Open").size(17.).strong());
                }
            } else if self
                .icons
                .button(ui, Icon::GitBranch, branches, false)
                .on_hover_text(hint(ui, "Worktrees and local branches", keys::WORKTREES))
                .clicked()
            {
                pick = Some(Choice::Browse(Dialog::Trees));
            }
            let reviews = self
                .session
                .location
                .remote()
                .map_or("Pull requests", |r| r.project.provider.review_name());
            let title = if wide {
                format!("{reviews} & branches…")
            } else {
                format!("{reviews}…")
            };
            if self.available(commands::Action::Open(Dialog::Server))
                && self
                    .icons
                    .button(ui, Icon::Cloud, &title, false)
                    .on_hover_text(hint(ui, "Browse server branches and reviews", keys::SERVER))
                    .clicked()
            {
                pick = Some(Choice::Browse(Dialog::Server));
            }
            if self.picker.searching {
                spinner(ui, 18.);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self
                    .icons
                    .button(ui, Icon::FolderPlus, "Folder…", home)
                    .clicked()
                {
                    pick = Some(self.choose_folder());
                }
                if self.icons.button(ui, Icon::File, "File…", false).clicked() {
                    pick = Some(self.choose_file());
                }
                if self.forgotten.is_some()
                    && self
                        .icons
                        .button(ui, Icon::Undo2, "", false)
                        .on_hover_text(hint(ui, "Reopen last removed entry", keys::REOPEN_PLACE))
                        .clicked()
                {
                    pick = Some(Choice::Undo);
                }
            });
        });
        pick
    }

    fn place_filter(&mut self, ui: &mut Ui) -> bool {
        let placeholder = if self.places.0.is_empty() {
            "Type a path or paste a review URL"
        } else {
            "Find a recent folder or branch, type a path or paste a review URL"
        };
        let reset = std::mem::take(&mut self.picker.focus)
            || ui.input_mut(|i| keys::consume(i, keys::PLACES));
        // Tab completes a path and otherwise moves on to the buttons.
        let path = crate::open::is_path(self.picker.list.query.trim());
        let field = search_field(
            ui,
            query_field(&mut self.picker.list.query)
                .id(field())
                .lock_focus(path)
                .hint_text(placeholder),
            reset,
        );
        if field.changed() {
            if self.picker.searching {
                self.jobs.cancel();
                self.picker.searching = false;
            }
            self.picker.list.chosen = 0;
            self.picker.keys = ListKeys::default();
            self.picker.error.clear();
        }
        reset || field.changed()
    }

    fn place_list(&mut self, ui: &mut Ui) -> Option<Choice> {
        let pick = self.place_choices(ui);
        // Below the rows, which then stay under the pointer. A typed path
        // shows it among its own.
        let path = crate::open::is_path(self.picker.list.query.trim());
        if !path && !self.picker.error.is_empty() {
            ui.add_space(6.);
            ui.add(Label::new(label(&self.picker.error, MINUS)).wrap());
        }
        pick
    }

    fn place_choices(&mut self, ui: &mut Ui) -> Option<Choice> {
        let home = self.session.location.empty();
        let mut pick = self.place_actions(ui, home);
        let reset = self.place_filter(ui);
        let exact =
            !self.picker.searching && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter));
        let enter = !self.picker.searching && picker_enter(ui, field());
        if !self.picker.news.is_empty() {
            ui.add(Label::new(label(&self.picker.news, FG)).wrap());
        }
        if let Some(link) = crate::remote::Link::read(&self.picker.list.query) {
            match link {
                Ok(link) => {
                    use crate::remote::{Provider, Target};
                    let name = match &link.target {
                        _ if link.source.is_some() => "View source at commit".into(),
                        Some(Target::Review(n)) if link.provider == Some(Provider::GitLab) => {
                            format!("Open merge request !{n}")
                        }
                        Some(Target::Review(n)) => format!("Open pull request #{n}"),
                        Some(Target::Branch(_)) => "Open branch".into(),
                        Some(Target::Commit(_)) => "Open commit".into(),
                        None => "Browse reviews and branches".into(),
                    };
                    if self
                        .icons
                        .button(ui, Icon::Cloud, &format!("{name}    Enter"), true)
                        .clicked()
                        || enter
                    {
                        return Some(Choice::Link(link));
                    }
                }
                Err(e) => {
                    ui.label(label(format!("{e:#}"), DIM));
                }
            }
            return pick;
        }
        let root = self.session.location.root().unwrap_or(Path::new("."));
        if let Some(typed) = Typed::new(&self.picker.list.query, root) {
            return self.path_list(ui, &typed, enter, exact).or(pick);
        }
        let query = self.picker.list.query.trim().to_lowercase();
        let words = Words::new(&query);
        let mut items: Vec<_> = self
            .places
            .0
            .iter()
            .map(|s| {
                let tree = s
                    .worktree()
                    .and_then(|root| self.picker.branches.as_ref()?.get(root));
                let session = s.location.remote().and_then(|_| {
                    std::iter::once(&self.session)
                        .chain(self.recent.iter())
                        .find(|r| s.matches(r))
                });
                // What the default comparison leads to depends on the
                // branch. Name only one that was chosen.
                let chosen = s.location.comparison().is_none_or(|c| !c.auto_worktree());
                let view = chosen.then(|| self.subjects.name(&s.location).to_string());
                Item::new(s, tree, session, view.unwrap_or_default())
            })
            .filter(|row| row.matches(&words))
            .collect();
        items.sort_by_key(|row| !row.entry.pinned);
        let room = ui.ctx().content_rect().height() - 205.;
        let height = room.clamp(ROW, ROW * 9.);
        let rows = Rows::new(&self.foil, self.hover_rows, ROW, height);
        // Never let a comparison containing "since main" intercept Enter
        // while Git is still finding the worktree on main. Paths and URLs
        // open immediately, as do clicks and Ctrl+O followed by Enter.
        let waiting = !query.is_empty() && self.picker.branches.is_none();
        let ListKeys {
            step,
            enter,
            reveal,
        } = self
            .picker
            .keys
            .read(waiting, picker_step(ui, field(), rows.fit()), enter);
        if waiting && (items.is_empty() || self.picker.keys.enter) {
            ui.label(label("Looking up worktrees…", DIM));
            return pick;
        }
        if reset || reveal {
            let previous = self.previous_places().next();
            self.picker.list.chosen = if query.is_empty() && !home {
                previous.and_then(|previous| {
                    let place = previous.place();
                    items.iter().position(|row| row.entry.is(&place))
                })
            } else {
                items
                    .iter()
                    .position(|row| row.target.to_lowercase() == query)
                    .or_else(|| {
                        items
                            .iter()
                            .position(|row| row.entry.location.name().to_lowercase() == query)
                    })
            }
            .unwrap_or(0);
        }
        self.picker.list.chosen = self
            .picker
            .list
            .chosen
            .saturating_add_signed(step)
            .min(items.len().saturating_sub(1));
        if items.is_empty() {
            if self.picker.list.query.is_empty() {
                ui.label(label(
                    "Drop a folder or file here, or press Enter to choose a folder",
                    DIM,
                ));
                if enter {
                    pick = Some(self.choose_folder());
                }
            } else {
                ui.label(label("No matches · Try an absolute path, ~/ or ./", DIM));
            }
            return pick;
        }

        if enter {
            return Some(Choice::Open(
                items[self.picker.list.chosen].entry.location.clone(),
            ));
        }
        self.place_rows(ui, &items, &rows, height, reveal || reset || step != 0)
            .or(pick)
    }

    fn place_rows(
        &self,
        ui: &mut Ui,
        items: &[Item<'_>],
        rows: &Rows,
        height: f32,
        reveal: bool,
    ) -> Option<Choice> {
        let mut pick = None;
        ui.spacing_mut().item_spacing.y = 0.;
        let list = ScrollArea::vertical()
            .min_scrolled_height(height)
            .max_height(height)
            .animated(false)
            .auto_shrink([false, true]);
        list.show(ui, |ui| {
            for (i, item) in items.iter().enumerate() {
                let entry = item.entry;
                if i == 0 || entry.pinned != items[i - 1].entry.pinned {
                    ui.add_space(6.);
                    ui.horizontal(|ui| {
                        ui.add_space(6.);
                        ui.label(
                            label(if entry.pinned { "Pinned" } else { "Recent" }, DIM).strong(),
                        );
                    });
                    ui.add_space(3.);
                }
                let active = entry.matches(&self.session);
                let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
                let chosen = self.picker.list.chosen == i;
                if reveal && chosen {
                    ui.scroll_to_rect(rect, None);
                }
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                // A miss of its buttons doesn't open it.
                let body = rect.with_max_x(rect.right() - 66.);
                let hit = ui.interact(body, ui.scope_id().with(("entry", i)), Sense::CLICK);
                let row = rows.row(ui, i, rect, hit, chosen);
                let clip = ui.painter().with_clip_rect(body);
                self.icons.paint(
                    &clip,
                    if active {
                        Icon::Check
                    } else if entry.location.remote().is_some() {
                        Icon::Cloud
                    } else if entry.location.folder() {
                        Icon::FolderOpen
                    } else {
                        Icon::GitCompare
                    },
                    rect.left_center() + vec2(16., 0.),
                    16.,
                    if active { ACCENT } else { row.ink.dim },
                );
                let address = entry.location.address();
                let width = body.width() - 38.;
                let title = navigation::fit_pair(ui, &item.name, "    ", &item.target, width);
                let path = if item.detail.is_empty() {
                    fit(ui, &address, width)
                } else {
                    navigation::fit_pair(ui, &item.detail, "   ·   ", &address, width)
                };
                for (line, y, color) in [(&title, 16., row.ink.fg), (&path, 36., row.ink.dim)] {
                    clip.text(
                        rect.left_top() + vec2(32., y),
                        Align2::LEFT_CENTER,
                        line,
                        FontId::proportional(13.),
                        color,
                    );
                }
                if row.response.clicked() {
                    pick = Some(Choice::Open(entry.location.clone()));
                } else if row.response.middle_clicked() {
                    pick = Some(Choice::Forget(entry.clone()));
                }
                let hover = row.hover;
                if path.contains('…') || title.contains('…') {
                    let Item { name, target, .. } = item;
                    let detail = match item.detail.as_str() {
                        "" => "",
                        detail => &format!("{detail}\n"),
                    };
                    row.tooltip(format!("{name}    {target}\n{detail}{address}"));
                }
                let action = |offset, icon, title| {
                    let rect = Rect::from_center_size(
                        rect.right_center() - vec2(offset as f32, 0.),
                        vec2(30., 30.),
                    );
                    let response = ui.interact(rect, ui.scope_id().with((i, offset)), Sense::CLICK);
                    if icon == Icon::PinOff && !(hover && response.hovered()) {
                        self.icons
                            .paint(ui.painter(), Icon::Pin, rect.center(), 16., ACCENT);
                        response.clicked()
                    } else {
                        hover && self.icons.row_action(ui, response, icon, title)
                    }
                };
                let (icon, title) = if entry.pinned {
                    (Icon::PinOff, "Unpin")
                } else {
                    (Icon::Pin, "Pin to the top of this list")
                };
                if action(49, icon, title) {
                    pick = Some(Choice::Pin(entry.clone()));
                }
                if action(17, Icon::X, "Remove from list · Files are untouched") {
                    pick = Some(Choice::Forget(entry.clone()));
                }
            }
        });
        if !self.session.location.empty() && self.has_previous() {
            ui.add_space(6.);
            ui.label(label(
                hint(ui, "Return to the last place", keys::PREVIOUS_PLACE),
                DIM,
            ));
        }
        pick
    }
}
