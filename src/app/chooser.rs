use super::results::List;
use super::*;
use crate::{
    find::Toggle,
    search::{self, Area, Kind},
};

enum Choice {
    Result(usize),
    Command(commands::Action),
    Worktree(PathBuf),
    Branch(String),
    Switch(String),
    // Search the text for this, on the older side if set.
    Text(String, bool),
}

fn query_id(d: Dialog) -> Id {
    Id::unique("query").with(d)
}

impl App {
    fn search_place(&mut self, ui: &mut Ui) -> bool {
        let [before, after] =
            session::side_labels(&self.session.location, self.session.s.as_deref());
        let snapshot = self.session.snapshot_only();
        let live = !self.session.snapshot();
        let in_git = self.session.in_git();
        let state = &mut self.session.search;
        let source = if state.disk {
            "On disk"
        } else if state.base {
            before
        } else {
            after
        };
        if state.named() {
            let about = match state.origin {
                Origin::Words => &format!("{source} · Whole words"),
                _ if self.picker.searching && state.uses.is_none() => "Looking up symbol…",
                _ => "Language server",
            };
            ui.label(label(about, DIM));
            return button(ui, "Search as text", false).clicked();
        }
        if state.disk || snapshot {
            ui.label(label(source, DIM));
            return false;
        }
        let was = (state.options.area, state.base);
        let all = if live && (!state.base || !in_git) {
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
            .width((ui.available_width() * 0.36).min(140.))
            .show_ui(ui, |ui| {
                let item = menu_value(ui, area, Area::All, all);
                if live && !state.base {
                    item.on_hover_text("Tracked and untracked files. Use All files in the sidebar to include ignored files.");
                }
                menu_value(ui, area, Area::ChangedFiles, "Changed files");
                menu_value(ui, area, Area::ChangedLines, lines);
            });
        ui.separator();
        ui.selectable_value(&mut state.base, false, after);
        ui.selectable_value(&mut state.base, true, before);
        was != (*area, state.base)
    }

    fn search_options(&mut self, ui: &mut Ui) -> bool {
        let state = &mut self.session.search;
        let options = &mut state.options;
        let mut changed = false;
        for (on, toggle) in [
            (&mut options.case, Toggle::CASE),
            (&mut options.word, Toggle::WORD),
        ] {
            changed |= toggle.typed(ui, on);
            changed |= toggle.show(ui, &self.icons, on);
        }
        let kind = &mut options.kind;
        if ui.input_mut(|i| keys::consume(i, keys::REGEX)) {
            *kind = match kind {
                Kind::Regex => Kind::Literal,
                _ => Kind::Regex,
            };
            changed = true;
        }
        let title = match kind {
            Kind::Fuzzy => "Fuzzy",
            Kind::Regex => "Regex",
            _ => "Plain text",
        };
        ComboBox::from_id_salt("search-kind")
            .selected_text(title)
            .width(106.)
            .show_ui(ui, |ui| {
                let key = label(ui.ctx().format_shortcut(&keys::REGEX), DIM);
                changed |= menu_value(ui, kind, Kind::Literal, "Plain text").changed();
                changed |=
                    menu_value(ui, kind, Kind::Regex, ("Regex", Atom::grow(), key)).changed();
                changed |= menu_value(ui, kind, Kind::Fuzzy, "Fuzzy").changed();
            });
        changed
    }

    fn picker_input(&mut self, ui: &mut Ui, d: Dialog, mut changed: bool) -> bool {
        let hint = match d {
            Dialog::Paths => "File name, path:line or the name of a function or type",
            Dialog::Commands => "Action or keyboard shortcut",
            Dialog::Trees => "Branch, commit subject or worktree path",
            Dialog::Symbols => "Symbol name, kind or container",
            Dialog::Uses => "Narrow by function, path or code",
            _ if self.session.search.disk => {
                "Search this folder, including ignored and hidden files"
            }
            _ => "Search for text",
        };
        let options = d == Dialog::Content;
        let mut reset = std::mem::take(&mut self.picker.focus);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            let room = ui.available_width() - if options { 190. } else { 0. };
            // The rows above come and go without taking the focus along.
            let edit = query_field(&mut self.list_mut().query)
                .id(query_id(d))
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
                self.picker.keys = ListKeys::default();
                reset = true;
                self.list_mut().chosen = 0;
                match d {
                    Dialog::Uses if self.session.search.uses.is_some() => self.filter_uses(),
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
                    Dialog::Paths | Dialog::Content | Dialog::Uses => self.search(),
                    Dialog::Symbols => {
                        self.picker.outline.filter(&self.picker.list.query);
                        self.choose_symbol_here();
                    }
                    _ => {}
                }
            }
        });
        reset
    }

    fn result_tag(&self, hit: &Hit, row: usize, d: Dialog) -> String {
        let search = &self.session.search;
        let change = hit.result_change(self.session.s.as_deref());
        // The change can reach a file and still have missed this use of it.
        if d == Dialog::Uses && search.uses.as_ref().is_some_and(|u| u.touched(row)) {
            let added = change.is_some_and(|c| c.kind == 'A');
            return sidebar::change_name(if added { 'A' } else { 'M' }).to_owned();
        }
        if hit.lines == 0 {
            // A place in a file that differs from the version being read.
            let disk = match d {
                Dialog::Uses => search.disk,
                // The title says where all of them are.
                Dialog::Content => hit.disk,
                _ => self.session.current.as_ref().is_some_and(|h| h.disk),
            };
            let apart = hit.disk && !disk;
            return if apart { "On disk" } else { "" }.to_owned();
        }
        let mut tag = change
            .map(|c| sidebar::change_name(c.status()).to_owned())
            .unwrap_or_default();
        if hit.lines > 1 {
            if !tag.is_empty() {
                tag.push_str("  ·  ");
            }
            let more = if hit.lines > search::LIMIT { "+" } else { "" };
            tag.push_str(&format!("{}{more} lines", hit.lines.min(search::LIMIT)));
        }
        tag
    }

    fn definition_row(&self, ui: &Ui, response: &Response, ink: &RowInk, hit: &Hit) {
        let r = response.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        let icon = r.left_center() + vec2(19., 0.);
        self.icons.file(&p, &hit.path, icon, ink.dim);
        let line = hit.line.map_or(0, |n| n + 1);
        let place = format!("{}:{line}", hit.path);
        let shown = fit_at(ui, &place, r.width() * 0.45, 12.);
        let clipped = shown != place;
        let end = p.text(
            r.right_center() - vec2(12., 0.),
            Align2::RIGHT_CENTER,
            shown,
            FontId::proportional(12.),
            ink.dim,
        );
        let code = r.with_min_x(r.left() + 36.).with_max_x(end.left() - 12.);
        code_line(ui, &p, code, hit, ink.fg);
        if clipped && self.hover_rows && response.hovered() {
            response.clone().on_hover_text(place);
        }
    }

    fn path_row(&self, ui: &Ui, response: &Response, ink: &RowInk, hit: &Hit, path: &str) {
        let r = response.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        let mut end = r.right() - 12.;
        let change = hit.change(self.session.s.as_deref());
        let renamed;
        let tag = match change {
            _ if !hit.preview.is_empty() => &hit.preview,
            Some(c) if let Some(old) = c.old.as_deref() => {
                renamed = format!("From {}", fit(ui, old, r.width() * 0.32));
                &renamed
            }
            Some(c) => sidebar::change_name(c.status()),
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
        let clipped = path_label(
            ui,
            &self.icons,
            r.with_max_x(end),
            path,
            change,
            ink,
            hit.ignored,
        );
        if self.hover_rows && response.hovered() {
            if let Some(old) = change.and_then(|c| c.old.as_deref()) {
                response.clone().on_hover_text(format!("{old}  →  {path}"));
            } else if clipped {
                response.clone().on_hover_text(path);
            }
        }
    }

    pub(super) fn modal(&mut self, ctx: &Context, d: Dialog) {
        let title = match d {
            Dialog::Checkout => return self.checkout_picker(ctx),
            Dialog::Server => return self.server_picker(ctx),
            Dialog::Log => return self.log_picker(ctx),
            Dialog::Places => return self.place_picker(ctx),
            Dialog::Line => return self.line_picker(ctx),
            Dialog::Viewer => return self.viewer_picker(ctx),
            Dialog::Revisions(pick) => return self.revision_picker(ctx, pick),
            Dialog::Commands => "Commands and shortcuts",
            Dialog::Trees => "Worktrees and local branches",
            Dialog::Paths => "Go to file",
            Dialog::Content => "Search in files",
            Dialog::Uses if self.session.search.origin == Origin::Words => "Word matches",
            Dialog::Uses => "Uses of",
            Dialog::Definition(Origin::Words) => "Possible definitions of",
            Dialog::Definition(_) => "Definitions of",
            Dialog::Symbols => "Go to symbol",
        };
        if d == Dialog::Symbols {
            self.take_symbols(ctx);
        }
        let mut pick = None;
        let switch_key = d == Dialog::Trees
            && !self.picker.searching
            && ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter));
        let id = Id::unique("chooser").with(d);
        let palette = d == Dialog::Commands;
        let definitions = matches!(d, Dialog::Definition(_));
        let symbols = d == Dialog::Symbols;
        let uses = d == Dialog::Uses;
        let searches = uses || d == Dialog::Content;
        let contents = |ui: &mut Ui| {
            let width = picker_width(ctx, if definitions { 480. } else { 700. });
            ui.set_width(width);
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.set_min_height(27.);
                // The title takes the room that the controls leave.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if searches {
                        changed = self.search_place(ui);
                    }
                    // A preview has the headings of both versions on one page.
                    if symbols
                        && self.session.view.mode == Mode::Compare
                        && matches!(self.session.doc, Some(Document::Text(_)))
                    {
                        let was = self.picker.base;
                        let [before, after] = self.session.side_labels();
                        ui.selectable_value(&mut self.picker.base, false, after);
                        ui.selectable_value(&mut self.picker.base, true, before);
                        if was != self.picker.base {
                            self.picker.list.chosen = 0;
                            self.picker.list.new_query = true;
                            self.picker.focus = true;
                            self.load_outline();
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let font = FontId::proportional(17.);
                        if measure_font(ui, title, font.clone()) <= ui.available_width() {
                            ui.label(RichText::new(title).size(17.).strong());
                        }
                        if uses || definitions {
                            let name = if uses {
                                &self.session.search.symbol
                            } else {
                                &self.picker.list.query
                            };
                            let name = fit_font(ui, name, ui.available_width() - 30., font);
                            ui.label(RichText::new(name).size(17.).color(ACCENT));
                        }
                        // Keep widget IDs stable if a reply arrives while a menu is open.
                        let (_, pending) = ui.allocate_space(Vec2::splat(14.));
                        if self.picker.searching {
                            paint_spinner(ui, pending);
                        }
                        if d == Dialog::Paths {
                            let source = if self.session.on_disk() {
                                "On disk"
                            } else if self.session.list.filter.all {
                                self.session.side_labels()[1]
                            } else {
                                ""
                            };
                            if !source.is_empty() {
                                ui.label(label(source, DIM));
                            }
                        }
                        let local = symbols && self.picker.outline.local;
                        if local && measure(ui, "From syntax") <= ui.available_width() {
                            ui.label(label("From syntax", DIM))
                                .on_hover_text("Inferred from the text of this version");
                        }
                    });
                });
            });
            let filtered = self.session.search_filtered() && d == Dialog::Content;
            if filtered {
                let filter = &self.session.list.filter.query;
                let name = fit(ui, filter, width - 58.);
                if self
                    .icons
                    .button(ui, Icon::X, &name, true)
                    .on_hover_text(format!("Only paths matching {filter}\nClear path filter"))
                    .clicked()
                {
                    self.session.list.filter.query.clear();
                    self.refilter();
                    changed = true;
                }
            }
            ui.add_space(6.);
            if uses && std::mem::take(&mut changed) {
                let search = &self.session.search;
                pick = Some(Choice::Text(search.word().to_owned(), search.base));
            }
            let reset = !definitions && self.picker_input(ui, d, changed);
            if uses {
                self.uses_filter(ui);
            }
            let List { query, chosen, .. } = self.list();
            let mut chosen = *chosen;
            let blank = query.is_empty();
            let words = Words::new(query);
            let matching: Vec<_> = self
                .picker
                .checkouts
                .trees
                .iter()
                .filter(|w| words.matches([&*w.branch, &w.root.to_string_lossy()]))
                .collect();
            let branches: Vec<_> = self
                .picker
                .checkouts
                .branches
                .iter()
                .filter(|(name, subject)| words.matches([&**name, subject]))
                .collect();
            let home = matching
                .iter()
                .position(|w| Some(w.root.as_path()) == self.session.location.root());
            let returning = d == Dialog::Trees && self.session.worktree_return().is_some();
            if d == Dialog::Trees && (reset || self.picker.keys.reveal) {
                let query = &self.picker.list.query;
                chosen = if query.is_empty() && self.session.snapshot() {
                    home
                } else {
                    matching.iter().position(|w| w.branch == *query)
                }
                .or_else(|| {
                    branches
                        .iter()
                        .position(|(name, _)| name == query)
                        .map(|i| i + matching.len())
                })
                .unwrap_or(0);
            }
            // The search keeps its rows in the session, next to other state
            // this list needs.
            let hits = match d {
                Dialog::Content | Dialog::Uses => &self.session.search.list.hits,
                _ => &self.picker.list.hits,
            };
            let commands = if palette {
                self.commands(ctx, query)
            } else {
                vec![]
            };
            let finished = self.picker.unmatched || !self.picker.searching;
            let unmatched = !blank && hits.is_empty() && finished && self.picker.error.is_empty();
            // What Go to file can't find may still be somewhere in the text.
            let as_text = d == Dialog::Paths && unmatched;
            let count = if as_text {
                1
            } else if palette {
                commands.len()
            } else if symbols {
                self.picker.outline.len()
            } else if d == Dialog::Trees {
                matching.len() + branches.len()
            } else {
                hits.len()
            };
            let height = if palette || d == Dialog::Paths {
                30.
            } else {
                48.
            };
            let room = (ctx.content_rect().height() - list_top(ctx) - 186.).clamp(0., 480.);
            // Definitions are listed after the files.
            let files = match d {
                Dialog::Paths => hits.partition_point(|h| h.mark.is_none()),
                _ => count,
            };
            // The files are final while their list waits for definitions.
            let waiting = hits.is_empty()
                || self.list().new_query
                || d != Dialog::Paths && !self.picker.growing;
            let enter = picker_enter(ui, query_id(d));
            // Pressed before there was anything to see, it means the best of all.
            let early = self.picker.growing && self.picker.keys.enter && !enter;
            let keys = self.picker.keys.read(
                self.picker.searching && (waiting || early),
                picker_step(ui, query_id(d), (room / height) as usize),
                enter,
            );
            let message = if !self.picker.error.is_empty() {
                Some(label(&self.picker.error, MINUS))
            } else if symbols && count == 0 && !self.picker.searching && blank {
                Some(label("No symbols found in this version", DIM))
            } else if uses && count == 0 && !self.picker.searching && blank {
                let left = self.session.search.uses.as_ref();
                let none = match left.is_some_and(|u| u.shrunk()) {
                    true => "No uses left",
                    false => "No uses found",
                };
                Some(label(none, DIM))
            } else if count == 0 && !blank && finished {
                Some(label(
                    if filtered {
                        "No matches in these paths"
                    } else {
                        "No matches"
                    },
                    DIM,
                ))
            } else {
                None
            };
            // Keep the search field stationary while async results change.
            let mut list = picker_list(
                ui,
                room,
                height,
                count,
                &mut chosen,
                reset || keys.enter || switch_key || keys.reveal,
                keys.step,
            )
            .auto_shrink([false, false]);
            if keys.reveal && chosen == files {
                // Bring up as many definitions as fit, not only the first.
                let last = count.saturating_sub((room / height) as usize);
                list = list.vertical_scroll_offset(files.min(last) as f32 * height);
            }
            if std::mem::take(&mut self.picker.center) {
                let above = ((room / height) as usize).saturating_sub(1) / 2;
                list = list.vertical_scroll_offset(chosen.saturating_sub(above) as f32 * height);
            }
            list.show_rows(ui, height, count, |ui, range| {
                for i in range {
                    let (rect, response) = picker_row(ui, height);
                    let painter = ui.painter().with_clip_rect(rect);
                    let ink = self.foil.row(
                        &painter,
                        Surface::Picker,
                        rect,
                        (chosen == i).then_some(response.id),
                        self.hover_rows && response.hovered(),
                    );
                    let painter = painter.with_clip_rect(rect.shrink2(vec2(8., 0.)));
                    let picked = response.clicked() || (keys.enter && i == chosen);
                    if palette {
                        let command = &commands[i];
                        if command.available {
                            response.on_hover_cursor(CursorIcon::PointingHand);
                            if picked {
                                pick = Some(Choice::Command(command.action));
                            }
                        }
                        let key = command.shortcut.map(|key| ctx.format_shortcut(&key));
                        let key = painter.text(
                            rect.right_center() - vec2(12., 0.),
                            Align2::RIGHT_CENTER,
                            key.unwrap_or_default(),
                            FontId::proportional(13.),
                            ink.dim,
                        );
                        let start = rect.left_center() + vec2(10., 0.);
                        painter.text(
                            start,
                            Align2::LEFT_CENTER,
                            fit_at(ui, &command.name, key.left() - start.x - 12., 14.),
                            FontId::proportional(14.),
                            if command.available { ink.fg } else { ink.dim },
                        );
                        continue;
                    }
                    let response = response.on_hover_cursor(CursorIcon::PointingHand);
                    if as_text {
                        let query = self.picker.list.query.trim();
                        if picked {
                            pick = Some(Choice::Text(query.to_owned(), false));
                        }
                        let icon = rect.left_center() + vec2(19., 0.);
                        self.icons.paint(&painter, Icon::Search, icon, 16., ink.dim);
                        let text = format!("Search in files for {}", one_line(query));
                        painter.text(
                            rect.left_center() + vec2(36., 0.),
                            Align2::LEFT_CENTER,
                            fit(ui, &text, rect.width() - 48.),
                            FontId::proportional(13.),
                            ink.fg,
                        );
                        continue;
                    }
                    let (top, bottom) = if symbols {
                        let sym = self.picker.outline.get(i);
                        if picked {
                            pick = Some(Choice::Result(i));
                        }
                        (
                            sym.name.clone(),
                            format!("Line {}    ·    {}", sym.line + 1, sym.detail),
                        )
                    } else if d == Dialog::Trees {
                        let mut row = rect;
                        let (icon, verb, top, detail) = if let Some(w) = matching.get(i) {
                            if picked {
                                pick = Some(Choice::Worktree(w.root.clone()));
                            }
                            let verb = match (home == Some(i), self.session.snapshot()) {
                                (false, _) => "Open",
                                (true, false) => "Current",
                                (true, true) if returning => "Return",
                                (true, true) => "On disk",
                            };
                            let name = self
                                .places
                                .checked_out(w)
                                .map_or_else(|| w.branch.clone(), Location::label);
                            (
                                Icon::FolderOpen,
                                verb,
                                format!("{name}    {}", w.summary),
                                w.root.display().to_string(),
                            )
                        } else {
                            let (name, subject) = branches[i - matching.len()];
                            // Reserve the secondary action's space even when hidden.
                            // "View" must never turn into "Switch" under the cursor.
                            let area = Rect::from_center_size(
                                rect.right_center() - vec2(46., 0.),
                                vec2(80., 30.),
                            );
                            row = rect.with_max_x(area.left());
                            let active = chosen == i;
                            let show = active || self.hover_rows && ui.rect_contains_pointer(rect);
                            if show && switch_button(ui, area, ink.dim) || active && switch_key {
                                pick = Some(Choice::Switch(name.clone()));
                            } else if picked {
                                pick = Some(Choice::Branch(name.clone()));
                            }
                            let verb = if self.session.viewed_branch() == Some(name.as_str()) {
                                "Viewing"
                            } else {
                                "View"
                            };
                            (Icon::GitBranch, verb, name.clone(), subject.clone())
                        };
                        self.icons.paint(
                            &painter,
                            icon,
                            rect.left_center() + vec2(20., 0.),
                            16.,
                            ink.dim,
                        );
                        painter.text(
                            row.right_center() - vec2(12., 0.),
                            Align2::RIGHT_CENTER,
                            verb,
                            FontId::proportional(12.),
                            ink.dim,
                        );
                        let text = rect
                            .with_min_x(rect.left() + 40.)
                            .with_max_x(row.right() - 76.);
                        picker_details(
                            ui,
                            self.hover_rows.then_some(response),
                            text,
                            &ink,
                            &top,
                            &detail,
                        );
                        continue;
                    } else {
                        let h = &hits[i];
                        if picked {
                            pick = Some(Choice::Result(i));
                        }
                        if d == Dialog::Paths && h.mark.is_some() {
                            self.definition_row(ui, &response, &ink, h);
                            continue;
                        }
                        // Search hits still carry their revision's original path.
                        let name = h.location(None);
                        if d == Dialog::Paths {
                            self.path_row(ui, &response, &ink, h, &name);
                            continue;
                        }
                        let detail = if h.within.is_empty() {
                            name
                        } else if uses || definitions {
                            format!("{}    ·    {name}", h.within)
                        } else {
                            // It arrives after the rows.
                            format!("{name}    ·    {}", h.within)
                        };
                        (h.preview.replace('\t', " "), detail)
                    };
                    let font = FontId::monospace(13.);
                    let color = if hits.get(i).is_some_and(|h| h.ignored) {
                        ink.dim
                    } else {
                        ink.fg
                    };
                    let pos = rect.left_top() + vec2(10., 14.);
                    if (definitions || searches)
                        && hits[i].mark.as_ref().is_some_and(|m| !m.is_empty())
                    {
                        let line = Rect::from_min_size(rect.min, vec2(rect.width(), 28.));
                        code_line(ui, &painter, line.shrink2(vec2(10., 0.)), &hits[i], color);
                    } else {
                        painter.text(pos, Align2::LEFT_CENTER, top, font, color);
                    }
                    let mut width = rect.width() - 20.;
                    if definitions || searches {
                        let bounds = painter.text(
                            rect.right_top() + vec2(-10., 34.),
                            Align2::RIGHT_CENTER,
                            self.result_tag(&hits[i], i, d),
                            FontId::proportional(12.),
                            ink.dim,
                        );
                        width -= bounds.width() + 12.;
                    }
                    let detail = fit_at(ui, &bottom, width, 12.);
                    if self.hover_rows && detail != bottom {
                        response.on_hover_text(&bottom);
                    }
                    painter.text(
                        rect.left_top() + vec2(10., 34.),
                        Align2::LEFT_CENTER,
                        detail,
                        FontId::proportional(12.),
                        ink.dim,
                    );
                }
            });
            if let Some(message) = message {
                ui.add_space(7.);
                ui.add(Label::new(message).wrap());
            } else if count > 0 {
                let counter = if as_text {
                    "No matches".into()
                } else if searches {
                    self.session.search.counter(chosen)
                } else {
                    let limited = (d == Dialog::Paths && files >= search::paths::LIMIT)
                        || (symbols && self.picker.outline.limited());
                    let more = if limited { "+" } else { "" };
                    format!("{} of {count}{more}", chosen + 1)
                };
                ui.add_space(7.);
                ui.horizontal(|ui| {
                    ui.label(label(counter, DIM));
                    if chosen < files && files < count && count as f32 * height > room {
                        ui.add_space(8.);
                        let text = match count - files {
                            1 => "Definition below".to_owned(),
                            n => format!("{n} definitions below"),
                        };
                        let link = Label::new(label(text, ACCENT)).selectable(false);
                        let link = ui
                            .add(link.sense(Sense::click()))
                            .on_hover_cursor(CursorIcon::PointingHand);
                        if link.clicked() {
                            chosen = files;
                            self.picker.keys.reveal = true;
                            self.picker.focus = true;
                        }
                    }
                    let help = match d {
                        Dialog::Trees if returning && Some(chosen) == home => {
                            "Enter   Return to previous comparison"
                        }
                        Dialog::Trees if chosen < matching.len() => {
                            "Enter   Open existing worktree"
                        }
                        Dialog::Trees => "Enter   View read-only      Shift+Enter   Switch…",
                        Dialog::Commands if !commands[chosen].available => "Not available here",
                        Dialog::Commands => "Enter   Run",
                        _ if as_text => "Enter   Search",
                        _ => "Enter   Open",
                    };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(Label::new(label(help, DIM)).truncate());
                    });
                });
            }
            self.list_mut().chosen = chosen;
        };
        let modal = if definitions {
            picker_modal(id).backdrop_color(Color32::from_black_alpha(24))
        } else {
            list_modal(ctx, id)
        };
        if modal.show(ctx, contents).should_close() {
            self.close();
            return;
        }
        match pick {
            None => (),
            Some(Choice::Result(i)) if symbols => self.go_to_symbol(i),
            Some(Choice::Result(i)) => self.open_result(i),
            Some(Choice::Command(action)) => {
                self.close();
                self.run(ctx, action);
            }
            Some(Choice::Text(text, base)) => self.search_text(text, base),
            Some(Choice::Switch(name)) => {
                self.start_checkout(crate::checkout::Goal::Branch(name), None);
            }
            Some(Choice::Branch(name)) => {
                if let Some(root) = self.session.location.root() {
                    let cmp = Compare::through(format!("refs/heads/{name}"));
                    self.compare_to(
                        ctx,
                        Location::local(root.to_owned(), Some(cmp)),
                        Switch::Compare,
                    );
                    ctx.request_discard("Viewing local branch");
                }
            }
            Some(Choice::Worktree(path)) => {
                self.open_worktree(ctx, path);
                ctx.request_discard("Switched place");
            }
        }
    }
}

// Fit a line of code to its row, reserving room for the match and the
// start of its arguments.
fn code_line(ui: &Ui, painter: &Painter, rect: Rect, hit: &Hit, color: Color32) {
    let Some(mark) = &hit.mark else { return };
    // Tabs are as long as the spaces that replace them.
    let text = hit.preview.replace('\t', " ");
    let font = FontId::monospace(13.);
    let marked = &text[mark.clone()];
    let used = measure_font(ui, marked, font.clone());
    let room = (rect.width() - used - 60.).max(0.);
    let prefix = fit_font(ui, &text[..mark.start], room, font.clone());
    let normal = TextFormat::simple(font, color);
    let mut job = text::LayoutJob {
        wrap: text::TextWrapping::truncate_at_width(rect.width()),
        ..Default::default()
    };
    job.append(&prefix, 0., normal.clone());
    job.append(
        marked,
        0.,
        TextFormat {
            background: MATCH_EDGE,
            color: BG,
            ..normal.clone()
        },
    );
    job.append(&text[mark.end..], 0., normal);
    let galley = painter.layout_job(job);
    let pos = rect.left_center() - vec2(0., galley.size().y / 2.);
    painter.galley(pos, galley, color);
}

fn switch_button(ui: &mut Ui, area: Rect, color: Color32) -> bool {
    let switch = Button::new(label("Switch…", color)).frame_when_inactive(false);
    ui.place(area, switch)
        .on_hover_text("Choose a worktree to check out this branch  ·  Shift+Enter")
        .clicked()
}

// A file's name with its folder as far as there is room. Returns whether
// something is missing.
pub(super) fn path_label(
    ui: &Ui,
    icons: &Icons,
    r: Rect,
    path: &str,
    change: Option<&crate::git::Change>,
    ink: &RowInk,
    ignored: bool,
) -> bool {
    let p = ui.painter().with_clip_rect(r.with_min_x(r.left() + 8.));
    let mut icon = p.clone();
    if ignored {
        icon.set_opacity(0.55);
    }
    icons.entry(
        &icon,
        path,
        change,
        r.left_center() + vec2(19., 0.),
        ink.dim,
    );
    let path = &*one_line(path);
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let start = r.left_center() + vec2(36., 0.);
    let name = p.text(
        start,
        Align2::LEFT_CENTER,
        fit(ui, name, r.right() - start.x),
        FontId::proportional(13.),
        if ignored { ink.dim } else { ink.fg },
    );
    let room = r.right() - name.right() - 12.;
    if !dir.is_empty() && room > 16. {
        p.text(
            name.right_center() + vec2(12., 0.),
            Align2::LEFT_CENTER,
            fit(ui, dir, room),
            FontId::proportional(13.),
            ink.dim,
        );
    }
    measure(ui, path) + 10. > r.right() - start.x
}
