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

    pub fn refresh(&mut self, old: &Snapshot, next: &Snapshot, tree_changed: bool) {
        if self.disk {
            return;
        }
        let left_changed = old.left != next.left || next.left == crate::git::INDEX;
        let right_changed = matches!(next.right.as_deref(), None | Some(crate::git::INDEX))
            || old.right != next.right;
        let side_changed = if self.base {
            left_changed
        } else {
            right_changed
        };
        if match self.options.area {
            Area::All => side_changed,
            Area::ChangedFiles => side_changed || tree_changed,
            Area::ChangedLines => left_changed || right_changed || tree_changed,
        } {
            self.invalidate();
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

impl Review {
    // The navigation stacks already have paths, view choices and positions.
    // Keep comparisons and files on disk separate, even at the same path.
    fn recent_files(&self) -> impl Iterator<Item = &Visit> {
        self.history
            .iter()
            .rev()
            .chain(self.forward.iter().rev())
            .filter(|v| {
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
                Some(s.text(t, r.view.rows(t)))
            }
            _ => None,
        };
        let disk = r.disk_list();
        let saved = &mut r.search;
        if saved.disk != disk {
            saved.disk = disk;
            saved.options.folder.clear();
            saved.invalidate();
        }
        self.query = std::mem::take(&mut saved.query);
        self.hits = std::mem::take(&mut saved.hits);
        self.chosen = saved.chosen;
        if let Some(text) = seed
            && text != self.query
        {
            self.query = text;
            saved.options.kind = Kind::Literal;
            self.hits.clear();
        }
        if self.hits.is_empty() {
            saved.base = !r.filter.all && r.file_mode == Mode::Previous;
            self.search();
        }
    }

    pub(super) fn search(&mut self) {
        let disk = if self.dialog == Some(Dialog::Content) {
            self.review.search.origin = Origin::Search;
            self.review.search.disk
        } else {
            self.review.disk_list()
        };
        let Some(files) = self.review.files(disk) else {
            return;
        };
        self.chosen = 0;
        self.open_on_result = false;
        self.hits.clear();
        self.search_error.clear();
        self.jobs.cancel();
        self.searching = false;
        let q = if self.dialog == Some(Dialog::Paths) {
            // A deleted file forces its viewer to Previous. It mustn't
            // turn the next file lookup into a search of the old tree.
            let mode = if self.review.filter.all {
                Mode::Current
            } else {
                self.review.file_mode
            };
            if let ("", Some(line), column) = search::location(&self.query)
                && let Some(file) = &self.review.current
            {
                self.hits.push(Hit {
                    line: Some(line),
                    column,
                    base: self.review.view.mode == Mode::Previous,
                    disk: file.disk,
                    ..Hit::file(self.display_path(&file.path))
                });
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
            Query::Paths(self.query.clone(), mode, recent)
        } else {
            let search = &mut self.review.search;
            search.active = None;
            if self.query.trim().is_empty() {
                return;
            }
            Query::Content(self.query.clone(), search.options.clone(), search.base)
        };
        self.searching = true;
        self.jobs.search(files, q);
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
            if let Some(visit) = recent {
                if let Some(current) = self.visit() {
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

    fn search_controls(&mut self, ui: &mut Ui) {
        let [before_label, after_label] = self.review.side_labels();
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
            if button(ui, "Search as text", false).clicked() {
                self.search();
                self.focus = true;
            }
            return;
        }
        if state.origin == Origin::Words {
            let source = if state.disk {
                "On disk"
            } else if state.base {
                before_label
            } else {
                after_label
            };
            ui.label(label(format!("{source} · Exact text, whole words"), DIM));
            if button(ui, "Search options", false).clicked() {
                state.origin = Origin::Search;
            }
            return;
        }
        let options = &mut state.options;
        let flags = |o: &search::Options| (o.kind, o.case, o.word, o.area);
        let before = (flags(options), state.base);
        ui.add_space(6.);
        if state.disk {
            ui.label(label("On disk", ACCENT))
                .on_hover_text("Search this folder, including hidden and ignored files");
        } else {
            ui.selectable_value(&mut state.base, true, before_label);
            ui.selectable_value(&mut state.base, false, after_label);
        }
        ui.separator();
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
            }
        }
        if self
            .icons
            .button(ui, Icon::Regex, "", options.kind == Kind::Regex)
            .on_hover_text(if state.disk {
                "Regular expression"
            } else {
                "Git extended regular expression"
            })
            .clicked()
        {
            options.kind = if options.kind == Kind::Regex {
                Kind::Literal
            } else {
                Kind::Regex
            };
        }
        if button(ui, "Fuzzy", options.kind == Kind::Fuzzy).clicked() {
            options.kind = if options.kind == Kind::Fuzzy {
                Kind::Literal
            } else {
                Kind::Fuzzy
            };
        }
        if !state.disk {
            ui.separator();
            let lines = if state.base {
                "Removed lines"
            } else {
                "Added lines"
            };
            for (area, title) in [
                (Area::ChangedFiles, "Changed files"),
                (Area::ChangedLines, lines),
            ] {
                let active = options.area == area;
                if ui.selectable_label(active, title).clicked() {
                    options.area = if active { Area::All } else { area };
                }
            }
        }
        if before != (flags(options), state.base) {
            self.focus = true;
            self.search();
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
        let deferred = !self.searching && std::mem::take(&mut self.open_on_result);
        let enter = ctx.input(|i| i.key_pressed(Key::Enter)) || deferred;
        let id = Id::unique("chooser").with(d);
        let search = matches!(d, Dialog::Paths | Dialog::Content);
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
                Dialog::Paths if self.review.disk_list() => "Go to file on disk",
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
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(17.).strong());

                if d == Dialog::Content {
                    self.search_controls(ui);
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
                if self.searching {
                    ui.spinner();
                }
            });
            if d == Dialog::Content && !self.review.search.options.folder.is_empty() {
                ui.horizontal(|ui| {
                    let folder = &mut self.review.search.options.folder;
                    let name = short(folder, (width / 9.) as usize);
                    if self
                        .icons
                        .button(ui, Icon::X, &name, true)
                        .on_hover_text(format!("{folder}\nRemove folder restriction"))
                        .clicked()
                    {
                        folder.clear();
                        self.search();
                        self.focus = true;
                    }
                });
            }
            ui.add_space(6.);
            let mut reset = self.focus;
            if d != Dialog::Definition {
                let hint = match d {
                    Dialog::Paths => "File name or path, optionally :line or :line:column",
                    Dialog::Commands => "Type to filter actions",
                    Dialog::Trees => "Filter by local branch or worktree path",
                    Dialog::Symbols => "Symbol name, kind or container",
                    _ if self.review.disk_list() => {
                        "Search this folder, including ignored and hidden files"
                    }
                    _ => "Search this revision",
                };
                let mut field = TextEdit::singleline(&mut self.query)
                    .desired_width(width)
                    .hint_text(hint)
                    .margin(8)
                    .show(ui);
                if std::mem::take(&mut self.focus) {
                    field.response.request_focus();
                    field
                        .state
                        .cursor
                        .set_char_range(Some(text::CCursorRange::select_all(&field.galley)));
                    field.state.store(ui.ctx(), field.response.id);
                }
                if field.response.changed() {
                    reset = true;
                    self.chosen = 0;
                    if search {
                        self.search();
                    } else if symbols {
                        self.outline.filter(&self.query);
                    }
                }
            }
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
            if d == Dialog::Trees
                && (reset || deferred)
                && let Some(i) = branches.iter().position(|(name, _)| *name == self.query)
            {
                self.chosen = matching.len() + i;
            }
            let commands = if palette {
                self.commands(&query)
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
            if self.searching && enter {
                self.open_on_result = true;
            }
            let height = if palette || d == Dialog::Paths {
                30.
            } else {
                48.
            };
            let list_height = (ctx.content_rect().height() - 225.)
                .clamp(0., if definitions { 240. } else { 480. });
            let message = if !self.search_error.is_empty() {
                Some(label(&self.search_error, MINUS))
            } else if symbols && count == 0 && !self.searching && self.query.is_empty() {
                Some(label("No symbols found in this version", DIM))
            } else if count == 0 && !self.searching && !self.query.is_empty() {
                Some(label("No matches", DIM))
            } else {
                None
            };
            if !search
                && !symbols
                && !palette
                && let Some(message) = &message
            {
                ui.label(message.clone());
            }
            // Keep the search field stationary while async results change.
            let list = picker_list(
                ui,
                list_height,
                height,
                count,
                &mut self.chosen,
                reset || enter,
            )
            .auto_shrink([true, !search && !palette && !symbols])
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
                    let chosen = response.clicked() || (enter && i == self.chosen);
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
                        let response = response.on_hover_cursor(CursorIcon::PointingHand);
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
                        let name = if let Some(n) = h.line {
                            if h.column > 0 {
                                format!("{}:{}:{}", h.path, n + 1, h.column + 1)
                            } else {
                                format!("{}:{}", h.path, n + 1)
                            }
                        } else {
                            h.path.clone()
                        };
                        if d == Dialog::Paths {
                            let mut w = width - 18.;
                            if !h.preview.is_empty() {
                                painter.text(
                                    rect.right_center() - vec2(12., 0.),
                                    Align2::RIGHT_CENTER,
                                    &h.preview,
                                    FontId::proportional(12.),
                                    ink.dim,
                                );
                                w -= 60.;
                            }
                            (short(&name, (w / 8.6) as usize), String::new())
                        } else {
                            (h.preview.clone(), name)
                        }
                    };
                    let font = FontId::monospace(13.);
                    let pos =
                        rect.left_top() + vec2(10., if d == Dialog::Paths { 15. } else { 14. });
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
            if search || symbols || palette || count > 0 {
                ui.add_space(7.);
                let status = if d == Dialog::Trees && count > 0 {
                    label(
                        if self.chosen < matching.len() {
                            "Enter   Open worktree without changing any files"
                        } else {
                            "Enter   Choose a worktree before switching branches"
                        },
                        DIM,
                    )
                } else if count > 0 {
                    label(
                        format!(
                            "{} of {}{}      Up / Down   Navigate       Enter   Open       Esc   Close{}",
                            self.chosen + 1,
                            count,
                            if (d == Dialog::Content && count == search::LIMIT)
                                || (d == Dialog::Paths && count == 200)
                                || (symbols && self.outline.limited())
                            {
                                "+"
                            } else {
                                ""
                            },
                            if d == Dialog::Content {
                                "       F4   Next result"
                            } else {
                                ""
                            }
                        ),
                        DIM,
                    )
                } else {
                    message.unwrap_or_else(|| label("Esc   Close", DIM))
                };
                ui.add(Label::new(status).truncate());
            }
        };
        let modal = picker_modal(id);
        let modal = if definitions {
            modal.backdrop_color(Color32::from_black_alpha(24))
        } else {
            modal
        };
        let close = modal.show(ctx, contents).should_close();
        if let Some(action) = command {
            self.close();
            self.run(ctx, action);
        } else if let Some(name) = branch {
            self.start_checkout(crate::checkout::Goal::Branch(name));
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
        } else if close {
            self.close();
        }
    }
}
