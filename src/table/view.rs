use super::{
    Action, CHAR, Cell, Cells, Column, Draft, Field, Input, Kind, Laid, Point, Row, Rows, Sheet,
    Table, between, order::Order,
};
use crate::{
    find::{Find, Pattern},
    icons::{Icon, Icons},
    keys,
    text_menu::{self, Item},
    theme::*,
};
use eframe::egui::{scroll_area::ScrollSource, *};
use std::{ops::Range, sync::Arc};

pub(super) const LINE: f32 = 26.;
const GUTTER_WIDTH: f32 = 74.;
// Keep the last row and column clear of the scroll bars.
const BAR: f32 = 14.;

/// What the menu over the cells was opened on.
#[derive(Clone, Copy)]
pub(super) enum Target {
    /// Whatever is selected, and whether it makes a condition.
    Cells { filters: bool },
    /// A heading among the rows, by the column of the file.
    Heading(u32),
}

/// What the reader can do with cells or a heading.
#[derive(Clone, Copy)]
enum Choice {
    Copy,
    Enter,
    Follow,
    Uses,
    Value,
    Row,
    Filter,
    Arrange(Option<Order>),
    Name(u32),
}

pub(super) fn letter(index: u32) -> String {
    let mut name = String::new();
    let mut i = index as usize + 1;
    while i != 0 {
        i -= 1;
        name.insert(0, (b'A' + (i % 26) as u8) as char);
        i /= 26;
    }
    name
}

pub(super) fn limited(s: &str, limit: usize) -> String {
    if s.len() > limit {
        format!("{}…", &s[..s.floor_char_boundary(limit)])
    } else {
        s.to_owned()
    }
}

/// As much of a value as fits beside the pointer, and how to see the rest.
fn excerpt(ui: &mut Ui, cell: &Cell, rest: Option<String>) {
    let font = TextStyle::Body.resolve(ui.style());
    // A tooltip is no wider than the last one until its contents ask for more.
    let width = ui.spacing().tooltip_width;
    let mut job = text::LayoutJob::simple(cell.detail(), font, FG, width);
    job.wrap.max_rows = 15;
    let galley = ui.painter().layout_job(job);
    let whole = !galley.elided && cell.value.kind != Kind::Blob;
    ui.label(galley);
    if let Some(rest) = rest.filter(|_| !whole) {
        ui.weak(rest);
    }
}

/// Where the columns go. The one that names each record stays at the edge
/// while the others scroll below it.
struct Places {
    columns: Vec<Rangef>,
    key: Option<usize>,
}

impl Places {
    fn new(s: &Sheet, room: f32) -> Self {
        let columns = s.place(room);
        let key = s.columns.iter().position(|c| c.index == s.key());
        let key = key.unwrap_or_default();
        // The others need most of the room.
        let key = Some(key).filter(|&i| columns[i].span() <= room / 3.);
        Self { columns, key }
    }

    fn width(&self) -> f32 {
        self.columns.last().map_or(0., |c| c.max)
    }

    /// The column at the edge, once its own place has scrolled away.
    fn held(&self, offset: f32) -> Option<usize> {
        self.key.filter(|&i| self.columns[i].min < offset)
    }

    /// How much of the edge it covers.
    fn covered(&self, offset: f32) -> f32 {
        self.held(offset).map_or(0., |i| self.columns[i].span())
    }

    fn at(&self, x: f32, offset: f32) -> usize {
        match self.held(offset) {
            Some(key) if x < self.columns[key].span() => key,
            _ => self.columns.partition_point(|c| c.max <= x + offset),
        }
    }
}

/// Where the rows of a heading are. They scroll up to the edge and stay there.
struct Heading {
    y: Rangef,
}

impl Heading {
    fn new(s: &Sheet, scroll: f64) -> Self {
        let top = (s.pinned.start as f64 * f64::from(LINE) - scroll).max(0.) as f32;
        let height = s.pinned.len() as f32 * LINE;
        Self {
            y: Rangef::new(top, top + height),
        }
    }

    fn row(&self, s: &Sheet, y: f32, scroll: f64) -> usize {
        if y >= self.y.min && y < self.y.max {
            s.pinned.start + ((y - self.y.min) / LINE) as usize
        } else {
            ((f64::from(y) + scroll) / f64::from(LINE)) as usize
        }
    }
}

impl Cell {
    /// Leaves out the beginning if a change would not fit into `room` characters.
    fn preview(&self, room: usize) -> String {
        if self.value.kind == Kind::Null {
            return "NULL".into();
        }
        let text = self.display();
        let start = self.change.map_or(0, |c| {
            let prefix = &text[..c.prefix as usize];
            let fits = |s: &str, room| s.chars().take(room + 1).count() <= room;
            if fits(text, room) || fits(prefix, room.saturating_sub(13)) {
                return 0;
            }
            // Only what both versions share decides, so that they line up.
            let mut prefix = prefix.char_indices().rev();
            prefix.nth(room / 2).map_or(0, |(i, _)| i)
        });
        let mut s = limited(&text[start..], 320)
            .replace("\r\n", "\n")
            .replace(['\n', '\r'], "↵")
            .replace('\t', "⇥");
        if self.change.is_some() && text.ends_with(' ') && s.ends_with(' ') {
            let end = s.trim_end_matches(' ').len();
            s.replace_range(end.., &"·".repeat(s.len() - end));
        }
        if start > 0 {
            s.insert(0, '…')
        }
        self.describe(s)
    }

    fn describe(&self, mut s: String) -> String {
        if self.change.is_some_and(|c| c.kind) {
            let kind = match self.value.kind {
                Kind::Text => "text",
                Kind::Number => "number",
                Kind::Date => "date",
                Kind::Bool => "boolean",
                Kind::Error => "error",
                Kind::Null => "null",
                Kind::Blob => "blob",
            };
            s.push_str(" · ");
            s.push_str(kind);
        }
        s
    }
    fn detail(&self) -> String {
        if self.value.kind == Kind::Null {
            return "NULL".into();
        }
        let text = self.describe(limited(self.value.display(false), 4096));
        if !self.value.text.is_empty()
            && let Some(formula) = &self.value.formula
        {
            return format!("{text}     {}", limited(formula, 2048));
        }
        text
    }
}

impl Field {
    /// The type and the table it refers to are shown only if they fit.
    /// Returns where the text begins, and whether the name itself is cut short.
    fn paint(&self, painter: &Painter, rect: Rect, numeric: bool, selected: bool) -> (f32, bool) {
        let (sign, color) = match self.side {
            Some(0) => ("− ", MINUS),
            Some(_) => ("+ ", PLUS),
            None => ("", if selected { ACCENT } else { FG }),
        };
        let format = |color| TextFormat::simple(FontId::monospace(12.), color);
        let mut job = text::LayoutJob::default();
        job.append(&format!("{sign}{}", self.name), 0., format(color));
        job.wrap = text::TextWrapping::truncate_at_width(rect.width());
        let mut galley = painter.layout_job(job.clone());
        let cut = galley.elided;
        let link = self.link.as_ref().map(|link| format!("→ {}", link.table));
        for text in [Some(&self.kind), link.as_ref()].into_iter().flatten() {
            job.append(text, 10., format(GUTTER));
            let more = painter.layout_job(job.clone());
            if more.elided {
                break;
            }
            galley = more;
        }
        let align = [Align2::LEFT_CENTER, Align2::RIGHT_CENTER][usize::from(numeric)];
        let at = align.align_size_within_rect(galley.size(), rect).min;
        painter.galley(at, galley, color);
        (at.x, cut)
    }

    fn describe(&self, referrers: &[&str]) -> String {
        let mut text = format!("{} {}", self.name, self.kind);
        if self.key > 0 {
            text.push_str("\nPrimary key");
        }
        if self.required {
            text.push_str("\nNever NULL");
        }
        if let Some(link) = &self.link {
            text.push_str(&format!("\nRefers to {link}"));
        }
        if !referrers.is_empty() {
            text.push_str(&format!("\nReferred to by {}", referrers.join(", ")));
        }
        text
    }
}

/// Shows which way a column is sorted: across from its heading, or before one
/// that is aligned to the right.
fn arrow(painter: &Painter, rect: Rect, heading: Option<f32>, descending: bool, waiting: bool) {
    let center = pos2(heading.unwrap_or(rect.right()) - 6.5, rect.center().y);
    let text = match (waiting, descending) {
        (true, _) => "…",
        (_, true) => "↓",
        (_, false) => "↑",
    };
    let font = FontId::monospace(13.);
    painter.text(center, Align2::CENTER_CENTER, text, font, ACCENT);
}

pub(super) fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut n = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            n.push(',');
        }
        n.push(digit);
    }
    n
}

impl Sheet {
    fn count(&self) -> String {
        // The heading names the others.
        let rows = |s: &Self| s.rows.len().saturating_sub(s.pinned.end);
        let n = grouped(rows(self));
        let filtered = self.filter.as_ref().and(self.whole.as_ref());
        let of = filtered.and_then(|s| s.rows.pager().map_or(Some(rows(s)), |p| p.total()));
        let of = of
            .map(|n| format!(" of {}", grouped(n)))
            .unwrap_or_default();
        match self.rows.pager() {
            Some(pager) if pager.error().is_some() => "Cannot read".into(),
            Some(pager) if filtered.is_some() && !pager.capped() => match pager.total() {
                None if self.rows.len() == 0 => "Filtering…".into(),
                None => format!("{n}+{of} rows"),
                Some(_) => format!("{n}{of} rows"),
            },
            Some(pager) if pager.capped() => format!("First {n} rows"),
            Some(pager) if pager.total().is_none() => format!("{n}+ rows"),
            None if matches!(&self.rows, Rows::Records(records) if !records.complete()) => {
                format!("{n}+ rows")
            }
            None if filtered.is_some() => format!("{n}{of} rows"),
            _ if n == "1" => "1 row".into(),
            _ => format!("{n} rows"),
        }
    }

    fn column_label(&self, col: u32) -> String {
        let here = letter(col);
        let Some(h) = &self.headers else { return here };
        match h.original(col) {
            Some(n) if n == col => here,
            Some(n) if h.narrow == 0 => format!("{} → {here}", letter(n)),
            Some(n) => format!("{here} → {}", letter(n)),
            None if h.narrow == 0 => format!("+ {here}"),
            None => format!("− {here}"),
        }
    }
}

impl Draft {
    /// Returns the condition to apply. An empty one shows all rows.
    fn show(&mut self, ui: &mut Ui, icons: &Icons, active: bool) -> Option<String> {
        let id = ui.scope_id().with("filter");
        let edit = TextEdit::singleline(&mut self.text)
            .id(id)
            .desired_width((ui.available_width() * 0.4).clamp(100., 520.))
            .background_color(ui.visuals().widgets.inactive.weak_bg_fill)
            .font(FontId::monospace(13.))
            .hint_text(label("Rows where…", DIM).font(FontId::monospace(13.)))
            .return_key(None)
            .margin(Margin::symmetric(29, 6));
        let focus = self.focus.take();
        let field = search_field(ui, edit, focus == Some(true));
        if focus == Some(false) {
            field.surrender_focus();
        }
        self.typing = field.has_focus();
        let end = |x| Rect::from_center_size(pos2(x, field.rect.center().y), Vec2::splat(16.));
        let icon = end(field.rect.left() + 15.);
        icons.image(Icon::ListFilter, DIM).paint_at(ui, icon);
        // Escape has already taken the focus. It also works from the cells.
        let cells = !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx());
        let mut clear = active
            && (field.lost_focus() || cells && !self.text.is_empty())
            && ui.input_mut(|i| crate::keys::consume(i, crate::keys::ESCAPE));
        if !self.text.is_empty() {
            let icon = end(field.rect.right() - 15.);
            let button = ui
                .interact(icon.expand(5.), id.with("clear"), Sense::click())
                .on_hover_cursor(CursorIcon::Default)
                .on_hover_text("Show all rows   Esc");
            let color = if button.hovered() { FG } else { DIM };
            icons.image(Icon::X, color).paint_at(ui, icon);
            clear |= button.clicked();
        }
        if clear {
            self.text.clear();
            return Some(String::new());
        }
        let enter = KeyboardShortcut::new(Modifiers::NONE, Key::Enter);
        let apply = active && field.has_focus() && ui.input_mut(|i| crate::keys::consume(i, enter));
        let left = !field.has_focus();
        field.on_hover_text(
            "Filter with an SQL condition, such as  total > 100 AND status = 'open'",
        );
        if !apply {
            // A suggestion that nobody took is no draft.
            if left && self.suggestion.take().is_some_and(|text| text == self.text) {
                self.text.clear();
            }
            return None;
        }
        self.suggestion = None;
        if self.condition().is_empty() {
            self.text.clear();
            self.focus = Some(false);
        }
        Some(self.condition().to_owned())
    }

    pub(super) fn condition(&self) -> &str {
        let text = self.text.trim().trim_end_matches(';').trim_end();
        let start = text.get(..6).filter(|s| s.eq_ignore_ascii_case("where "));
        text[start.map_or(0, str::len)..].trim()
    }
}

impl Table {
    fn search(&mut self, ui: &mut Ui, icons: &Icons, find: &mut Find) {
        let scan = |ctx: &Context, pattern: &Pattern, from| {
            super::search(ctx, self.sheets.clone(), pattern, from)
        };
        let hint = "Find in file";
        if let Some(hit) = (self.finder).show(ui, icons, find, hint, self.selection, scan) {
            self.select(hit, false);
        }
    }

    fn bar(&mut self, ui: &mut Ui, icons: &Icons, active: bool) {
        let sheeted = !self.kind.delimited();
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let cut = match &s.rows {
            Rows::Records(records) => records.error(),
            _ => None,
        };
        let mut current = p.sheet;
        let mut draft = std::mem::take(&mut self.draft);
        if draft.sheet != p.sheet {
            draft = Draft {
                sheet: p.sheet,
                text: s.filter.as_deref().unwrap_or("").to_owned(),
                ..Default::default()
            };
        }
        let mut filter = None;
        ui.horizontal(|ui| {
            ui.set_height(31.);
            ui.add_space(8.);
            if sheeted {
                let title = fit(ui, &s.name, (ui.available_width() / 3.).min(193.));
                if self.sheets.len() > 1 {
                    let below = ui.ctx().content_rect().bottom() - ui.max_rect().bottom();
                    let cut = title != *s.name;
                    let sheets = ComboBox::from_id_salt("sheet")
                        .selected_text(title)
                        .height(below - 30.)
                        .show_ui(ui, |ui| {
                            for (i, s) in self.sheets.iter().enumerate() {
                                let color = match s.change {
                                    Some(0) => MINUS,
                                    Some(_) => PLUS,
                                    _ => FG,
                                };
                                let edits = self.sheet_edits(i);
                                let count = if self.compare {
                                    Some(edits.len()).filter(|n| *n > 0)
                                } else {
                                    s.all().rows.pager().and_then(|p| p.total())
                                };
                                let title = match count {
                                    Some(n) => format!("{}   ·   {n}", s.name),
                                    None => s.name.to_string(),
                                };
                                menu_value(ui, &mut current, i, label(title, color));
                            }
                        });
                    if cut {
                        sheets.response.on_hover_text(s.name.as_ref());
                    }
                } else {
                    ui.label(label(title, FG)).on_hover_text(s.name.as_ref());
                    ui.separator();
                }
            }
            let mut error = cut.map(|error| format!("Cannot read all of it · {error}"));
            if self.can_arrange() {
                filter = draft.show(ui, icons, active);
                // Reading rows can still fail after the first of them.
                let failed = || s.rows.pager()?.error().filter(|_| s.whole.is_some());
                error = draft.error.clone().or(error).or_else(failed);
            }
            let count = self.edits.len();
            let database = self.kind == Input::Database;
            let sorting = s.rows.pager().is_some_and(|pager| pager.sorting());
            let status = if let Some(status) = self.next.as_ref().and_then(|next| next.status()) {
                status.into()
            } else if self.uses.as_ref().is_some_and(|uses| uses.slow()) {
                "Looking for rows…".into()
            } else if sorting {
                "Sorting…".into()
            } else if s.whole.is_some() {
                s.count()
            } else if let Some(note) = &s.note {
                note.clone()
            } else if !self.compare {
                s.count()
            } else if let Some(side) = s.change {
                let what = if database { "table" } else { "sheet" };
                format!("{} {what}", ["Deleted", "New"][side])
            } else if count == 0 {
                match (self.kind, self.parts) {
                    (Input::Csv | Input::Tsv, _) => "Cells match · Check Source".into(),
                    (Input::Database, _) => "Same database contents".into(),
                    (_, 0) => "Same workbook contents".into(),
                    (_, 1) => "Cells match · 1 part changed".into(),
                    (_, n) => format!("Cells match · {n} parts changed"),
                }
            } else if let Ok(i) = self.edits.binary_search(&self.edit_key()) {
                format!("Change {} of {count}", i + 1)
            } else if count == 1 {
                "1 change".to_owned()
            } else {
                format!("{count} changes")
            };
            if self.compare && self.macros {
                ui.label(label("Macro file changed", CONSTANT))
                    .on_hover_text("vbaProject.bin changed. Open Archive for all workbook parts.");
            }
            if self.hidden {
                ui.label(label("Recent changes missing", CONSTANT))
                    .on_hover_text(
                        "The -wal file beside this database holds changes. Open the database in its own program to merge them.",
                    );
            }
            if let Some(error) = error {
                ui.add(Label::new(label(&error, MINUS)).truncate())
                    .on_hover_text(error);
            } else {
                let mut texts = vec![status.clone()];
                if !self.compare {
                    texts.push(s.note.clone().unwrap_or_else(|| s.count()));
                }
                if self.compare {
                    texts.push(format!("Change {count} of {count}"));
                    texts.push(format!("{count} changes"));
                }
                let width = widest(ui, &texts);
                let pager = s.rows.pager().filter(|pager| pager.capped());
                steady(ui, label(status, DIM), width).on_hover_text(match self.kind {
                    _ if pager.is_some_and(|pager| !pager.keyed()) => {
                        "A view has no key to go on from, so it ends here. Filter it to see other rows."
                    }
                    _ if pager.is_some() => {
                        "The values of this column are too large to sort. Filter the rows first, or click the heading again for their own order."
                    }
                    Input::Database if self.compare && s.note.is_some() => {
                        "Show only one version to see all of its rows."
                    }
                    Input::Workbook => {
                        "Cells and saved formulas only. See Archive for other workbook changes."
                    }
                    Input::Database => "Tables open read-only, in the order of their keys.",
                    _ => "Cells only. See Source for delimiters, quoting and line endings.",
                });
            }
            if ui.available_width() > 98.
                && let (Some(row), Some(col)) = (self.current(), s.columns.get(p.col))
            {
                ui.separator();
                let whole = self.whole_row();
                let mut address = if !sheeted {
                    format!("Line {}", row.line())
                } else if whole {
                    format!("Row {}", row.number)
                } else if let Some(field) = s.fields.get(col.index as usize) {
                    field.name.to_string()
                } else {
                    s.address(&row, col.index)
                };
                // The value stays in place as the row number grows.
                if s.fields.is_empty()
                    && let rows = &s.all().rows
                    && let Some(last) = rows.get(rows.len().saturating_sub(1))
                {
                    let digits = |r: &Row| r.line().max(1).ilog10() as usize;
                    address += &" ".repeat(digits(&last).saturating_sub(digits(&row)));
                }
                // Brings its digits down to the line of the value.
                let lower = Margin {
                    top: 2,
                    ..Margin::ZERO
                };
                let address = label(address, ACCENT).monospace();
                Frame::new()
                    .inner_margin(lower)
                    .show(ui, |ui| ui.label(address));
                if whole {
                    ui.add(Label::new(label("Enter opens the row", DIM)).truncate());
                } else if let Some(c) = row.cell(col.index) {
                    let null = c.value.kind == Kind::Null;
                    let text = c.detail().replace(['\r', '\n', '\t'], " ");
                    let text = Label::new(label(text, if null { DIM } else { FG })).truncate();
                    ui.add(text.show_tooltip_when_elided(false))
                        .on_hover_ui(|ui| excerpt(ui, c, self.rest(p, "Enter")));
                }
            }
        });
        self.draft = draft;
        if let Some(condition) = filter {
            self.draft.error = None;
            self.filter(ui.ctx(), Some(condition.as_str()).filter(|c| !c.is_empty()));
        }
        if current != p.sheet {
            self.open_sheet(current);
        }
    }

    fn keys(&mut self, ui: &Ui) {
        let s = &self.sheets[self.selection.sheet];
        let last = s.rows.len().saturating_sub(1);
        if ui.input(|i| {
            i.events
                .iter()
                .any(|e| crate::keys::matches(e, KeyboardShortcut::new(Modifiers::COMMAND, Key::A)))
        }) {
            self.anchor = Point {
                sheet: self.selection.sheet,
                ..Default::default()
            };
            self.selection = Point {
                sheet: self.selection.sheet,
                row: last,
                col: s.columns.len() - 1,
            };
            self.all = true;
            self.updated = true;
            return;
        }
        let page = ((ui.available_height() - self.header()) / LINE - s.pinned.len() as f32).max(1.)
            as usize;
        let mut pos = self.selection;
        let mut anchor = self.anchor;
        // The heading is in view anywhere. Going up to it leads to where it is.
        let mut top = false;
        ui.input(|i| {
            for (key, m, _) in crate::keys::presses(i) {
                if m.alt {
                    continue;
                }
                match key {
                    Key::ArrowUp => pos.row = pos.row.saturating_sub(1),
                    Key::ArrowDown => pos.row = (pos.row + 1).min(last),
                    Key::ArrowLeft => pos.col = pos.col.saturating_sub(1),
                    Key::ArrowRight => pos.col = (pos.col + 1).min(s.columns.len() - 1),
                    Key::PageUp => pos.row = pos.row.saturating_sub(page),
                    Key::PageDown => pos.row = (pos.row + page).min(last),
                    Key::Home => {
                        pos.col = 0;
                        if m.command {
                            pos.row = 0;
                        }
                    }
                    Key::End => {
                        pos.col = s.columns.len() - 1;
                        if m.command {
                            pos.row = last;
                        }
                    }
                    _ => continue,
                }
                if !m.shift {
                    anchor = pos;
                }
                let up = matches!(key, Key::ArrowUp | Key::PageUp);
                top = pos.row < s.pinned.end && (up || key == Key::Home && m.command);
            }
        });
        if top && self.offset.1 > 0. {
            self.offset.1 = 0.;
            self.updated = true;
            ui.ctx().request_repaint();
        }
        // From the last cell of a selection, a key can lead nowhere but still ends it.
        if (pos, anchor) != (self.selection, self.anchor) {
            self.select(pos, true);
            self.anchor = anchor;
            // The bar above has been drawn with the last one.
            ui.ctx().request_repaint();
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        find: &mut Find,
        transfer: &mut crate::transfer::Transfer,
        active: bool,
    ) -> Option<Action> {
        let action = self.advance(ui.ctx());
        self.bar(ui, icons, active);
        self.search(ui, icons, find);
        let s = &self.sheets[self.selection.sheet];
        let error = s.rows.pager().and_then(|pager| pager.error());
        let unreadable = error.is_some() && s.rows.len() == 0 && s.whole.is_none();
        if s.columns.is_empty() || unreadable {
            let text = error.unwrap_or_else(|| "No cells".into());
            ui.centered_and_justified(|ui| ui.weak(text));
            return action;
        }
        let mut pressed = None;
        if active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            self.keys(ui);
            if ui.input(|i| i.events.contains(&Event::Copy)) {
                pressed = Some(Choice::Copy);
            } else if ui.input(keys::enter) {
                pressed = Some(Choice::Enter);
            }
        }
        let (chosen, cell) = self.scroll_grid(ui);
        let chosen = chosen.filter(|_| active).or(pressed);
        let chosen = chosen.and_then(|choice| self.choose(ui.ctx(), transfer, choice));
        let action = chosen.or(action);
        action.or_else(|| self.show_uses(ui, cell))
    }

    fn choose(
        &mut self,
        ctx: &Context,
        transfer: &mut crate::transfer::Transfer,
        choice: Choice,
    ) -> Option<Action> {
        match choice {
            Choice::Copy => transfer.cells(
                ctx,
                Cells {
                    sheets: self.sheets.clone(),
                    a: self.anchor,
                    b: self.selection,
                    all: self.all,
                },
            ),
            Choice::Enter => return self.enter(ctx),
            Choice::Follow => return self.follow(ctx),
            Choice::Uses => self.find_uses(ctx),
            Choice::Value => return Some(Action::Entry),
            Choice::Row => {
                self.select_row(self.selection.row, false);
                return Some(Action::Entry);
            }
            Choice::Filter => self.edit_filter(),
            Choice::Arrange(order) => self.arrange(ctx, order),
            Choice::Name(col) => {
                let name = self.sheets[self.selection.sheet].heading(1, col);
                ctx.copy_text(name.unwrap_or_default().into());
            }
        }
        None
    }

    /// Select all cells of a row, or of all rows up to there.
    fn select_row(&mut self, row: usize, extend: bool) {
        let sheet = self.selection.sheet;
        self.select(Point { sheet, row, col: 0 }, extend);
        self.anchor.col = self.sheets[sheet].columns.len() - 1;
    }

    /// The menu of what is selected.
    fn cell_menu(&self, cells: &Response, filters: bool) -> Option<Choice> {
        let p = self.selection;
        let item = |title, key, choice| Some(Item::new(title, key, choice));
        let whole = self.whole_row();
        let one = self.anchor.row == p.row && (whole || self.anchor.col == p.col);
        let schema = self.schema(p.sheet);
        let mut here = vec![];
        if one && let Some(row) = self.current() {
            let record = self.sheets[p.sheet].columns.len() > 1 && !schema;
            let enter = Some(keys::OPEN);
            if self.kind.delimited() && !whole {
                here.push(item("Show in source".into(), enter, Choice::Enter));
            }
            if schema {
                let defined = row.cell(0).is_some();
                let title = if self.listed().is_some() {
                    "Open table"
                } else {
                    "Open definition"
                };
                here.push(item(title.into(), enter, Choice::Enter).filter(|_| defined));
            } else if !whole {
                if let Some(link) = self.link(p) {
                    let title = format!("Go to row in {}", link.table);
                    here.push(item(title, Some(keys::DEFINITION), Choice::Follow));
                }
                if self.opens(p) {
                    let key = enter.filter(|_| !self.leads(p));
                    here.push(item("Open value".into(), key, Choice::Value));
                }
            }
            if self.has_uses() {
                let title = "Find rows that refer to this".into();
                here.push(item(title, Some(keys::REFERENCES), Choice::Uses));
            }
            if record {
                let key = enter.filter(|_| whole);
                here.push(item("Open row as JSON".into(), key, Choice::Row));
            }
        }
        let filter = if self.draft.text.is_empty() {
            "Filter by this value…"
        } else {
            "Edit filter…"
        };
        let filter = item(filter.into(), Some(keys::ROWS), Choice::Filter);
        text_menu::show(
            cells,
            &[
                &[item("Copy".into(), Some(keys::COPY), Choice::Copy)],
                &here,
                &[filter.filter(|_| one && !whole && filters)],
            ],
        )
    }

    fn heading_menu(&self, heading: &Response, col: u32) -> Option<Choice> {
        let s = &self.sheets[self.selection.sheet];
        let order = self.wanted(self.selection.sheet).1;
        let order = order.filter(|order| order.col == col);
        let sort = |title: &'static str, descending: Option<bool>| {
            let other = order.map(|order| order.descending) != descending;
            let to = descending.map(|descending| Order { col, descending });
            (self.can_arrange() && other).then(|| Item::new(title, None, Choice::Arrange(to)))
        };
        let named = s.heading(1, col).is_some();
        text_menu::show(
            heading,
            &[
                &[
                    sort("Sort smallest first", Some(false)),
                    sort("Sort largest first", Some(true)),
                    sort("Original order", None),
                ],
                &[named.then(|| Item::new("Copy column name", None, Choice::Name(col)))],
            ],
        )
    }

    /// Go where the selected cell leads.
    fn enter(&mut self, ctx: &Context) -> Option<Action> {
        let p = self.selection;
        if self.whole_row() {
            self.current().map(|_| Action::Entry)
        } else if self.kind.delimited() {
            Some(Action::Source)
        } else if self.has_link() {
            self.follow(ctx)
        } else if self.referred(p) {
            self.find_uses(ctx);
            None
        } else if self.opens(p) {
            Some(Action::Entry)
        } else if self.schema(p.sheet) {
            // All there is to an index or trigger is its definition.
            let col = self.sheets[p.sheet].columns.len() - 1;
            let defined = self.opens(Point { col, ..p });
            (self.listed().map(Action::Sheet)).or(defined.then_some(Action::Entry))
        } else {
            None
        }
    }

    /// What entering a cell does to see all of its value.
    fn rest(&self, p: Point, enter: &str) -> Option<String> {
        if self.kind.delimited() {
            Some(format!("{enter} shows it in the source"))
        } else {
            (self.opens(p) && !self.leads(p)).then(|| format!("{enter} opens it"))
        }
    }

    /// The tables with rows that refer to the selected one, below its cell.
    fn show_uses(&mut self, ui: &Ui, cell: Rect) -> Option<Action> {
        let uses = self.uses.as_mut()?;
        if uses.found.pending() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(210));
            return None;
        }
        let found = uses.found.get();
        let missing = match found {
            None => uses.found.error(),
            Some(Err(error)) => Some(error.as_str()),
            Some(Ok(found)) => found.is_empty().then_some("No row refers to this one"),
        };
        if let Some(missing) = missing {
            let missing = missing.to_owned();
            self.uses = None;
            return Some(Action::Missing(missing));
        }
        let found = found?.as_ref().ok()?;
        if found.len() == 1 {
            self.open_use(ui.ctx(), 0);
            return None;
        }
        let id = ui.scope_id().with("uses");
        let opening = !std::mem::replace(&mut uses.open, true);
        if opening {
            Popup::open_id(ui.ctx(), id);
        }
        let mut chosen = None;
        Popup::new(id, ui.ctx().clone(), cell, ui.layer_id())
            .open_memory(None)
            .layout(Layout::top_down_justified(Align::Min))
            .show(|ui| {
                for (i, found) in found.iter().enumerate() {
                    let text = format!("{}   ·   {}", found.name, grouped(found.count));
                    let row = ui.add(Button::selectable(false, label(text, FG)));
                    if opening && i == 0 {
                        row.request_focus();
                    }
                    if row.clicked() {
                        chosen = Some(i);
                    }
                }
            });
        if let Some(i) = chosen {
            Popup::close_id(ui.ctx(), id);
            self.open_use(ui.ctx(), i);
        } else if !Popup::is_id_open(ui.ctx(), id) {
            self.uses = None;
        }
        None
    }

    // The first sheet lists the others.
    fn listed(&self) -> Option<usize> {
        let row = self.sheets[0].rows.loaded().get(self.selection.row)?;
        let name = &row.cell(0)?.value.text;
        let mut sheets = self.sheets.iter().skip(1);
        sheets.position(|s| *s.name == **name).map(|i| i + 1)
    }

    pub(super) fn open_sheet(&mut self, sheet: usize) {
        if let Some(&p) = self.sheet_edits(sheet).first() {
            return self.go(p);
        }
        let p = Point {
            sheet,
            ..Default::default()
        };
        self.select(p, false);
    }

    /// Select what the pointer is on. A row number stands for its whole row.
    /// Holding the pointer outside of the cells scrolls there. Returns
    /// whether to open the selected cell.
    fn point(&mut self, ui: &Ui, cells: &Response, s: &Sheet, places: &Places) -> bool {
        let right = cells.secondary_clicked();
        if right {
            self.menu = None;
        }
        let held = || cells.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        let Some(mut pos) = cells
            .interact_pointer_pos()
            .filter(|_| right || cells.clicked() || held())
        else {
            return false;
        };
        let left = cells.rect.left() + GUTTER_WIDTH;
        let scroll = self.offset.1.max(0.);
        let heading = Heading::new(s, scroll);
        let top = cells.rect.top() + heading.y.max;
        let start = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
        let whole = start.x < left;
        let drag = cells.dragged_by(PointerButton::Primary);
        // The rows of a heading sort when clicked, like the headings of a
        // database. Dragging still selects.
        let pinned = heading.y.contains(start.y - cells.rect.top());
        if pinned && !s.pinned.is_empty() && !whole && !drag && self.can_arrange() {
            let col = places.at(pos.x - left, self.offset.0);
            if let Some(column) = s.columns.get(col) {
                if right {
                    self.menu = Some(Target::Heading(column.index));
                } else if cells.clicked() {
                    self.sort(ui.ctx(), column.index);
                }
            }
            return false;
        }
        if drag {
            let mut room = cells.rect;
            // So are the cells below the column at the edge.
            let covered = places.covered(self.offset.0);
            let edge = if start.x < left + covered {
                0.
            } else {
                covered
            };
            room.min.x = if whole { room.min.x } else { left + edge };
            // The pointer can't leave a window at the edge of the screen.
            room.max -= Vec2::splat(BAR);
            // The heading is out of reach until the rows before are in view.
            let covered = self.offset.1 > 0. && heading.y.min <= 0.;
            room.min.y = if covered { top } else { room.min.y };
            let limit = Vec2::splat(LINE * 3.);
            let delta = (pos - room.clamp(pos)).clamp(-limit, limit);
            self.offset.0 += if whole { 0. } else { delta.x };
            self.offset.1 += f64::from(delta.y);
            pos = room.clamp(pos);
        }
        let y = pos.y - cells.rect.top();
        let mut row = heading.row(s, y, scroll);
        let mut col = places.at(pos.x - left, self.offset.0);
        if whole {
            col = 0;
        }
        if drag {
            row = row.min(s.rows.len().saturating_sub(1));
            col = col.min(s.columns.len() - 1);
        } else if row >= s.rows.len() || col >= s.columns.len() {
            return false;
        }
        let held = crate::keys::held(ui.ctx());
        let at = Point {
            row,
            col,
            ..self.selection
        };
        if !right || !self.selected_at(at, whole) {
            let extend = drag || !right && held.shift;
            if whole {
                self.select_row(row, extend);
            } else {
                self.select(at, extend);
            }
        }
        self.reveal = false;
        ui.ctx().request_repaint();
        if right {
            let filters = self.can_arrange() && self.condition().is_some();
            self.menu = Some(Target::Cells { filters });
            return false;
        }
        cells.double_clicked() || !whole && cells.clicked() && held.command && self.leads(at)
    }

    /// Whether a cell or whole row is part of the selection.
    fn selected_at(&self, at: Point, whole: bool) -> bool {
        between(self.selection.row, self.anchor.row).contains(&at.row)
            && if whole {
                self.whole_row()
            } else {
                between(self.selection.col, self.anchor.col).contains(&at.col)
            }
    }

    /// Whether a cell opens other rows.
    fn leads(&self, p: Point) -> bool {
        self.link(p).is_some() || self.referred(p)
    }

    /// The rows that are going to be in view.
    fn in_view(&self, s: &Sheet, height: f32) -> Range<usize> {
        let count = (height / LINE) as usize + 1;
        let first = (self.offset.1.max(0.) / f64::from(LINE)) as usize;
        let p = self.selection;
        let there = (first..first + count).contains(&p.row) || s.pinned.contains(&p.row);
        let first = if self.reveal && !there {
            p.row.saturating_sub(count)
        } else {
            first
        };
        let count = if self.reveal { count * 2 } else { count };
        first..s.rows.len().min(first + count)
    }

    /// A file can have wider values and more columns further down. What is in
    /// view stays where it is until the reader has moved on to other rows.
    /// Until then, more columns only come after the last.
    fn lay_out(&mut self, area: Vec2) {
        let s = &self.sheets[self.selection.sheet];
        let Rows::Records(records) = &s.rows else {
            return;
        };
        if self.laid.as_ref().is_some_and(|laid| laid.survey.complete) {
            return;
        }
        let survey = records.survey();
        let rows = self.in_view(s, area.y);
        let moved = (self.laid.as_ref())
            .is_none_or(|laid| laid.rows.start >= rows.end || rows.start >= laid.rows.end);
        let shown = s.pinned.clone().chain(rows.clone());
        let shown: Vec<_> = shown.filter_map(|row| s.rows.get(row)).collect();
        let most = shown.iter().map(|row| row.cells.len()).max();
        let most = survey.counts.most().max(most.unwrap_or_default());
        if !moved && most <= s.columns.len() {
            return;
        }
        // The rows in view can be ahead of the survey.
        let (mut extents, usual) = (survey.extents(), survey.counts.usual());
        for row in &shown {
            for cell in &row.cells {
                let extent = extents.column(cell.col);
                if !row.comment(usual) {
                    extent.width = extent.width.max(super::survey::width(cell.display()));
                }
            }
        }
        let mut columns = extents.layout();
        if !moved {
            let late = columns.split_off(s.columns.len());
            columns = s.columns.clone();
            columns.extend(late.into_iter().map(|c| Column { late: true, ..c }));
        }
        let room = area.x - GUTTER_WIDTH - BAR;
        let (old, new) = (Places::new(s, room), s.with(columns, usual));
        // The first column in view stays there.
        let left = self.offset.0;
        let first = (old.columns).partition_point(|c| c.max <= left + old.covered(left));
        if left > 0.
            && let Some(before) = old.columns.get(first)
        {
            self.offset.0 += Places::new(&new, room).columns[first].min - before.min;
        }
        let last = new.columns.len().saturating_sub(1);
        if self.whole_row() {
            let end = if self.anchor.col > self.selection.col {
                &mut self.anchor
            } else {
                &mut self.selection
            };
            end.col = last;
        }
        self.sheets = [Arc::new(new)].into();
        if moved {
            self.laid = Some(Laid { rows, survey });
        }
    }

    // Rows scroll in f64. A float can't tell pixels apart after 600,000 rows.
    // Returns what the reader chose with the pointer and where the selected
    // cell is.
    fn scroll_grid(&mut self, ui: &mut Ui) -> (Option<Choice>, Rect) {
        let area = ui.available_rect_before_wrap();
        self.lay_out(area.size());
        let sheets = self.sheets.clone();
        let s = &sheets[self.selection.sheet];
        let last = s.columns.len() - 1;
        if self.all {
            // There are more by now.
            self.selection.row = s.rows.len().saturating_sub(1);
            self.selection.col = last;
        }
        for p in [&mut self.selection, &mut self.anchor] {
            p.col = p.col.min(last);
        }
        let viewport = area.size();
        let line = f64::from(LINE);
        let places = Places::new(s, viewport.x - GUTTER_WIDTH - BAR);
        let body = area.with_min_y(area.top() + self.header());
        let id = ui.scope_id().with("cells");
        let cells = ui.interact(body, id, Sense::click_and_drag());
        let open = self.point(ui, &cells, s, &places);
        let chosen = match self.menu {
            Some(Target::Cells { filters }) => self.cell_menu(&cells, filters),
            Some(Target::Heading(col)) => self.heading_menu(&cells, col),
            None => None,
        };
        let mut chosen = chosen.or(open.then_some(Choice::Enter));
        let p = self.selection;
        let width = GUTTER_WIDTH + places.width() + BAR;
        let mut heading = None;
        let bottom = if width > viewport.x { BAR } else { 0. };
        let height = s.rows.len() as f64 * line + f64::from(self.header() + bottom);
        let mut off = self.offset;
        if ui.rect_contains_pointer(area) {
            off.1 -= f64::from(ui.input(|i| i.smooth_scroll_delta.y));
        }
        if std::mem::take(&mut self.reveal) {
            let room = viewport - vec2(GUTTER_WIDTH + BAR, self.header() + BAR);
            let col = places.columns[p.col];
            let covered = |offset| match places.held(offset) {
                Some(key) if key != p.col => places.covered(offset),
                _ => 0.,
            };
            if col.min < off.0 + covered(off.0) || col.max > off.0 + room.x {
                let before = (room.x - col.span()).max(0.) * 0.4;
                off.0 = col.min - before.max(covered(col.min));
            }
            let y = p.row as f64 * line;
            let covered = if p.row < s.pinned.end {
                0.
            } else {
                s.pinned.len() as f64 * line
            };
            let room = f64::from(room.y);
            let stays = s.pinned.contains(&p.row) && y < off.1 + room;
            if !stays && (y < off.1 + covered || y + line > off.1 + room) {
                off.1 = y - (room * 0.38).max(covered);
            }
        }
        // ScrollArea clamps after painting. Bound the first frame too.
        off.0 = off.0.clamp(0., (width - viewport.x).max(0.));
        off.1 = off.1.clamp(0., (height - f64::from(viewport.y)).max(0.));
        if let Some(pager) = s.rows.pager() {
            pager.forget();
        }
        let out = ScrollArea::horizontal()
            .id_salt("table")
            .auto_shrink([false, false])
            .scroll_source(ScrollSource::SCROLL_BAR | ScrollSource::MOUSE_WHEEL)
            .horizontal_scroll_offset(off.0)
            .show_viewport(ui, |ui, view| {
                ui.set_min_size(vec2(width, viewport.y));
                let choice;
                (heading, choice) = self.grid(ui, view, off.1, s, &places, &cells);
                chosen = choice.or(chosen);
            });
        off.0 = out.state.clamped_offset().x;
        // The bar lies over the cells, so it comes after them.
        if let Some(y) = self.paging.whole(ui, area, height, viewport.y, off.1) {
            off.1 = y;
        }
        let y = p.row as f64 * line - off.1;
        let y = if s.pinned.contains(&p.row) {
            y.max((p.row - s.pinned.start) as f64 * line)
        } else {
            y
        };
        let seen = y > -line && y < f64::from(viewport.y - self.header());
        self.updated |= self.offset != off || self.seen != seen;
        self.offset = off;
        self.seen = seen;
        if let (Some(pager), Some(reader)) = (s.rows.pager(), &mut self.reader) {
            // The bar above shows the selected cell even when it's off screen.
            let _ = s.rows.get(p.row);
            // The next rows are more urgent.
            if self.next.is_none() {
                reader.wake(pager, ui.ctx());
            }
        }
        if let Rows::Records(records) = &s.rows
            && !records.complete()
        {
            // There will be more to scroll through.
            ui.ctx().request_repaint_after_secs(0.1);
        }
        if let Some(col) = heading {
            self.sort(ui.ctx(), col);
        }
        let held = places.held(off.0) == Some(p.col);
        let col = places.columns[p.col];
        let left = body.left() + GUTTER_WIDTH + if held { 0. } else { col.min - off.0 };
        let top = body.top() + y as f32;
        let cell = Rect::from_min_size(pos2(left, top), vec2(col.span(), LINE));
        (chosen, cell.intersect(body))
    }

    fn header(&self) -> f32 {
        let s = &self.sheets[self.selection.sheet];
        let named = self.kind.delimited() && !s.pinned.is_empty();
        if named { 0. } else { LINE }
    }

    /// Returns the column whose heading was clicked, or what was chosen for one.
    fn grid(
        &self,
        ui: &mut Ui,
        view: Rect,
        scroll: f64,
        s: &Sheet,
        places: &Places,
        input: &Response,
    ) -> (Option<u32>, Option<Choice>) {
        let (mut clicked, mut chosen) = (None, None);
        let pos = self.selection;
        let seeking = self.sought().is_some();
        let sorts = self.can_arrange();
        let order = self.wanted(pos.sheet).1;
        let waiting = self
            .next
            .as_ref()
            .is_some_and(|next| next.status().is_some());
        let order = |c: u32| order.filter(|o| o.col == c).map(|o| o.descending);
        let origin = ui.max_rect().min;
        let clip = view.translate(origin.to_vec2());
        let left = clip.left() + GUTTER_WIDTH;
        let held = places.held(view.left());
        let edge = left + places.covered(view.left());
        let first = view.left() + edge - left;
        let first = places.columns.partition_point(|c| c.max < first);
        let last = view.right() - GUTTER_WIDTH;
        let last = places.columns.partition_point(|c| c.min < last);
        // The column at the edge comes last, over the others.
        let cols = (first..last).filter(|&col| Some(col) != held).chain(held);
        let across = |col: usize| {
            let place = places.columns[col];
            if Some(col) == held {
                Rangef::new(left, edge)
            } else {
                let start = origin.x + GUTTER_WIDTH;
                Rangef::new(start + place.min, start + place.max)
            }
        };
        let painter = ui.painter().with_clip_rect(clip);
        let header = Rect::from_min_size(clip.min, vec2(clip.width(), self.header()));
        painter.rect_filled(header, 0, PANEL);
        let within = |col: usize| {
            let start = if Some(col) == held { left } else { edge };
            painter.with_clip_rect(clip.with_min_x(start))
        };
        if self.header() > 0. {
            for col in cols.clone() {
                let c = &s.columns[col];
                let cells = within(col);
                let rect = Rect::from_x_y_ranges(across(col), header.y_range());
                let selected = col == pos.col;
                let field = s.fields.get(c.index as usize);
                let seen = rect.intersect(cells.clip_rect());
                let id = ui.scope_id().with(("field", c.index));
                let hovered = ui.rect_contains_pointer(seen);
                let heading = (seen.is_positive()).then(|| ui.interact(seen, id, Sense::click()));
                if sorts && heading.as_ref().is_some_and(Response::clicked) {
                    clicked = Some(c.index);
                }
                if let Some(heading) = &heading
                    && text_menu::opened(heading).is_some()
                {
                    chosen = self.heading_menu(heading, c.index).or(chosen);
                }
                if selected || hovered && sorts {
                    cells.rect_filled(rect, 0, HOVER);
                }
                let mut start = None;
                if let Some(field) = field {
                    let room = rect.shrink2(vec2(9., 0.));
                    let (at, cut) = field.paint(&cells, room, c.numeric, selected);
                    start = c.numeric.then_some(at);
                    if let Some(heading) = heading
                        && hovered
                        && (cut || !field.kind.is_empty())
                    {
                        heading.on_hover_text(field.describe(&self.referrers(pos.sheet, c.index)));
                    }
                } else {
                    cells.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        s.column_label(c.index),
                        FontId::monospace(12.),
                        if selected { ACCENT } else { DIM },
                    );
                }
                if let Some(descending) = order(c.index) {
                    arrow(&cells, rect, start, descending, waiting);
                }
                cells.vline(rect.left(), rect.y_range(), Stroke::new(1., BORDER));
            }
        }
        let heading = Heading::new(s, scroll);
        let line = f64::from(LINE);
        let start = (scroll / line) as usize;
        let end = scroll + f64::from(view.height());
        let stop = ((end / line).ceil() as usize).min(s.rows.len());
        let jump = crate::keys::held(ui.ctx()).command;
        let rows = (start..stop).filter(|row| !s.pinned.contains(row));
        for row in rows.chain(s.pinned.clone()) {
            // A blank row stands in until its page has been read.
            let blank;
            let shown = s.rows.get(row);
            let r = if let Some(r) = &shown {
                r
            } else {
                blank = Row::new(row as u32 + 1);
                &blank
            };
            let frozen = s.pinned.contains(&row);
            let y = if frozen {
                heading.y.min + (row - s.pinned.start) as f32 * LINE
            } else {
                (row as f64 * line - scroll) as f32
            };
            let y = header.bottom() + y;
            let bounds = Rect::from_min_size(pos2(clip.left(), y), vec2(clip.width(), LINE));
            let mut visible = bounds.intersect(clip);
            visible.min.y = visible.min.y.max(header.bottom());
            if row >= s.pinned.end {
                visible.min.y = visible.min.y.max(header.bottom() + heading.y.max);
            }
            if !visible.is_positive() {
                continue;
            }
            let paint = painter.with_clip_rect(visible);
            let ink = &DIFF[r.side];
            let bg = if r.changed {
                ink.line
            } else if frozen {
                HEADER
            } else {
                BG
            };
            paint.rect_filled(bounds, 0, bg);
            if row == pos.row && !seeking && !r.changed {
                paint.rect_filled(bounds, 0, LINE_FOCUS);
            }
            let rows = s.rows.loaded();
            if self.kind == Input::Workbook
                && s.whole.is_none()
                && r.number > 1
                && (row == 0 || rows[row - 1].number + 1 < r.number)
            {
                paint.rect_filled(
                    Rect::from_min_size(bounds.min, vec2(bounds.width(), 4.)),
                    0,
                    BORDER,
                );
            }
            paint.hline(bounds.x_range(), bounds.bottom(), Stroke::new(1., BORDER));
            let color = if r.changed {
                ink.number
            } else if row == pos.row && !seeking {
                ACCENT
            } else {
                GUTTER
            };
            let uneven = s.usual.filter(|usual| {
                shown.is_some()
                    && r.cells.len() != *usual
                    && !r.comment(s.usual)
                    && (row >= s.pinned.start || r.cells.len() > 1)
            });
            // All digits of the longest numbers have to fit beside the signs.
            let number = r.line().to_string();
            let room = if r.changed && uneven.is_some() {
                36.
            } else {
                50.
            };
            let size = 12_f32.min(room / number.len() as f32 / 0.6);
            paint.text(
                pos2(left - 10., bounds.center().y),
                Align2::RIGHT_CENTER,
                number,
                FontId::monospace(size),
                color,
            );
            if r.changed {
                paint.text(
                    pos2(clip.left() + 12., bounds.center().y),
                    Align2::CENTER_CENTER,
                    ["−", "+"][r.side],
                    FontId::monospace(14.),
                    ink.sign,
                );
            }
            if let Some(usual) = uneven {
                let start = clip.left() + if r.changed { 22. } else { 8. };
                let center = pos2(start, bounds.center().y);
                paint.text(
                    center,
                    Align2::CENTER_CENTER,
                    "!",
                    FontId::monospace(14.),
                    CONSTANT,
                );
                if input
                    .hover_pos()
                    .is_some_and(|p| p.x < left && visible.contains(p))
                {
                    input.clone().on_hover_text_at_pointer(format!(
                        "{} · Most rows have {usual}",
                        if r.cells.len() == 1 {
                            "1 field".into()
                        } else {
                            format!("{} fields", r.cells.len())
                        },
                    ));
                }
            }
            // A comment or title runs across the empty columns.
            let alone = self.kind.delimited() && r.cells.len() == 1 && s.columns.len() > 1;
            for col in cols.clone() {
                let c = &s.columns[col];
                let body = within(col).with_clip_rect(visible);
                let rect = Rect::from_x_y_ranges(across(col), bounds.y_range());
                let at = Point {
                    sheet: pos.sheet,
                    row,
                    col,
                };
                let cell = r.cell(c.index);
                let chosen = !seeking
                    && between(pos.row, self.anchor.row).contains(&row)
                    && between(pos.col, self.anchor.col).contains(&col);
                let hit = visible.intersect(rect).intersect(body.clip_rect());
                if c.index > 0 && (col == 0 || s.columns[col - 1].index + 1 < c.index) {
                    body.rect_filled(
                        Rect::from_min_size(rect.min - vec2(10., 0.), vec2(10., LINE)),
                        0,
                        BORDER,
                    );
                }
                let hovered = input.hover_pos().is_some_and(|p| hit.contains(p));
                if chosen {
                    body.rect_filled(rect, 0, SELECTION);
                } else if frozen && sorts && hovered {
                    body.rect_filled(rect, 0, HOVER);
                } else if cell.is_some_and(|c| c.change.is_some()) {
                    body.rect_filled(rect, 0, ink.word);
                } else if self.finder.marks().binary_search(&at).is_ok()
                    || cell.is_some_and(|c| self.finder.unlisted(&c.value.text))
                {
                    body.rect_filled(rect, 0, MATCH);
                }
                if !alone || cell.is_some() {
                    body.vline(rect.left(), rect.y_range(), Stroke::new(1., BORDER));
                }
                if let Some(cell) = cell {
                    let color = if cell.change.is_some() {
                        ink.sign
                    } else if matches!(cell.value.kind, Kind::Null | Kind::Blob) {
                        DIM
                    } else if matches!(cell.value.kind, Kind::Error) {
                        MINUS
                    } else if cell.value.formula.is_some() {
                        ACCENT
                    } else if frozen {
                        FG
                    } else {
                        CODE
                    };
                    let space = if alone {
                        rect.with_max_x(origin.x + view.right() - BAR)
                    } else {
                        rect
                    };
                    let space = space.shrink2(vec2(9., 0.));
                    let room = space.width().max(4.);
                    let mut text = cell.preview((room / CHAR) as usize);
                    if self.kind.delimited()
                        && frozen
                        && s.headers.as_ref().is_some_and(|h| h.extra(c.index))
                    {
                        text.insert_str(0, ["− ", "+ "][r.side]);
                    }
                    let mut job =
                        text::LayoutJob::simple_singleline(text, FontId::monospace(13.), color);
                    if self.link(at).is_some() {
                        let line = Stroke::new(1., color.gamma_multiply(0.45));
                        job.sections[0].format.underline = line;
                    }
                    if jump && hovered && self.leads(at) {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    job.wrap = text::TextWrapping::truncate_at_width(room);
                    let galley = body.layout_job(job);
                    let clipped = galley.elided || cell.display().len() > 320;
                    let right = c.numeric && !alone || cell.value.kind == Kind::Number;
                    let pad = if right {
                        space.right() - galley.size().x
                    } else {
                        space.left()
                    };
                    if frozen
                        && self.kind.delimited()
                        && let Some(descending) = order(c.index)
                    {
                        arrow(&body, rect, right.then_some(pad), descending, waiting);
                    }
                    body.galley(
                        pos2(pad, rect.center().y - galley.size().y * 0.5),
                        galley,
                        color,
                    );
                    if clipped && hovered {
                        let detail = |ui: &mut Ui| excerpt(ui, cell, self.rest(at, "Double-click"));
                        input.clone().on_hover_ui_at_pointer(detail);
                    }
                }
                if at == pos && !seeking {
                    body.rect_stroke(
                        rect.shrink(0.5),
                        1,
                        Stroke::new(1.5, ACCENT),
                        StrokeKind::Inside,
                    );
                }
            }
        }
        if held.is_some() {
            let end = header.bottom() as f64 + s.rows.len() as f64 * line - scroll;
            let end = clip.bottom().min(end as f32);
            painter.vline(edge, clip.top()..=end, Stroke::new(1., BORDER));
        }
        (clicked, chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{format::FileInfo, pages::Source};

    fn load(text: String) -> Table {
        let mut inputs = [None, Some(Source::bytes(text.into_bytes()))];
        let info = FileInfo::detect("data.csv", &inputs, 0);
        Table::load(&mut inputs, info, 0, &|| false).unwrap()
    }

    /// Returns where the selection is drawn.
    fn frame(ctx: &Context, table: &mut Table, events: Vec<Event>) -> Option<Rect> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320., 156.))),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            table.scroll_grid(ui);
        });
        let cell = output.shapes.iter().find_map(|s| match &s.shape {
            Shape::Rect(r) if r.fill == SELECTION => Some(r.rect),
            _ => None,
        });
        output.drop_without_applying_deltas();
        cell
    }

    #[test]
    fn last_cell_stays_put_after_the_first_frame() {
        let mut table = load("a,b,c,d,e,f,g,h\n".repeat(20));
        let ctx = Context::default();
        for (row, col) in [(18, 6), (19, 6), (19, 7)] {
            table.select(Point { sheet: 0, row, col }, false);
            let first = frame(&ctx, &mut table, vec![]);
            let settled = frame(&ctx, &mut table, vec![]);
            assert!(first.is_some());
            assert_eq!(first, settled);
        }
    }

    #[test]
    fn first_column_stays_at_the_edge_without_hiding_the_selection() {
        let mut table = load("a,b,c,d,e,f,g,h\n".repeat(20));
        let ctx = Context::default();
        let mut look = |col: usize| {
            table.select(
                Point {
                    sheet: 0,
                    row: 3,
                    col,
                },
                false,
            );
            let cell = frame(&ctx, &mut table, vec![]).unwrap();
            let places = Places::new(&table.sheets[0], 320. - GUTTER_WIDTH - BAR);
            let edge = GUTTER_WIDTH + places.covered(table.offset.0);
            // Scrolling rounds to whole pixels.
            (
                cell.left() > edge - 1.,
                places.at(10., table.offset.0),
                places,
            )
        };
        assert!(matches!(look(7), (true, 0, _)));
        for col in (1..7).rev() {
            assert!(look(col).0);
        }
        let (_, _, places) = look(0);
        assert_eq!(table.offset.0, 0.);
        // What is next to it begins where it ends.
        let width = places.columns[0].span();
        assert_eq!((places.at(width - 1., 90.), places.at(width, 90.)), (0, 2));
    }

    #[test]
    fn dragging_row_numbers_past_the_edge_selects_whole_rows() {
        let mut table = load("a,b,c,d,e,f,g,h\n".repeat(50));
        let ctx = Context::default();
        frame(&ctx, &mut table, vec![]);
        let at = pos2(20., LINE * 2.5);
        let press = Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut table, vec![Event::PointerMoved(at)]);
        frame(&ctx, &mut table, vec![press]);
        let below = Event::PointerMoved(pos2(200., 400.));
        frame(&ctx, &mut table, vec![below]);
        for _ in 0..30 {
            frame(&ctx, &mut table, vec![]);
        }
        let point = |row, col| Point { sheet: 0, row, col };
        assert_eq!((table.anchor, table.selection), (point(2, 7), point(49, 0)));
    }

    #[test]
    fn right_click_keeps_a_selection_around_it_and_never_sorts() {
        let mut table = load(format!("name,size\n{}", "a,1\n".repeat(20)));
        let ctx = Context::default();
        frame(&ctx, &mut table, vec![]);
        let click = |table: &mut Table, x: f32, row: f32| {
            let pos = pos2(x, LINE * (row + 0.5));
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(&ctx, table, vec![Event::PointerMoved(pos)]);
            frame(&ctx, table, vec![button(true)]);
            frame(&ctx, table, vec![button(false)]);
            (table.anchor, table.selection)
        };
        let point = |row, col| Point { sheet: 0, row, col };
        table.select(point(1, 0), false);
        table.select(point(4, 0), true);
        // The first column begins after the row numbers.
        let first = GUTTER_WIDTH + 10.;
        let several = (point(1, 0), point(4, 0));
        assert_eq!(click(&mut table, first, 2.), several);
        assert!(matches!(table.menu, Some(Target::Cells { .. })));
        assert_eq!(click(&mut table, first, 0.), several);
        assert!(matches!(table.menu, Some(Target::Heading(0))));
        assert!(table.wanted(0).1.is_none());
        assert_eq!(click(&mut table, first, 3.), several);
        // A row number is about the whole row.
        assert_eq!(click(&mut table, 20., 3.), (point(3, 1), point(3, 0)));
        assert_eq!(click(&mut table, first, 5.), (point(5, 0), point(5, 0)));
    }
}
