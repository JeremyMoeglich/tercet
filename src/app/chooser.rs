//! Pickers whose rows are places in files: Go to file, a search of the text,
//! the uses of a name and its definitions.
use super::*;
use crate::{
    find::Toggle,
    search::{self, Area, Kind},
};

impl Session {
    fn search_source(&self) -> &str {
        let [before, after] = self.side_labels();
        match &self.search {
            search if search.disk => "On disk",
            search if search.base => before,
            _ => after,
        }
    }
}

/// A search that left something out doesn't look complete.
fn missed_note(ui: &mut Ui, missed: &search::Missed) {
    let text = match missed.count {
        1 => "1 place not searched".to_owned(),
        n => format!("{n} places not searched"),
    };
    ui.label(label(text, CONSTANT)).on_hover_ui(|ui| {
        for place in &missed.places {
            ui.label(place);
        }
        let more = missed.count - missed.places.len();
        if more > 0 {
            ui.weak(format!("and {more} more"));
        }
    });
}

impl App {
    fn search_place(&mut self, ui: &mut Ui) -> bool {
        let [before, after] =
            session::side_labels(&self.session.location, self.session.s.as_deref());
        let snapshot = self.session.snapshot_only();
        let live = !self.session.snapshot();
        let in_git = self.session.in_git();
        let state = &mut self.session.search;
        if state.disk || snapshot {
            ui.label(label(self.session.search_source(), DIM));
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

    fn definition_row(&self, ui: &Ui, row: Row, hit: &Hit) {
        let r = row.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        let icon = r.left_center() + vec2(19., 0.);
        self.icons.file(&p, &hit.path, icon, row.ink.dim);
        let line = hit.line.map_or(0, |n| n + 1);
        let place = format!("{}:{line}", hit.path);
        let shown = fit_at(ui, &place, r.width() * 0.45, 12.);
        let clipped = shown != place;
        let end = p.text(
            r.right_center() - vec2(12., 0.),
            Align2::RIGHT_CENTER,
            shown,
            FontId::proportional(12.),
            row.ink.dim,
        );
        let code = r.with_min_x(r.left() + 36.).with_max_x(end.left() - 12.);
        code_line(ui, &p, code, hit, row.ink.fg);
        if clipped {
            row.tooltip(place);
        }
    }

    fn path_row(&self, ui: &Ui, row: Row, hit: &Hit) {
        let r = row.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        // Search hits still carry their revision's original path.
        let path = hit.location(None);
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
                    row.ink.dim,
                )
                .left()
                - 12.;
        }
        let label = r.with_max_x(end);
        let mut icon = p.clone();
        if hit.ignored {
            icon.set_opacity(0.55);
        }
        let center = r.left_center() + vec2(19., 0.);
        self.icons
            .entry(&icon, &hit.path, change, center, row.ink.dim);
        let color = if hit.ignored { row.ink.dim } else { row.ink.fg };
        let clipped = path_label(ui, label, &path, color, row.ink.dim);
        if let Some(old) = change.and_then(|c| c.old.as_deref()) {
            row.tooltip(format!("{old}  →  {path}"));
        } else if clipped {
            row.tooltip(path);
        }
    }

    // What Go to file can't find may still be somewhere in the text.
    fn as_text_row(&self, ui: &Ui, row: Row) {
        let r = row.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        let icon = r.left_center() + vec2(19., 0.);
        self.icons.paint(&p, Icon::Search, icon, 16., row.ink.dim);
        let query = one_line(self.picker.list.query.trim());
        p.text(
            r.left_center() + vec2(36., 0.),
            Align2::LEFT_CENTER,
            fit(ui, &format!("Search in files for {query}"), r.width() - 48.),
            FontId::proportional(13.),
            row.ink.fg,
        );
    }

    // A line of code, and below it where that is.
    fn code_row(&self, ui: &Ui, row: Row, hit: &Hit, d: Dialog) {
        let r = row.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        let color = if hit.ignored { row.ink.dim } else { row.ink.fg };
        if hit.mark.as_ref().is_some_and(|m| !m.is_empty()) {
            let line = Rect::from_min_size(r.min, vec2(r.width(), 28.));
            code_line(ui, &p, line.shrink2(vec2(10., 0.)), hit, color);
        } else {
            p.text(
                r.left_top() + vec2(10., 14.),
                Align2::LEFT_CENTER,
                hit.preview.replace('\t', " "),
                FontId::monospace(13.),
                color,
            );
        }
        let tag = p.text(
            r.right_top() + vec2(-10., 34.),
            Align2::RIGHT_CENTER,
            self.result_tag(hit, row.index, d),
            FontId::proportional(12.),
            row.ink.dim,
        );
        let name = hit.location(None);
        let place = if hit.within.is_empty() {
            name
        } else if d == Dialog::Content {
            // It arrives after the rows.
            format!("{name}    ·    {}", hit.within)
        } else {
            format!("{}    ·    {name}", hit.within)
        };
        row.place(ui, place, r.width() - 32. - tag.width());
    }

    fn code_list(&mut self, ui: &mut Ui, d: Dialog, reset: bool, none: &str) -> Option<usize> {
        let list = self.list();
        let (count, mut chosen) = (list.hits.len(), list.chosen);
        let waiting = count == 0 || list.new_query || !self.picker.growing;
        let rows = Rows::new(&self.foil, self.hover_rows, 48., list_room(ui));
        let keys = self.picker.read_keys(ui, query_id(d), rows.fit(), waiting);
        let picked = rows.show(ui, count, &mut chosen, &keys, reset, |ui, row| {
            let hit = &self.list().hits[row.index];
            self.code_row(ui, row, hit, d);
        });
        let missed = self.session.search.missed.as_ref();
        let missed = missed.filter(|_| d == Dialog::Content && !self.picker.searching);
        if !self.picker.note(ui, count, none) {
            let search = &self.session.search;
            let (counter, more) = match d {
                Dialog::Definition(_) => (format!("{} of {count}", chosen + 1), false),
                _ => (search.counter(chosen), search.more && !search.stale),
            };
            let counter = list_footer(ui, &counter, "Enter   Open", |ui| {
                if let Some(missed) = missed {
                    ui.add_space(8.);
                    missed_note(ui, missed);
                }
            });
            if more {
                counter.on_hover_text(
                    "There are more than fit in a list. A longer query or a path filter leads to them.",
                );
            }
        } else if let Some(missed) = missed {
            missed_note(ui, missed);
        }
        self.list_mut().chosen = chosen;
        picked
    }

    fn text_picker(&mut self, ctx: &Context) {
        let d = Dialog::Content;
        let modal = list_modal(ctx, Id::unique("search in files"));
        let picked = self.list_dialog(ctx, modal, 700., |app, ui| {
            let mut changed = false;
            let searching = app.picker.searching;
            list_title(ui, "Search in files", "", searching, "", |ui| {
                changed = app.search_place(ui);
            });
            let filtered = app.session.search_filtered();
            if filtered {
                let filter = &app.session.list.filter().query;
                let name = fit(ui, filter, ui.available_width() - 58.);
                if app
                    .icons
                    .button(ui, Icon::X, &name, true)
                    .on_hover_text(format!("Only paths matching {filter}\nClear path filter"))
                    .clicked()
                {
                    app.refilter(|f| f.query.clear());
                    changed = true;
                }
            }
            ui.add_space(6.);
            let hint = if app.session.search.disk {
                "Search this folder, including ignored and hidden files"
            } else {
                "Search for text"
            };
            let mut reset = false;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.;
                // The rows above come and go without taking the focus along.
                let field;
                (field, reset) = app.list_query(ui, d, hint, ui.available_width() - 190.);
                changed |= app.search_options(ui);
                let paste = |e: &_| matches!(e, eframe::egui::Event::Paste(_));
                if changed {
                    field.request_focus();
                    reset = true;
                }
                if changed || field.changed() && ui.input(|i| i.events.iter().any(paste)) {
                    app.search_after(Duration::ZERO);
                } else if field.changed() {
                    app.search();
                }
            });
            let none = match app.session.search.list.query.as_str() {
                "" => "",
                _ if filtered => "No matches in these paths",
                _ => "No matches",
            };
            app.code_list(ui, d, reset, none)
        });
        if let Some(i) = picked {
            self.open_result(i);
        }
    }

    fn uses_picker(&mut self, ctx: &Context) {
        let d = Dialog::Uses;
        let mut as_text = false;
        let modal = list_modal(ctx, Id::unique("uses"));
        let picked = self.list_dialog(ctx, modal, 700., |app, ui| {
            let search = &app.session.search;
            let words = search.origin == Origin::Words;
            let title = if words { "Word matches" } else { "Uses of" };
            let source = match search.uses {
                _ if words => &format!("{} · Whole words", app.session.search_source()),
                None if app.picker.searching => "Looking up symbol…",
                _ => "Language server",
            };
            let searching = app.picker.searching;
            list_title(ui, title, &search.symbol, searching, "", |ui| {
                ui.label(label(source, DIM));
                as_text = button(ui, "Search as text", false).clicked();
            });
            ui.add_space(6.);
            let hint = "Narrow by function, path or code";
            let (field, reset) = app.list_query(ui, d, hint, f32::INFINITY);
            if field.changed() {
                if app.session.search.uses.is_some() {
                    app.filter_uses();
                } else {
                    app.search();
                }
            }
            app.uses_filter(ui);
            let search = &app.session.search;
            let none = match &search.uses {
                _ if !search.list.query.is_empty() => "No matches",
                Some(uses) if uses.shrunk() => "No uses left",
                _ => "No uses found",
            };
            app.code_list(ui, d, reset, none)
        });
        if as_text {
            let search = &self.session.search;
            self.search_text(search.word().to_owned(), search.base);
        } else if let Some(i) = picked {
            self.open_result(i);
        }
    }

    fn definition_picker(&mut self, ctx: &Context, origin: Origin) {
        let modal = picker_modal(Id::unique("definitions"));
        let modal = modal.backdrop_color(Color32::from_black_alpha(24));
        let picked = self.list_dialog(ctx, modal, 480., |app, ui| {
            let title = match origin {
                Origin::Words => "Possible definitions of",
                _ => "Definitions of",
            };
            list_title(ui, title, &app.picker.list.query, false, "", |_| {});
            ui.add_space(6.);
            app.code_list(ui, Dialog::Definition(origin), false, "")
        });
        if let Some(i) = picked {
            self.open_result(i);
        }
    }

    fn file_picker(&mut self, ctx: &Context) {
        let modal = list_modal(ctx, Id::unique("files"));
        let picked = self.list_dialog(ctx, modal, 700., Self::found_list);
        if let Some(i) = picked {
            if self.picker.list.hits.is_empty() {
                let query = self.picker.list.query.trim().to_owned();
                self.search_text(query, false);
            } else {
                self.open_result(i);
            }
        }
    }

    fn found_list(&mut self, ui: &mut Ui) -> Option<usize> {
        let d = Dialog::Paths;
        let source = if self.session.on_disk() {
            "On disk"
        } else if self.session.list.all() {
            self.session.side_labels()[1]
        } else {
            ""
        };
        let searching = self.picker.searching;
        list_title(ui, "Go to file", "", searching, source, |_| {});
        ui.add_space(6.);
        let hint = "File name, path:line or the name of a function or type";
        let (field, reset) = self.list_query(ui, d, hint, f32::INFINITY);
        if field.changed() {
            self.search();
        }
        let list = &self.picker.list;
        let mut chosen = list.chosen;
        let finished = self.picker.unmatched || !self.picker.searching;
        let as_text = !list.query.is_empty()
            && list.hits.is_empty()
            && finished
            && self.picker.error.is_empty();
        let count = if as_text { 1 } else { list.hits.len() };
        // Definitions are listed after the files.
        let files = list.hits.partition_point(|h| h.mark.is_none());
        let mut rows = Rows::new(&self.foil, self.hover_rows, 30., list_room(ui));
        let fit = rows.fit();
        if self.picker.keys.reveal && chosen == files {
            // Bring up as many definitions as fit, not only the first.
            rows.top = Some(files.min(count.saturating_sub(fit)));
        }
        // The files are final while their list waits for definitions.
        let waiting = list.hits.is_empty() || list.new_query;
        let keys = self.picker.read_keys(ui, query_id(d), rows.fit(), waiting);
        let hits = &self.picker.list.hits;
        let picked = rows.show(ui, count, &mut chosen, &keys, reset, |ui, row| {
            match hits.get(row.index) {
                Some(hit) if hit.mark.is_some() => self.definition_row(ui, row, hit),
                Some(hit) => self.path_row(ui, row, hit),
                None => self.as_text_row(ui, row),
            }
        });
        if !self.picker.note(ui, count, "") {
            // Less is sent from another computer.
            let limits = match self.session.location.host() {
                Some(_) => [crate::ssh::NAMES; 2],
                None => [search::paths::LIMIT, search::LIMIT],
            };
            let most = files >= limits[0] || count - files >= limits[1];
            let more = if most { "+" } else { "" };
            let (counter, help) = if as_text {
                ("No matches", "Enter   Search")
            } else {
                (&*format!("{} of {count}{more}", chosen + 1), "Enter   Open")
            };
            let counter = list_footer(ui, counter, help, |ui| {
                if chosen >= files || files == count || count <= fit {
                    return;
                }
                ui.add_space(8.);
                let text = match count - files {
                    1 => "Definition below".to_owned(),
                    n => format!("{n} definitions below"),
                };
                if link(ui, label(text, ACCENT)).clicked() {
                    chosen = files;
                    self.picker.keys.reveal = true;
                    self.picker.focus = true;
                }
            });
            if most {
                counter.on_hover_text("There are more. Type more of the name to get to them.");
            }
        }
        self.picker.list.chosen = chosen;
        picked
    }

    pub(super) fn modal(&mut self, ctx: &Context, d: Dialog) {
        match d {
            Dialog::Checkout => self.checkout_picker(ctx),
            Dialog::Server => self.server_picker(ctx),
            Dialog::Log => self.log_picker(ctx),
            Dialog::Places => self.place_picker(ctx),
            Dialog::Line => self.line_picker(ctx),
            Dialog::Viewer => self.viewer_picker(ctx),
            Dialog::Revisions(pick) => self.revision_picker(ctx, pick),
            Dialog::Commands => self.command_picker(ctx),
            Dialog::Trees => self.worktree_picker(ctx),
            Dialog::Symbols => self.symbol_picker(ctx),
            Dialog::Paths => self.file_picker(ctx),
            Dialog::Content => self.text_picker(ctx),
            Dialog::Uses => self.uses_picker(ctx),
            Dialog::Definition(origin) => self.definition_picker(ctx, origin),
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

// A file's name with its folder as far as there is room. Returns whether
// something is missing.
pub(super) fn path_label(ui: &Ui, r: Rect, path: &str, color: Color32, dim: Color32) -> bool {
    let p = ui.painter().with_clip_rect(r.with_min_x(r.left() + 8.));
    let path = &*one_line(path);
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let start = r.left_center() + vec2(36., 0.);
    let name = p.text(
        start,
        Align2::LEFT_CENTER,
        fit(ui, name, r.right() - start.x),
        FontId::proportional(13.),
        color,
    );
    let room = r.right() - name.right() - 12.;
    if !dir.is_empty() && room > 16. {
        p.text(
            name.right_center() + vec2(12., 0.),
            Align2::LEFT_CENTER,
            fit(ui, dir, room),
            FontId::proportional(13.),
            dim,
        );
    }
    measure(ui, path) + 10. > r.right() - start.x
}
