//! Open a recent place or a new one, from the welcome screen or Ctrl+O.
use super::*;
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
struct Row<'a> {
    entry: &'a Entry,
    name: Cow<'a, str>,
    target: String,
    detail: String,
}

impl<'a> Row<'a> {
    fn new(
        entry: &'a Entry,
        tree: Option<&'a crate::git::WorktreeLabel>,
        session: Option<&Session>,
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
                _ => location.label(),
            };
            (tree.project.as_str().into(), tree.branch.clone(), detail)
        } else {
            (location.name(), location.label(), String::new())
        };
        Self {
            entry,
            name,
            target,
            detail,
        }
    }

    fn contains(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let location = &self.entry.location;
        let mut text = format!(
            "{} {} {} {}",
            self.name,
            self.target,
            self.detail,
            location.address()
        );
        if let Some(cmp) = location.comparison() {
            text.push_str(&format!(" {} {} {}", cmp.label(), cmp.base, cmp.target));
        }
        let text = text.to_lowercase();
        query.split_whitespace().all(|q| text.contains(q))
    }
}

enum Choice {
    Open(Location),
    Pin(Entry),
    Forget(Entry),
    Folder(Folder),
    Link(crate::remote::Link),
    Browse(Dialog),
    Undo,
}

fn entered_path(input: &str, root: &Path) -> Option<PathBuf> {
    let path = Path::new(input);
    if path.is_absolute() {
        Some(path.into())
    } else if let Ok(tail) = path.strip_prefix("~") {
        Some(dirs::home_dir()?.join(tail))
    } else if path.starts_with(".") || path.starts_with("..") {
        Some(root.join(path))
    } else {
        None
    }
}

impl App {
    pub(in crate::app) fn load_places(&mut self) {
        self.places = Places::load();
        let roots: std::collections::BTreeSet<_> = self
            .places
            .0
            .iter()
            .filter_map(|s| Some(s.worktree()?.to_owned()))
            .collect();
        if roots.is_empty() {
            self.project_branches = Some(Default::default());
        } else {
            self.jobs.project_branches(roots);
        }
    }

    pub(in crate::app) fn open_folder(&mut self, request: Folder) {
        // A drop on the welcome screen keeps that picker open. Reopening
        // it in the next UI pass would cancel this folder lookup.
        if self.session.location.empty() {
            self.dialog = Some(Dialog::Places);
        }
        self.search_error.clear();
        self.searching = true;
        self.project_branches.get_or_insert_default();
        self.jobs.folder(request);
    }

    pub(in crate::app) fn place_picker(&mut self, ctx: &Context) {
        let (choice, dismiss) = if self.session.location.empty() {
            let home = list_modal(ctx, Id::unique("welcome"))
                .backdrop_color(Color32::TRANSPARENT)
                .show(ctx, |ui| {
                    ui.set_width(594.);
                    self.place_list(ui)
                });
            (home.inner, ctx.input(|i| i.key_pressed(Key::Escape)))
        } else {
            let anchor = self.place_button;
            let opening = self.focus;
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
            None if dismiss => self.close(),
            None => {}
        }
    }

    fn choose_folder(&self) -> Choice {
        let root = self
            .session
            .location
            .root()
            .unwrap_or_else(|| Path::new("."));
        Choice::Folder(Folder::Choose(root.parent().unwrap_or(root).to_owned()))
    }

    fn choose_file(&self) -> Choice {
        let root = self.session.location.root();
        Choice::Folder(Folder::ChooseFile(
            root.unwrap_or_else(|| Path::new(".")).to_owned(),
        ))
    }

    fn place_actions(&self, ui: &mut Ui, home: bool) -> Option<Choice> {
        let mut pick = None;
        ui.horizontal(|ui| {
            let worktrees = self.session.location.comparison().is_some()
                && self.session.worktree_label().is_none();
            if !worktrees {
                ui.label(RichText::new("Open").size(17.).strong());
            } else if self
                .icons
                .button(ui, Icon::GitBranch, "Worktrees & branches…", false)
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
            if self.session.location.scanned()
                && self
                    .icons
                    .button(ui, Icon::Cloud, &format!("{reviews} & branches…"), false)
                    .on_hover_text(hint(ui, "Browse server branches and reviews", keys::SERVER))
                    .clicked()
            {
                pick = Some(Choice::Browse(Dialog::Server));
            }
            if self.searching {
                ui.spinner();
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
            "Paste a folder, file or review URL"
        } else {
            "Find a recent folder or branch, or paste a path or review URL"
        };
        let reset =
            std::mem::take(&mut self.focus) || ui.input_mut(|i| keys::consume(i, keys::PLACES));
        let field = search_field(
            ui,
            query_field(&mut self.query).hint_text(placeholder),
            reset,
        );
        if field.changed() {
            if self.searching {
                self.jobs.cancel();
                self.searching = false;
            }
            self.chosen = 0;
            self.picker_keys = ListKeys::default();
            self.search_error.clear();
        }
        reset || field.changed()
    }

    fn place_list(&mut self, ui: &mut Ui) -> Option<Choice> {
        let home = self.session.location.empty();
        let mut pick = self.place_actions(ui, home);
        let reset = self.place_filter(ui);
        let exact =
            !self.searching && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter));
        let enter = !self.searching && ui.input(keys::enter);
        if !self.search_error.is_empty() {
            ui.add(Label::new(label(&self.search_error, MINUS)).wrap());
        }
        if self.query.trim_start().starts_with("https://") {
            match crate::remote::Link::parse(&self.query) {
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
                    ui.label(label(e.to_string(), DIM));
                }
            }
            return pick;
        }
        let query = self.query.trim().to_lowercase();
        let mut items: Vec<_> = self
            .places
            .0
            .iter()
            .map(|s| {
                let tree = s
                    .worktree()
                    .and_then(|root| self.project_branches.as_ref()?.get(root));
                let session = s.location.remote().and_then(|_| {
                    std::iter::once(&self.session)
                        .chain(self.recent.iter())
                        .find(|r| s.matches(r))
                });
                Row::new(s, tree, session)
            })
            .filter(|row| row.contains(&query))
            .collect();
        items.sort_by_key(|row| !row.entry.pinned);
        let path = entered_path(
            &self.query,
            self.session
                .location
                .root()
                .unwrap_or_else(|| Path::new(".")),
        );
        // Treat an explicit path as the first choice. A saved entry at a
        // longer path (or a pinned sibling) must not intercept Enter.
        let first = usize::from(path.is_some());
        let room = ui.ctx().content_rect().height() - 205. - first as f32 * 34.;
        let height = room.clamp(ROW, ROW * 9.);
        // Never let a comparison containing "since main" intercept Enter
        // while Git is still finding the worktree on main. Paths and URLs
        // open immediately, as do clicks and Ctrl+O followed by Enter.
        let waiting = first == 0 && !query.is_empty() && self.project_branches.is_none();
        let ListKeys {
            step,
            enter,
            reveal,
        } = self
            .picker_keys
            .read(waiting, list_step(ui, (height / ROW) as usize), enter);
        if waiting && (items.is_empty() || self.picker_keys.enter) {
            ui.label(label("Looking up worktrees…", DIM));
            return pick;
        }
        if first == 0 && (reset || reveal) {
            let previous = self.previous_places().next();
            self.chosen = if query.is_empty() && !home {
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
        self.chosen = self
            .chosen
            .saturating_add_signed(step)
            .min((items.len() + first).saturating_sub(1));
        if let Some(path) = path {
            ui.horizontal(|ui| {
                let open = self.chosen == 0;
                let label = if open {
                    "Open path   Enter"
                } else {
                    "Open path"
                };
                if button(ui, label, open)
                    .on_hover_text("Open this file, or the Git worktree around this folder")
                    .clicked()
                    || (enter && open)
                {
                    pick = Some(Choice::Folder(Folder::Open(path.clone())));
                }
                if button(ui, "Browse as folder   Shift+Enter", false)
                    .on_hover_text("Browse this exact directory without Git")
                    .clicked()
                    || exact
                {
                    pick = Some(Choice::Folder(Folder::Exact(path)));
                }
            });
            if pick.is_some() || items.is_empty() {
                return pick;
            }
        } else if items.is_empty() {
            if self.query.is_empty() {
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
                items[self.chosen - first].entry.location.clone(),
            ));
        }
        self.place_rows(ui, &items, height, first, reveal || reset || step != 0)
            .or(pick)
    }

    fn place_rows(
        &self,
        ui: &mut Ui,
        items: &[Row<'_>],
        height: f32,
        first: usize,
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
                let (_, row) = ui.allocate_space(vec2(ui.available_width(), ROW));
                let selected = self.chosen == i + first;
                if reveal && selected {
                    ui.scroll_to_rect(row, None);
                }
                if !ui.is_rect_visible(row) {
                    continue;
                }
                let body = row.with_max_x(row.right() - 66.);
                let hit = ui.interact(body, ui.scope_id().with(("entry", i)), Sense::click());
                let hover = self.hover_rows && ui.rect_contains_pointer(row);
                let ink = self.foil.row(
                    ui.painter(),
                    Surface::Picker,
                    row,
                    selected.then_some(hit.id),
                    hover,
                );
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
                    row.left_center() + vec2(16., 0.),
                    16.,
                    if active { ACCENT } else { ink.dim },
                );
                let address = entry.location.address();
                let width = body.width() - 38.;
                let title = navigation::fit_pair(ui, &item.name, "    ", &item.target, width);
                let path = if item.detail.is_empty() {
                    fit(ui, &address, width)
                } else {
                    navigation::fit_pair(ui, &item.detail, "   ·   ", &address, width)
                };
                for (line, y, color) in [(&title, 16., ink.fg), (&path, 36., ink.dim)] {
                    clip.text(
                        row.left_top() + vec2(32., y),
                        Align2::LEFT_CENTER,
                        line,
                        FontId::proportional(13.),
                        color,
                    );
                }
                if hit.clicked() {
                    pick = Some(Choice::Open(entry.location.clone()));
                } else if hit.middle_clicked() {
                    pick = Some(Choice::Forget(entry.clone()));
                }
                let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
                if hover && (path.contains('…') || title.contains('…')) {
                    hit.on_hover_text(format!(
                        "{}    {}\n{}\n{address}",
                        item.name,
                        item.target,
                        entry.location.label()
                    ));
                }
                let action = |offset, icon, title| {
                    let rect = Rect::from_center_size(
                        row.right_center() - vec2(offset as f32, 0.),
                        vec2(30., 30.),
                    );
                    let response =
                        ui.interact(rect, ui.scope_id().with((i, offset)), Sense::click());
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
