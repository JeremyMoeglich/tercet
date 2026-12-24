use super::{Action, Cell, Cells, Draft, Field, Input, Kind, Point, Row, Sheet, Table, between};
use crate::{
    icons::{Icon, Icons},
    theme::*,
};
use eframe::egui::{scroll_area::ScrollSource, *};

const LINE: f32 = 26.;
const GUTTER_WIDTH: f32 = 74.;
// Keep the last row and column clear of the scroll bars.
const BAR: f32 = 14.;

fn letter(index: u16) -> String {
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

impl Cell {
    fn preview(&self) -> String {
        if self.value.kind == Kind::Null {
            return "NULL".into();
        }
        let text = self.display();
        let start = if let Some(c) = self.change
            && text.len() > 32
        {
            let prefix = &text[..c.prefix as usize];
            if prefix.chars().take(31).count() >= 28 {
                prefix.char_indices().rev().nth(12).map_or(0, |(i, _)| i)
            } else {
                0
            }
        } else {
            0
        };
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
    fn paint(&self, painter: &Painter, rect: Rect, selected: bool) {
        let (sign, color) = match self.side {
            Some(0) => ("− ", MINUS),
            Some(_) => ("+ ", PLUS),
            None => ("", if selected { ACCENT } else { FG }),
        };
        let at = pos2(rect.left() + 9., rect.center().y);
        let font = FontId::monospace(12.);
        let name = format!("{sign}{}", self.name);
        let name = painter.text(at, Align2::LEFT_CENTER, name, font.clone(), color);
        let at = pos2(name.right() + 10., at.y);
        let kind = painter.text(at, Align2::LEFT_CENTER, &self.kind, font.clone(), GUTTER);
        if let Some(link) = &self.link {
            let at = pos2(kind.right() + 10., at.y);
            let text = format!("→ {}", link.table);
            painter.text(at, Align2::LEFT_CENTER, text, font, GUTTER);
        }
    }

    fn describe(&self) -> String {
        let mut text = format!("{} {}", self.name, self.kind);
        if self.key > 0 {
            text.push_str("\nPrimary key");
        }
        if self.required {
            text.push_str("\nNever NULL");
        }
        if let Some(link) = &self.link {
            text.push_str(&format!("\nRefers to {link}   Enter or Ctrl+click"));
        }
        text
    }
}

fn grouped(n: usize) -> String {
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
        let n = grouped(self.rows.len());
        let of = self.whole.as_ref().and_then(|s| s.rows.pager()?.total());
        let of = of
            .map(|n| format!(" of {}", grouped(n)))
            .unwrap_or_default();
        match self.rows.pager() {
            Some(pager) if pager.error().is_some() => {
                let what = if self.whole.is_some() {
                    "filter"
                } else {
                    "read"
                };
                format!("Cannot {what}")
            }
            Some(pager) if self.whole.is_some() && !pager.capped() => match pager.total() {
                None if self.rows.len() == 0 => "Filtering…".into(),
                None => format!("{n}+{of} rows"),
                Some(_) => format!("{n}{of} rows"),
            },
            Some(pager) if pager.capped() => format!("First {n} rows"),
            Some(pager) if pager.total().is_none() => format!("{n}+ rows"),
            _ if n == "1" => "1 row".into(),
            _ => format!("{n} rows"),
        }
    }

    fn column_label(&self, col: u16) -> String {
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
        let field = search_field(ui, edit, std::mem::take(&mut self.focus));
        let end = |x| Rect::from_center_size(pos2(x, field.rect.center().y), Vec2::splat(16.));
        let icon = end(field.rect.left() + 15.);
        icons.image(Icon::ListFilter, DIM).paint_at(ui, icon);
        // Escape has already taken the focus.
        let escape = KeyboardShortcut::new(Modifiers::NONE, Key::Escape);
        let mut clear = active
            && field.lost_focus()
            && ui.input_mut(|i| i.key_pressed(Key::Escape) && crate::keys::consume(i, escape));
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
            return Some(String::new());
        }
        let enter = KeyboardShortcut::new(Modifiers::NONE, Key::Enter);
        let apply = active && field.has_focus() && ui.input_mut(|i| crate::keys::consume(i, enter));
        field.on_hover_text(
            "Filter with an SQL condition, such as  total > 100 AND status = 'open'",
        );
        if !apply {
            return None;
        }
        ui.memory_mut(|m| m.surrender_focus(id));
        let text = self.text.trim().trim_end_matches(';').trim_end();
        let start = text.get(..6).filter(|s| s.eq_ignore_ascii_case("where "));
        Some(text[start.map_or(0, str::len)..].trim().to_owned())
    }
}

impl Table {
    fn search(&mut self, ui: &mut Ui, icons: &Icons, active: bool) {
        let f = &mut self.find;
        if !f.open {
            return;
        }
        let escape = active && ui.input(|i| i.key_pressed(Key::Escape));
        let input = crate::find::Bar {
            hint: "Find in cells",
            focus: std::mem::take(&mut f.focus),
            position: f.lookup.position(),
        }
        .show(
            ui,
            icons,
            &mut f.lookup.query,
            [(&mut f.case, Icon::CaseSensitive, "Match case")],
        );
        if input.close || escape {
            f.open = false;
            return;
        }
        let next = f.lookup.update(
            ui,
            input,
            |hit| *hit < f.from,
            |ctx, query| {
                let sheets = self.sheets.clone();
                if self.kind == Input::Database {
                    super::search_database(ctx, sheets, query, f.case)
                } else {
                    super::search(ctx, sheets, query, f.case)
                }
            },
        );
        if let Some(next) = next {
            self.select(next, false);
        }
    }

    fn bar(&mut self, ui: &mut Ui, icons: &Icons, active: bool) {
        let sheeted = !self.kind.delimited();
        if !self.compare && !sheeted {
            return;
        }
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let mut current = p.sheet;
        let mut draft = std::mem::take(&mut self.draft);
        if draft.sheet != p.sheet {
            draft.sheet = p.sheet;
            draft.text = s.rows.filter().unwrap_or("").to_owned();
        }
        let mut filter = None;
        ui.horizontal(|ui| {
            ui.set_height(31.);
            ui.add_space(8.);
            if sheeted {
                let title = fit(ui, &s.name, (ui.available_width() / 3.).min(193.));
                if self.sheets.len() > 1 {
                    ComboBox::from_id_salt("sheet")
                        .selected_text(title)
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
                                    s.whole.as_ref().unwrap_or(s).rows.pager().and_then(|p| p.total())
                                };
                                let title = match count {
                                    Some(n) => format!("{}   ·   {n}", s.name),
                                    None => s.name.to_string(),
                                };
                                ui.selectable_value(&mut current, i, label(title, color));
                            }
                        });
                } else {
                    ui.label(label(title, FG)).on_hover_text(s.name.as_ref());
                    ui.separator();
                }
            }
            if s.rows.pager().is_some() {
                filter = draft.show(ui, icons, active);
            }
            let count = self.edits.len();
            let database = self.kind == Input::Database;
            let slow = |(start, _): &(std::time::Instant, _)| start.elapsed().as_millis() > 200;
            let status = if self.follow.as_ref().is_some_and(slow) {
                "Looking for the row…".into()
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
            ui.label(label(status, DIM)).on_hover_text(match self.kind {
                Input::Workbook => {
                    "Cells and saved formulas only. See Archive for other workbook changes."
                }
                Input::Database => "Tables open read-only, in the order of their keys.",
                _ => "Cells only. See Source for delimiters, quoting and line endings.",
            });
            if ui.available_width() > 98.
                && let (Some(row), Some(col)) = (s.rows.get(p.row), s.columns.get(p.col))
            {
                ui.separator();
                let address = if let Some((line, _)) = row.source[row.side].first() {
                    format!("Line {}", line + 1)
                } else if let Some(field) = s.fields.get(usize::from(col.index)) {
                    field.name.to_string()
                } else {
                    let address = match &s.headers {
                        Some(h) if row.side == h.narrow => h.original(col.index),
                        _ => Some(col.index),
                    };
                    address.map_or_else(|| "—".into(), |c| format!("{}{}", letter(c), row.number))
                };
                ui.label(label(address, ACCENT).monospace());
                if let Some(c) = row.cell(col.index) {
                    let (text, color) = if c.value.kind == Kind::Null {
                        ("NULL".into(), DIM)
                    } else {
                        (c.detail(), FG)
                    };
                    ui.add(Label::new(label(text.replace(['\r', '\n', '\t'], " "), color)).truncate())
                        .on_hover_text(text);
                }
            }
        });
        self.draft = draft;
        if let Some(condition) = filter {
            self.filter(p.sheet, Some(condition.as_str()).filter(|c| !c.is_empty()));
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
            self.updated = true;
            return;
        }
        let page =
            ((ui.available_height() - self.header()) / LINE - s.frozen as f32).max(1.) as usize;
        let mut pos = self.selection;
        let mut extend = false;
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
                extend = m.shift;
            }
        });
        if pos != self.selection {
            self.select(pos, extend)
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        transfer: &mut crate::transfer::Transfer,
        active: bool,
    ) -> Option<Action> {
        let mut enter = false;
        self.bar(ui, icons, active);
        self.search(ui, icons, active);
        let s = &self.sheets[self.selection.sheet];
        let error = s.rows.pager().and_then(|pager| pager.error());
        if s.columns.is_empty() || error.is_some() && s.rows.len() == 0 {
            let text = error.unwrap_or_else(|| "No cells".into());
            ui.centered_and_justified(|ui| ui.weak(text));
            return None;
        }
        if active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            self.keys(ui);
            if ui.input(|i| i.events.contains(&Event::Copy)) {
                transfer.cells(
                    ui.ctx(),
                    Cells {
                        sheets: self.sheets.clone(),
                        a: self.anchor,
                        b: self.selection,
                    },
                );
            }
            enter = ui.input(crate::keys::enter);
        }
        if let Some((point, extend, open)) = self.scroll_grid(ui) {
            enter |= open && active;
            self.select(point, extend);
            self.reveal = false;
            ui.ctx().request_repaint();
        }
        if enter && self.kind.delimited() {
            return Some(Action::Source);
        }
        if enter && self.kind == Input::Database {
            if self.selection.sheet == 0 {
                return self.listed().map(Action::Sheet);
            }
            self.follow(ui.ctx());
        }
        let (start, work) = self.follow.as_ref()?;
        let Some(found) = work.get().cloned() else {
            if start.elapsed().as_millis() < 200 {
                let wait = std::time::Duration::from_millis(210);
                ui.ctx().request_repaint_after(wait);
            }
            return None;
        };
        self.follow = None;
        Some(found.map_or_else(Action::Missing, Action::Row))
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

    // Rows scroll in f64. A float can't tell pixels apart after 600,000 rows.
    fn scroll_grid(&mut self, ui: &mut Ui) -> Option<(Point, bool, bool)> {
        let p = self.selection;
        let sheets = self.sheets.clone();
        let s = &sheets[p.sheet];
        let end = s.columns.last().unwrap();
        let area = ui.available_rect_before_wrap();
        let viewport = area.size();
        let line = f64::from(LINE);
        let width = GUTTER_WIDTH + end.x + end.width + BAR;
        let bottom = if width > viewport.x { BAR } else { 0. };
        let height = s.rows.len() as f64 * line + f64::from(self.header() + bottom);
        let mut off = self.offset;
        if ui.rect_contains_pointer(area) {
            off.1 -= f64::from(ui.input(|i| i.smooth_scroll_delta.y));
        }
        if std::mem::take(&mut self.reveal) {
            let room = viewport - vec2(GUTTER_WIDTH + BAR, self.header() + BAR);
            let col = &s.columns[p.col];
            if col.x < off.0 || col.x + col.width > off.0 + room.x {
                off.0 = col.x - (room.x - col.width).max(0.) * 0.4;
            }
            let y = p.row as f64 * line;
            let frozen = s.frozen as f64 * line;
            let room = f64::from(room.y);
            if p.row >= s.frozen && (y < off.1 + frozen || y + line > off.1 + room) {
                off.1 = y - (room * 0.38).max(frozen);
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
                self.grid(ui, view, off.1, s)
            });
        off.0 = out.state.clamped_offset().x;
        // The bar lies over the cells, so it comes after them.
        if let Some(y) = self.paging.whole(ui, area, height, viewport.y, off.1) {
            off.1 = y;
        }
        self.updated |= self.offset != off;
        self.offset = off;
        if let (Some(pager), Some(reader)) = (s.rows.pager(), &mut self.reader) {
            // The bar above shows the selected cell even when it's off screen.
            let _ = s.rows.get(p.row);
            reader.wake(pager, ui.ctx());
        }
        out.inner
    }

    fn header(&self) -> f32 {
        if self.kind.delimited() { 0. } else { LINE }
    }

    fn grid(&self, ui: &mut Ui, view: Rect, scroll: f64, s: &Sheet) -> Option<(Point, bool, bool)> {
        let pos = self.selection;
        let origin = ui.max_rect().min;
        let clip = view.translate(origin.to_vec2());
        let left = clip.left() + GUTTER_WIDTH;
        let first = s.columns.partition_point(|c| c.x + c.width < view.left());
        let last = s
            .columns
            .partition_point(|c| c.x < view.right() - GUTTER_WIDTH);
        let x = |col: &super::Column| origin.x + GUTTER_WIDTH + col.x;
        let painter = ui.painter().with_clip_rect(clip);
        let header = Rect::from_min_size(clip.min, vec2(clip.width(), self.header()));
        painter.rect_filled(header, 0, PANEL);
        let cells = painter.with_clip_rect(Rect::from_min_max(pos2(left, clip.top()), clip.max));
        if !self.kind.delimited() {
            for (col, c) in s.columns.iter().enumerate().take(last).skip(first) {
                let rect = Rect::from_min_size(pos2(x(c), clip.top()), vec2(c.width, LINE));
                let selected = col == pos.col;
                if selected {
                    cells.rect_filled(rect, 0, HOVER);
                }
                let color = if selected { ACCENT } else { DIM };
                if let Some(field) = s.fields.get(usize::from(c.index)) {
                    let painter = cells
                        .with_clip_rect(rect.shrink2(vec2(9., 0.)).intersect(cells.clip_rect()));
                    field.paint(&painter, rect, selected);
                    if ui.rect_contains_pointer(rect.intersect(cells.clip_rect()))
                        && !field.kind.is_empty()
                    {
                        let id = ui.scope_id().with(("field", c.index));
                        ui.interact(rect.intersect(cells.clip_rect()), id, Sense::hover())
                            .on_hover_text(field.describe());
                    }
                } else {
                    cells.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        s.column_label(c.index),
                        FontId::monospace(12.),
                        color,
                    );
                }
                cells.vline(rect.left(), rect.y_range(), Stroke::new(1., BORDER));
            }
        }
        let top = header.bottom() + s.frozen as f32 * LINE;
        let line = f64::from(LINE);
        let start = (scroll / line) as usize + s.frozen;
        let end = scroll + f64::from(view.height());
        let stop = ((end / line).ceil() as usize).min(s.rows.len());
        let body = Rect::from_min_max(header.left_bottom(), clip.max);
        let input = ui.interact(body, ui.scope_id().with("cells"), Sense::click_and_drag());
        let pointer = input
            .interact_pointer_pos()
            .filter(|_| input.clicked() || input.is_pointer_button_down_on());
        let mut select = None;
        let jump = ui.input(|i| i.modifiers.command);
        for row in (0..s.frozen).chain(start..stop) {
            // A blank row stands in until its page has been read.
            let blank;
            let shown = s.rows.get(row);
            let r = if let Some(r) = &shown {
                &**r
            } else {
                blank = Row::new(row as u32 + 1);
                &blank
            };
            let frozen = row < s.frozen;
            let scroll = if frozen { 0. } else { scroll };
            let y = header.bottom() + (row as f64 * line - scroll) as f32;
            let bounds = Rect::from_min_size(pos2(clip.left(), y), vec2(clip.width(), LINE));
            let mut visible = bounds.intersect(clip);
            if !frozen {
                visible.min.y = visible.min.y.max(top);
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
            let rows = s.rows.loaded();
            if self.kind == Input::Workbook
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
            } else if row == pos.row {
                ACCENT
            } else {
                GUTTER
            };
            paint.text(
                pos2(left - 10., bounds.center().y),
                Align2::RIGHT_CENTER,
                r.source[r.side]
                    .first()
                    .map_or(r.number, |p| p.0 + 1)
                    .to_string(),
                FontId::monospace(12.),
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
            if self.kind.delimited() && s.headers.is_none() && r.cells.len() != rows[0].cells.len()
            {
                let center = pos2(left - 53., bounds.center().y);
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
                        "{} fields · First row has {}",
                        r.cells.len(),
                        rows[0].cells.len()
                    ));
                }
            }
            let body = cells.with_clip_rect(visible);
            for (col, c) in s.columns.iter().enumerate().take(last).skip(first) {
                let rect = Rect::from_min_size(pos2(x(c), y), vec2(c.width, LINE));
                let at = Point {
                    sheet: pos.sheet,
                    row,
                    col,
                };
                let cell = r.cell(c.index);
                let chosen = between(pos.row, self.anchor.row).contains(&row)
                    && between(pos.col, self.anchor.col).contains(&col);
                let hit = visible.intersect(rect).intersect(body.clip_rect());
                if let Some(place) = pointer
                    && hit.contains(place)
                {
                    select = Some((
                        at,
                        input.dragged() || ui.input(|i| i.modifiers.shift),
                        input.double_clicked()
                            || input.clicked() && jump && self.link(at).is_some(),
                    ));
                }
                if c.index > 0 && (col == 0 || s.columns[col - 1].index + 1 < c.index) {
                    body.rect_filled(
                        Rect::from_min_size(rect.min - vec2(10., 0.), vec2(10., LINE)),
                        0,
                        BORDER,
                    );
                }
                if chosen {
                    body.rect_filled(rect, 0, SELECTION);
                } else if cell.is_some_and(|c| c.change.is_some()) {
                    body.rect_filled(rect, 0, ink.word);
                } else if self.find.open && self.find.lookup.hits().binary_search(&at).is_ok() {
                    body.rect_filled(rect, 0, MATCH);
                }
                body.vline(rect.left(), rect.y_range(), Stroke::new(1., BORDER));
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
                    let mut text = cell.preview();
                    if self.kind.delimited()
                        && row == 0
                        && s.headers.as_ref().is_some_and(|h| h.extra(c.index))
                    {
                        text.insert_str(0, ["− ", "+ "][r.side]);
                    }
                    let mut job =
                        text::LayoutJob::simple_singleline(text, FontId::monospace(13.), color);
                    if self.link(at).is_some() {
                        let line = Stroke::new(1., color.gamma_multiply(0.45));
                        job.sections[0].format.underline = line;
                        if jump && input.hover_pos().is_some_and(|p| hit.contains(p)) {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                    }
                    job.wrap = text::TextWrapping::truncate_at_width((c.width - 18.).max(4.));
                    let galley = body.layout_job(job);
                    let clipped = galley.elided || cell.display().len() > 320;
                    let pad = if matches!(cell.value.kind, Kind::Number) {
                        rect.right() - galley.size().x - 9.
                    } else {
                        rect.left() + 9.
                    };
                    body.galley(
                        pos2(pad, rect.center().y - galley.size().y * 0.5),
                        galley,
                        color,
                    );
                    if clipped && input.hover_pos().is_some_and(|p| hit.contains(p)) {
                        input.clone().on_hover_text_at_pointer(cell.detail());
                    }
                }
                if at == pos {
                    body.rect_stroke(
                        rect.shrink(0.5),
                        1,
                        Stroke::new(1.5, ACCENT),
                        StrokeKind::Inside,
                    );
                }
            }
        }
        select
    }
}

#[test]
fn last_cell_stays_put_after_the_first_frame() -> anyhow::Result<()> {
    use crate::pages::{FileInfo, Source};
    let mut inputs = [
        None,
        Some(Source::bytes("a,b,c,d,e,f,g,h\n".repeat(20).into_bytes())),
    ];
    let info = FileInfo::detect("data.csv", &inputs, 0);
    let mut table = Table::load(&mut inputs, info, 0, &|| false)?;
    let ctx = Context::default();
    let frame = |table: &mut Table| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320., 156.))),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            table.scroll_grid(ui);
        });
        let cell = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r) if r.fill == SELECTION => Some(r.rect),
                _ => None,
            })
            .unwrap();
        output.drop_without_applying_deltas();
        cell
    };
    for (row, col) in [(18, 6), (19, 6), (19, 7)] {
        table.select(Point { sheet: 0, row, col }, false);
        let first = frame(&mut table);
        let settled = frame(&mut table);
        assert_eq!(first, settled);
    }
    Ok(())
}
