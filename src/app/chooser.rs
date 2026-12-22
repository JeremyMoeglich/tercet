use super::*;
use crate::search::{self, Area, Kind};

#[derive(Default)]
pub(super) struct Search {
    pub query: String,
    pub origin: Origin,
    pub hits: Vec<Hit>,
    pub chosen: usize,
    pub active: Option<usize>,
    pub base: bool,
    pub disk: bool,
    pub options: search::Options,
}

impl Search {
    pub fn invalidate(&mut self) {
        self.origin = Origin::Search;
        self.hits.clear();
        self.active = None;
    }

    pub fn affected(&self, old: &Snapshot, next: &Snapshot, tree_changed: bool) -> bool {
        if self.disk {
            return false;
        }
        let left_changed = old.left != next.left || next.left == crate::git::INDEX;
        let right_changed = matches!(next.right.as_deref(), None | Some(crate::git::INDEX))
            || old.right != next.right;
        let side_changed = if self.base {
            left_changed
        } else {
            right_changed
        };
        match self.options.area {
            Area::All => side_changed,
            Area::ChangedFiles => side_changed || tree_changed,
            Area::ChangedLines => left_changed || right_changed || tree_changed,
        }
    }

    fn result_mode(&self, preferred: Mode) -> Mode {
        if self.base && (preferred != Mode::Compare || self.options.area != Area::ChangedLines) {
            Mode::Previous
        } else if preferred == Mode::Previous {
            Mode::Current
        } else {
            preferred
        }
    }
}

// A refreshed list can gain files or matches above the selected one.
// Prefer the same line of text even if its line number has moved.
fn locate(hit: &Hit, hits: &[Hit]) -> Option<usize> {
    hits.iter()
        .enumerate()
        .filter(|(_, h)| h.path == hit.path && h.base == hit.base)
        .min_by_key(|(_, h)| {
            (
                h.preview != hit.preview,
                h.line.unwrap_or(0).abs_diff(hit.line.unwrap_or(0)),
            )
        })
        .map(|(i, _)| i)
}

impl Review {
    fn lookup_mode(&self) -> Mode {
        // Keep deletions discoverable from Changes, even after opening
        // an unchanged file. Only an explicit previous view uses old paths.
        if self.filter.all {
            Mode::Current
        } else if self.file_mode == Mode::Previous {
            Mode::Previous
        } else {
            Mode::Compare
        }
    }

    // The navigation stacks already have paths, view choices and positions.
    // Keep comparisons and files on disk separate, even at the same path.
    fn recent_files(&self) -> impl Iterator<Item = &Visit> {
        self.visits().filter(|v| {
            v.hit.disk == self.disk_list()
                && self
                    .current
                    .as_ref()
                    .is_none_or(|h| h.disk != v.hit.disk || h.path != v.hit.path)
        })
    }
}

impl App {
    pub(super) fn navigate_symbol(
        &mut self,
        ctx: &Context,
        pos: crate::lsp::Position,
        target: crate::lsp::Target,
    ) {
        let disk = self.review.disk();
        let Some(s) = self.review.files(disk) else {
            return;
        };
        self.close();
        if target == crate::lsp::Target::References {
            self.dialog = Some(Dialog::Content);
            self.query.clone_from(&pos.word);
            self.focus = true;
            self.chosen = 0;
            self.searching = true;
            self.review.search = Search {
                base: pos.base,
                disk,
                options: crate::search::Options::WORD,
                origin: Origin::References,
                ..Default::default()
            };
        } else {
            self.lookup = Some(Lookup {
                word: pos.word.clone(),
                since: Instant::now(),
                message: None,
            });
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        self.jobs.navigate(s, pos, target);
    }

    pub(super) fn search_folder(&mut self, path: String) {
        let disk = self.review.disk_list();
        let saved = &mut self.review.search;
        saved.invalidate();
        saved.disk = disk;
        saved.options.folder = format!("{path}/");
        self.dialog(Dialog::Content);
    }

    pub(super) fn restore_search(&mut self) {
        let r = &mut self.review;
        let seed = match (&r.doc, &r.view.selection) {
            (Some(Ok(Document::Text(t))), Some(s))
                if s.head_page == t.page
                    && s.single_line()
                    && s.head.1.abs_diff(s.anchor.1) <= 512 =>
            {
                let rows = r.view.rows(t);
                let base = s.pane.map_or_else(
                    || rows.get(s.head.0).is_some_and(|row| row.b.is_none()),
                    |side| side == 0,
                );
                Some((s.text(t, rows), base))
            }
            _ => None,
        };
        let disk = r.disk_list();
        let saved = &mut r.search;
        if saved.disk != disk {
            saved.disk = disk;
            saved.options.area = Area::All;
            saved.options.folder.clear();
            saved.invalidate();
        }
        self.query = std::mem::take(&mut saved.query);
        self.hits = std::mem::take(&mut saved.hits);
        self.chosen = saved.chosen;
        if let Some((text, base)) = seed {
            let base = base && !disk && !r.location.snapshot_only();
            if text != self.query || base != saved.base {
                self.query = text;
                saved.options.kind = Kind::Literal;
                saved.base = base;
                self.hits.clear();
            }
        } else if self.hits.is_empty() {
            saved.base = !r.filter.all && r.view.mode == Mode::Previous;
        }
        if self.hits.is_empty() {
            self.search_after(Duration::ZERO);
        }
    }

    pub(super) fn search(&mut self) {
        self.search_after(Duration::from_millis(65));
    }

    pub(super) fn search_after(&mut self, delay: Duration) {
        self.chosen = 0;
        self.picker_keys = ListKeys::default();
        self.hits.clear();
        if self.dialog == Some(Dialog::Content) {
            self.review.search.origin = Origin::Search;
            self.review.search.active = None;
        }
        self.refresh_picker(delay);
    }

    pub(super) fn refresh_picker(&mut self, delay: Duration) {
        let disk = if self.dialog == Some(Dialog::Content) {
            // A file change must never convert semantic references to a
            // text search for every identifier with the same spelling.
            if self.review.search.origin != Origin::Search {
                return;
            }
            self.review.search.disk
        } else {
            self.review.disk_list()
        };
        let Some(files) = self.review.files(disk) else {
            return;
        };
        self.search_error.clear();
        self.jobs.cancel();
        self.searching = false;
        let q = if self.dialog == Some(Dialog::Paths) {
            let mode = self.review.lookup_mode();
            if let ("", Some(line), column) = search::location(&self.query)
                && let Some(file) = &self.review.current
            {
                self.hits = vec![Hit {
                    line: Some(line),
                    column,
                    base: self.review.view.mode == Mode::Previous,
                    disk: file.disk,
                    ..Hit::file(self.display_path(&file.path))
                }];
                return;
            }
            let mut recent = vec![];
            if self.query.is_empty() {
                let mut seen = std::collections::HashSet::new();
                recent.extend(
                    self.review
                        .recent_files()
                        .filter(|v| seen.insert(&v.hit.path))
                        .take(20)
                        .map(|v| v.hit.path.clone()),
                );
            }
            Query::Paths(self.query.clone(), mode, recent, self.disk_names.clone())
        } else {
            let search = &self.review.search;
            if self.query.trim().is_empty() {
                return;
            }
            Query::Content(
                self.query.clone(),
                search.options.clone(),
                search.base,
                Instant::now() + delay,
            )
        };
        self.searching = true;
        self.jobs.search(files, q);
    }

    pub(super) fn results(&mut self, ctx: &Context, hits: Vec<Hit>) {
        if let Some(selected) = self.hits.get(self.chosen) {
            if self.dialog == Some(Dialog::Content) {
                let active = &mut self.review.search.active;
                *active = active
                    .and_then(|i| self.hits.get(i))
                    .and_then(|h| locate(h, &hits));
            }
            if let Some(next) = locate(selected, &hits) {
                if self.dialog == Some(Dialog::Content) && hits[next].preview != selected.preview {
                    self.picker_keys.cancel_open(ctx);
                }
                self.picker_keys.reveal |= next != self.chosen;
                self.chosen = next;
            } else {
                self.picker_keys.cancel_open(ctx);
            }
        }
        self.hits = hits;
    }

    pub(super) fn refresh_results(&mut self, paths: bool, text: bool) {
        if text && self.dialog != Some(Dialog::Content) {
            self.review.search.invalidate();
        }
        match self.dialog {
            Some(Dialog::Paths) if paths => self.disk_names = Default::default(),
            Some(Dialog::Content) if text => {}
            _ => return,
        }
        self.refresh_picker(Duration::from_millis(65));
    }

    pub(super) fn open_result(&mut self, index: usize) {
        let Some(hit) = self.hits.get(index).cloned() else {
            return;
        };
        self.chosen = index;
        if self.dialog == Some(Dialog::Paths) && !hit.preview.is_empty() {
            let recent = self
                .review
                .recent_files()
                .find(|v| v.hit.path == hit.path)
                .cloned();
            if let Some(mut visit) = recent {
                visit.hit.line = None;
                if let Some(current) = self.review.visit() {
                    self.review.remember(current);
                }
                self.restore(visit);
                return;
            }
        }
        let mode = if self.dialog == Some(Dialog::Content) {
            self.review.search.active = Some(index);
            self.review.search.result_mode(self.preferred_mode)
        } else if hit.base {
            Mode::Previous
        } else {
            self.list_mode()
        };
        self.open(hit, mode);
    }

    pub(super) fn step_result(&mut self, back: bool) {
        let saved = &mut self.review.search;
        let count = saved.hits.len();
        if count == 0 {
            self.dialog(Dialog::Content);
            return;
        }
        let index = match saved.active {
            Some(i) if back => (i + count - 1) % count,
            Some(i) => (i + 1) % count,
            None if back => count - 1,
            None => 0,
        };
        saved.active = Some(index);
        saved.chosen = index;
        let hit = saved.hits[index].clone();
        let message = format!(
            "{}   ·   Result {} of {count}   ·   F4 next   Shift+F4 previous",
            short(&saved.query, 52),
            index + 1
        );
        let mode = saved.result_mode(self.preferred_mode);
        self.open(hit, mode);
        self.lookup = Some(Lookup {
            word: String::new(),
            message: Some(message),
            since: Instant::now(),
        });
    }

    fn search_scope(&mut self, ui: &mut Ui) -> bool {
        let [before, after] = self.review.side_labels();
        let snapshot = self.review.location.snapshot_only();
        let live = !self.review.snapshot();
        let state = &mut self.review.search;
        if state.origin == Origin::References {
            ui.label(label(
                if self.searching {
                    "Looking up symbol…"
                } else {
                    "Language server · includes declarations"
                },
                DIM,
            ));
            return button(ui, "Search as text", false).clicked();
        }
        let source = if state.disk {
            "On disk"
        } else if state.base {
            before
        } else {
            after
        };
        if state.origin == Origin::Words {
            ui.label(label(format!("{source} · Whole words"), DIM));
            return button(ui, "Search as text", false).clicked();
        }
        if state.disk || snapshot {
            ui.label(label(source, DIM));
            return false;
        }
        let was = (state.options.area, state.base);
        let all = if !state.base && live {
            "Project files"
        } else {
            "Entire revision"
        };
        let lines = if state.base {
            "Removed lines"
        } else {
            "Added lines"
        };
        let area = &mut state.options.area;
        let active = match area {
            Area::All => all,
            Area::ChangedFiles => "Changed files",
            Area::ChangedLines => lines,
        };
        ComboBox::from_id_salt("search-area")
            .selected_text(active)
            .width(140.)
            .show_ui(ui, |ui| {
                let item = ui.selectable_value(area, Area::All, all);
                if live && !state.base {
                    item.on_hover_text("Tracked and untracked files. Use All files in the sidebar to include ignored files.");
                }
                ui.selectable_value(area, Area::ChangedFiles, "Changed files");
                ui.selectable_value(area, Area::ChangedLines, lines);
            });
        ui.separator();
        ui.selectable_value(&mut state.base, false, after);
        ui.selectable_value(&mut state.base, true, before);
        was != (*area, state.base)
    }

    fn search_options(&mut self, ui: &mut Ui) -> bool {
        let state = &mut self.review.search;
        let options = &mut state.options;
        let mut changed = false;
        for (flag, icon, name) in [
            (&mut options.case, Icon::CaseSensitive, "Match case"),
            (&mut options.word, Icon::WholeWord, "Match whole words"),
        ] {
            if self
                .icons
                .button(ui, icon, "", *flag)
                .on_hover_text(name)
                .clicked()
            {
                *flag ^= true;
                changed = true;
            }
        }
        let kind = &mut options.kind;
        let title = match kind {
            Kind::Fuzzy => "Fuzzy",
            Kind::Regex => "Regex",
            _ => "Plain text",
        };
        ComboBox::from_id_salt("search-kind")
            .selected_text(title)
            .width(106.)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(kind, Kind::Literal, "Plain text")
                    .changed();
                changed |= ui
                    .selectable_value(kind, Kind::Regex, "Regex")
                    .on_hover_text(if state.disk {
                        "Regular expression"
                    } else {
                        "Git extended regular expression"
                    })
                    .changed();
                changed |= ui.selectable_value(kind, Kind::Fuzzy, "Fuzzy").changed();
            });
        changed
    }

    fn picker_input(&mut self, ui: &mut Ui, d: Dialog, mut changed: bool) -> bool {
        let hint = match d {
            Dialog::Paths => "File name or path, optionally :line or :line:column",
            Dialog::Commands => "Action or keyboard shortcut",
            Dialog::Trees => "Filter by local branch or worktree path",
            Dialog::Symbols => "Symbol name, kind or container",
            _ if self.review.search.disk => {
                "Search this folder, including ignored and hidden files"
            }
            _ => "Search for text",
        };
        let options = d == Dialog::Content && self.review.search.origin == Origin::Search;
        let mut reset = std::mem::take(&mut self.focus);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            let room = ui.available_width() - if options { 190. } else { 0. };
            let edit = query_field(&mut self.query)
                .desired_width(room)
                .hint_text(hint);
            let field = search_field(ui, edit, reset);
            if options {
                changed |= self.search_options(ui);
            }
            if changed {
                field.request_focus();
            }
            if field.changed() || changed {
                self.picker_keys = ListKeys::default();
                reset = true;
                self.chosen = 0;
                match d {
                    Dialog::Content
                        if changed
                            || ui.input(|i| {
                                i.events
                                    .iter()
                                    .any(|e| matches!(e, eframe::egui::Event::Paste(_)))
                            }) =>
                    {
                        self.search_after(Duration::ZERO)
                    }
                    Dialog::Paths | Dialog::Content => self.search(),
                    Dialog::Symbols => self.outline.filter(&self.query),
                    _ => {}
                }
            }
        });
        reset
    }

    fn path_row(&self, ui: &Ui, response: &Response, ink: &RowInk, hit: &Hit, path: &str) {
        let r = response.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        self.icons
            .file(&p, &hit.path, r.left_center() + vec2(19., 0.), ink.dim);
        let mut end = r.right() - 12.;
        let change = hit.change(self.review.s.as_deref());
        let renamed;
        let tag = match change {
            _ if !hit.preview.is_empty() => &hit.preview,
            Some(c)
                if let Some(old) = c.old.as_deref()
                    && !self.review.filter.all =>
            {
                renamed = format!("From {}", fit(ui, old, r.width() * 0.32));
                &renamed
            }
            Some(c) if !self.review.filter.all => sidebar::change_name(c.status()),
            _ => "",
        };
        if !tag.is_empty() {
            end = p
                .text(
                    pos2(end, r.center().y),
                    Align2::RIGHT_CENTER,
                    tag,
                    FontId::proportional(12.),
                    ink.dim,
                )
                .left()
                - 12.;
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let start = r.left_center() + vec2(36., 0.);
        let name = p.text(
            start,
            Align2::LEFT_CENTER,
            fit(ui, name, end - start.x),
            FontId::proportional(13.),
            ink.fg,
        );
        let room = end - name.right() - 12.;
        if !dir.is_empty() && room > 16. {
            p.text(
                name.right_center() + vec2(12., 0.),
                Align2::LEFT_CENTER,
                fit(ui, dir, room),
                FontId::proportional(13.),
                ink.dim,
            );
        }
        if response.hovered() {
            if let Some(old) = change.and_then(|c| c.old.as_deref()) {
                response.clone().on_hover_text(format!("{old}  →  {path}"));
            } else if measure(ui, path) + 10. > end - start.x {
                response.clone().on_hover_text(path);
            }
        }
    }

    pub(super) fn modal(&mut self, ctx: &Context, d: Dialog) {
        if d == Dialog::Checkout {
            return self.checkout_picker(ctx);
        }
        if d == Dialog::Server {
            return self.server_picker(ctx);
        }
        if d == Dialog::Log {
            self.log_picker(ctx);
            return;
        }
        if d == Dialog::Scopes {
            self.scope_picker(ctx);
            return;
        }
        if d == Dialog::Line {
            self.line_picker(ctx);
            return;
        }
        if d == Dialog::Viewer {
            self.viewer_picker(ctx);
            return;
        }
        if let Dialog::Revisions(pick) = d {
            self.revision_picker(ctx, pick);
            return;
        }
        let mut pick = None;
        let mut switch = None;
        let mut branch = None;
        let mut command = None;
        let id = Id::unique("chooser").with(d);
        let palette = d == Dialog::Commands;
        let definitions = d == Dialog::Definition;
        let symbols = d == Dialog::Symbols;
        let contents = |ui: &mut Ui| {
            let width = (ctx.content_rect().width() - 90.)
                .clamp(360., if definitions { 480. } else { 700. });
            ui.set_width(width);
            let title = match d {
                Dialog::Revisions(_) => unreachable!(),
                Dialog::Commands => "Commands and shortcuts",
                Dialog::Trees => "Worktrees and local branches",
                Dialog::Scopes | Dialog::Log | Dialog::Server | Dialog::Checkout => unreachable!(),
                Dialog::Paths => "Go to file",
                Dialog::Content => match self.review.search.origin {
                    Origin::References => "Find references",
                    Origin::Words => "Word matches",
                    _ => "Search in files",
                },
                Dialog::Definition => "Go to definition",
                Dialog::Symbols => "Go to symbol",
                Dialog::Line | Dialog::Viewer => unreachable!(),
            };
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.set_min_height(27.);
                ui.label(RichText::new(title).size(17.).strong());
                // Keep widget IDs stable if a reply arrives while a menu is open.
                let (_, pending) = ui.allocate_space(Vec2::splat(14.));
                if self.searching {
                    Spinner::new().size(14.).paint_at(ui, pending);
                }
                if d == Dialog::Content {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        changed = self.search_scope(ui);
                    });
                }
                if d == Dialog::Paths {
                    let source = if self.review.disk_list() {
                        "On disk"
                    } else if self.review.lookup_mode() == Mode::Previous {
                        self.review.side_labels()[0]
                    } else if self.review.filter.all {
                        self.review.side_labels()[1]
                    } else {
                        ""
                    };
                    if !source.is_empty() {
                        ui.label(label(source, DIM));
                    }
                }
                if symbols {
                    if self.review.view.mode == Mode::Compare {
                        let was = self.go_base;
                        ui.selectable_value(&mut self.go_base, true, self.review.side_labels()[0]);
                        ui.selectable_value(&mut self.go_base, false, self.review.side_labels()[1]);
                        if was != self.go_base {
                            self.load_outline();
                            self.focus = true;
                        }
                    }
                    if self.outline.local {
                        ui.label(label("From syntax", DIM))
                            .on_hover_text("Inferred from the text of this version");
                    }
                }
                if d == Dialog::Definition {
                    ui.label(label(&self.query, ACCENT));
                }
            });
            if d == Dialog::Content && !self.review.search.options.folder.is_empty() {
                ui.horizontal(|ui| {
                    let folder = &mut self.review.search.options.folder;
                    let name = fit(ui, folder, width - 58.);
                    if self
                        .icons
                        .button(ui, Icon::X, &name, true)
                        .on_hover_text(format!("{folder}\nRemove folder restriction"))
                        .clicked()
                    {
                        folder.clear();
                        changed = true;
                    }
                });
            }
            ui.add_space(6.);
            let reset = d != Dialog::Definition && self.picker_input(ui, d, changed);
            let query = self.query.to_lowercase();
            let matching: Vec<_> = self
                .checkouts
                .trees
                .iter()
                .filter(|w| {
                    query.is_empty()
                        || format!("{} {}", w.branch, w.root.display())
                            .to_lowercase()
                            .contains(&query)
                })
                .collect();
            let branches: Vec<_> = self
                .checkouts
                .branches
                .iter()
                .filter(|(name, _)| query.is_empty() || name.to_lowercase().contains(&query))
                .collect();
            if d == Dialog::Trees && (reset || self.picker_keys.enter) {
                self.chosen = matching
                    .iter()
                    .position(|w| w.branch == self.query)
                    .or_else(|| {
                        branches
                            .iter()
                            .position(|(name, _)| *name == self.query)
                            .map(|i| i + matching.len())
                    })
                    .unwrap_or(0);
            }
            let commands = if palette {
                self.commands(ctx, &query)
            } else {
                vec![]
            };
            let count = if palette {
                commands.len()
            } else if symbols {
                self.outline.len()
            } else if d == Dialog::Trees {
                matching.len() + branches.len()
            } else {
                self.hits.len()
            };
            let height = if palette || d == Dialog::Paths {
                30.
            } else {
                48.
            };
            let room = (ctx.content_rect().height() - list_top(ctx) - 186.)
                .clamp(0., if definitions { 240. } else { 480. });
            let keys = self.picker_keys.read(
                self.searching,
                list_step(ui, (room / height) as usize),
                !Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(Key::Enter)),
            );
            let list_height = height * (room / height).floor().min(count as f32);
            let message = if !self.search_error.is_empty() {
                Some(label(&self.search_error, MINUS))
            } else if symbols && count == 0 && !self.searching && self.query.is_empty() {
                Some(label("No symbols found in this version", DIM))
            } else if count == 0 && !self.searching && !self.query.is_empty() {
                Some(label("No matches", DIM))
            } else {
                None
            };
            // Keep the search field stationary while async results change.
            let list = picker_list(
                ui,
                list_height,
                height,
                count,
                &mut self.chosen,
                reset || keys.enter || keys.reveal,
                keys.step,
            )
            .auto_shrink([false, false])
            .id_salt(("hits", d));
            list.show_rows(ui, height, count, |ui, range| {
                for i in range {
                    let (rect, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
                    let painter = ui.painter().with_clip_rect(rect);
                    let ink = self.foil.row(
                        &painter,
                        Surface::Picker,
                        rect,
                        self.chosen == i,
                        response.hovered(),
                    );
                    let painter = painter.with_clip_rect(rect.shrink2(vec2(8., 0.)));
                    let response = response.on_hover_cursor(CursorIcon::PointingHand);
                    let chosen = response.clicked() || (keys.enter && i == self.chosen);
                    if palette {
                        let (name, shortcut, action) = commands[i];
                        if chosen {
                            command = Some(action);
                        }
                        painter.text(
                            rect.left_center() + vec2(10., 0.),
                            Align2::LEFT_CENTER,
                            name,
                            FontId::proportional(14.),
                            ink.fg,
                        );
                        if let Some(key) = shortcut {
                            painter.text(
                                rect.right_center() - vec2(12., 0.),
                                Align2::RIGHT_CENTER,
                                ctx.format_shortcut(&key),
                                FontId::proportional(13.),
                                ink.dim,
                            );
                        }
                        continue;
                    }
                    let (top, bottom) = if symbols {
                        let sym = self.outline.get(i);
                        if chosen {
                            pick = Some(i);
                        }
                        (
                            sym.name.clone(),
                            format!("Line {}    ·    {}", sym.line + 1, sym.detail),
                        )
                    } else if d == Dialog::Trees {
                        let (icon, verb, top, detail) = if let Some(w) = matching.get(i) {
                            if chosen {
                                switch = Some(w.root.clone());
                            }
                            let current = if Some(w.root.as_path()) == self.review.worktree() {
                                if self.review.location.repository() {
                                    "On disk"
                                } else {
                                    "Current"
                                }
                            } else {
                                "Open"
                            };
                            let name = self
                                .scopes
                                .checked_out(w)
                                .map_or_else(|| w.branch.clone(), Location::label);
                            (
                                Icon::FolderOpen,
                                current,
                                format!("{name}    {}", w.summary),
                                w.root.display().to_string(),
                            )
                        } else {
                            let (name, subject) = branches[i - matching.len()];
                            if chosen {
                                branch = Some(name.clone());
                            }
                            (Icon::GitBranch, "Switch…", name.clone(), subject.clone())
                        };
                        self.icons.paint(
                            &painter,
                            icon,
                            rect.left_center() + vec2(20., 0.),
                            16.,
                            ink.dim,
                        );
                        painter.text(
                            rect.right_center() - vec2(12., 0.),
                            Align2::RIGHT_CENTER,
                            verb,
                            FontId::proportional(12.),
                            ink.dim,
                        );
                        let text = painter.with_clip_rect(rect.with_max_x(rect.right() - 76.));
                        let name_rect = text.text(
                            rect.left_top() + vec2(40., 14.),
                            Align2::LEFT_CENTER,
                            &top,
                            FontId::proportional(14.),
                            ink.fg,
                        );
                        let detail_rect = text.text(
                            rect.left_top() + vec2(40., 34.),
                            Align2::LEFT_CENTER,
                            short(&detail, 84),
                            FontId::proportional(12.),
                            ink.dim,
                        );
                        if detail.chars().count() > 84
                            || name_rect.right().max(detail_rect.right()) > text.clip_rect().right()
                        {
                            response.on_hover_text(format!("{top}\n{detail}"));
                        }
                        continue;
                    } else {
                        let h = &self.hits[i];
                        if chosen {
                            pick = Some(i);
                        }
                        let name = h.location();
                        if d == Dialog::Paths {
                            self.path_row(ui, &response, &ink, h, &name);
                            continue;
                        }
                        (h.preview.clone(), name)
                    };
                    let font = FontId::monospace(13.);
                    let pos = rect.left_top() + vec2(10., 14.);
                    if matches!(d, Dialog::Content | Dialog::Definition)
                        && let mark = &self.hits[i].mark
                        && !mark.is_empty()
                    {
                        let mut job = text::LayoutJob::default();
                        let normal = TextFormat::simple(font, ink.fg);
                        job.append(&top[..mark.start], 0., normal.clone());
                        job.append(
                            &top[mark.clone()],
                            0.,
                            TextFormat {
                                background: ACCENT,
                                color: BG,
                                ..normal.clone()
                            },
                        );
                        job.append(&top[mark.end..], 0., normal);
                        let galley = painter.layout_job(job);
                        painter.galley(pos - vec2(0., galley.size().y / 2.), galley, ink.fg);
                    } else {
                        painter.text(pos, Align2::LEFT_CENTER, top, font, ink.fg);
                    }
                    painter.text(
                        rect.left_top() + vec2(10., 34.),
                        Align2::LEFT_CENTER,
                        short(&bottom, 88),
                        FontId::proportional(12.),
                        ink.dim,
                    );
                }
            });
            if let Some(message) = message {
                ui.add_space(7.);
                ui.add(Label::new(message).wrap());
            } else if count > 0 {
                let limited = (d == Dialog::Content && count == search::LIMIT)
                    || (d == Dialog::Paths && count == 200)
                    || (symbols && self.outline.limited());
                let more = if limited { "+" } else { "" };
                ui.add_space(7.);
                ui.horizontal(|ui| {
                    ui.label(label(format!("{} of {count}{more}", self.chosen + 1), DIM));
                    let help = match d {
                        Dialog::Trees if self.chosen < matching.len() => {
                            "Enter   Open existing worktree"
                        }
                        Dialog::Trees => "Enter   Choose where to switch branches",
                        Dialog::Commands => "Enter   Run",
                        _ => "Enter   Open",
                    };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(label(help, DIM));
                    });
                });
            }
        };
        let modal = if definitions {
            picker_modal(id).backdrop_color(Color32::from_black_alpha(24))
        } else {
            list_modal(ctx, id)
        };
        let close = modal.show(ctx, contents).should_close();
        if close {
            self.close();
        } else if let Some(action) = command {
            self.close();
            self.run(ctx, action);
        } else if let Some(name) = branch {
            self.start_checkout(crate::checkout::Goal::Branch(name), None);
        } else if let Some(path) = switch {
            self.open_worktree(ctx, path);
            // The picker runs after the viewer. Present the selected review
            // in this frame instead of submitting another frame of the old one.
            ctx.request_discard("Switched project");
        } else if let Some(i) = pick {
            if symbols {
                let sym = self.outline.get(i);
                self.seek(self.go_base, sym.line, sym.column);
            } else {
                self.open_result(i)
            }
        }
    }
}
