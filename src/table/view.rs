use super::{Cell, Cells, Kind, Point, Sheet, Table, between};
use crate::{
    icons::{Icon, Icons},
    theme::*,
};
use eframe::egui::{scroll_area::ScrollSource, *};

const LINE: f32 = 26.;
const GUTTER_WIDTH: f32 = 74.;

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

fn limited(s: &str, limit: usize) -> String {
    if s.len() > limit {
        format!("{}…", &s[..s.floor_char_boundary(limit)])
    } else {
        s.to_owned()
    }
}

impl Cell {
    fn preview(&self) -> String {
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

impl Sheet {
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

impl Table {
    pub fn search_open(&self) -> bool {
        self.find.open
    }
    pub fn find(&mut self) {
        self.find.open = true;
        self.find.focus = true;
    }
    pub fn has_matches(&self) -> bool {
        !self.find.lookup.hits().is_empty()
    }
    pub fn step_match(&mut self, back: bool) {
        self.find.open = true;
        if !self.find.lookup.step(back) {
            self.find();
        }
    }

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
        let next = f.lookup.update(ui, input, |ctx, query| {
            super::search(ctx, self.sheets.clone(), query, f.case)
        });
        if let Some(next) = next {
            self.select(next, false);
        }
    }

    fn bar(&mut self, ui: &mut Ui) {
        if !self.compare && !self.workbook {
            return;
        }
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let mut current = p.sheet;
        ui.horizontal(|ui| {
            ui.set_height(31.);
            ui.add_space(8.);
            if self.workbook {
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
                                let title = if edits.is_empty() {
                                    s.name.to_string()
                                } else {
                                    format!("{}   ·   {}", s.name, edits.len())
                                };
                                ui.selectable_value(&mut current, i, label(title, color));
                            }
                        });
                } else {
                    ui.label(label(title, FG)).on_hover_text(s.name.as_ref());
                    ui.separator();
                }
            }
            let count = self.edits.len();
            let status = if !self.compare {
                format!("{} rows", s.rows.len())
            } else if let Some(side) = s.change {
                if side == 0 {
                    "Deleted sheet".to_owned()
                } else {
                    "New sheet".to_owned()
                }
            } else if count == 0 {
                match (self.workbook, self.parts) {
                    (false, _) => "Cells match · Check Source".into(),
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
            ui.label(label(status, DIM))
                .on_hover_text(if self.workbook {
                    "Cells and saved formulas only. See Archive for other workbook changes."
                } else {
                    "Cells only. See Source for delimiters, quoting and line endings."
                });
            if ui.available_width() > 98.
                && let (Some(row), Some(col)) = (s.rows.get(p.row), s.columns.get(p.col))
            {
                ui.separator();
                let address = if let Some((line, _)) = row.source[row.side].first() {
                    format!("Line {}", line + 1)
                } else {
                    let address = match &s.headers {
                        Some(h) if row.side == h.narrow => h.original(col.index),
                        _ => Some(col.index),
                    };
                    address.map_or_else(|| "—".into(), |c| format!("{}{}", letter(c), row.number))
                };
                ui.label(label(address, ACCENT).monospace());
                if let Some(c) = row.cell(col.index) {
                    let text = c.detail();
                    ui.add(Label::new(label(text.replace(['\r', '\n', '\t'], " "), FG)).truncate())
                        .on_hover_text(text);
                }
            }
        });
        if current != p.sheet {
            if let Some(&p) = self.sheet_edits(current).first() {
                self.go(p)
            } else {
                self.select(
                    Point {
                        sheet: current,
                        ..Default::default()
                    },
                    false,
                );
            }
        }
    }

    fn keys(&mut self, ui: &Ui) {
        let s = &self.sheets[self.selection.sheet];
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
                row: s.rows.len() - 1,
                col: s.columns.len() - 1,
            };
            self.updated = true;
            return;
        }
        let page =
            (ui.available_height() / LINE - s.frozen as f32 - usize::from(self.workbook) as f32)
                .max(1.) as usize;
        let mut pos = self.selection;
        let mut extend = false;
        ui.input(|i| {
            for (key, m, _) in crate::keys::presses(i) {
                if m.alt {
                    continue;
                }
                let last = s.rows.len() - 1;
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
    ) -> Option<super::Format> {
        let mut source = false;
        self.bar(ui);
        self.search(ui, icons, active);
        if self.sheets[self.selection.sheet].columns.is_empty() {
            ui.centered_and_justified(|ui| ui.weak("No cells"));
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
            source = ui.input(crate::keys::enter);
        }
        if let Some((point, extend, open)) = self.scroll_grid(ui) {
            source |= open && active;
            self.select(point, extend);
            self.reveal = false;
            ui.ctx().request_repaint();
        }
        (source && !self.workbook).then_some(super::Format::Text)
    }

    fn scroll_grid(&mut self, ui: &mut Ui) -> Option<(Point, bool, bool)> {
        let p = self.selection;
        let s = &self.sheets[p.sheet];
        let end = s.columns.last().unwrap();
        let size = vec2(
            GUTTER_WIDTH + end.x + end.width,
            s.rows.len() as f32 * LINE + self.header(),
        );
        let viewport = ui.available_size();
        let scroll = ScrollArea::both()
            .id_salt("table")
            .auto_shrink([false, false])
            .scroll_source(ScrollSource::SCROLL_BAR | ScrollSource::MOUSE_WHEEL);
        let mut off = self.offset;
        if std::mem::take(&mut self.reveal) {
            let room = viewport - vec2(GUTTER_WIDTH + 14., self.header() + 14.);
            let col = &s.columns[p.col];
            if col.x < off.x || col.x + col.width > off.x + room.x {
                off.x = col.x - (room.x - col.width).max(0.) * 0.4;
            }
            let y = p.row as f32 * LINE;
            if p.row >= s.frozen
                && (y < off.y + s.frozen as f32 * LINE || y + LINE > off.y + room.y)
            {
                off.y = y - (room.y * 0.38).max(s.frozen as f32 * LINE);
            }
        }
        // ScrollArea clamps after painting. Bound the first frame too.
        off = off.clamp(Vec2::ZERO, (size - viewport).max(Vec2::ZERO));
        let out = scroll.scroll_offset(off).show_viewport(ui, |ui, area| {
            ui.set_min_size(size);
            self.grid(ui, area, s)
        });
        let offset = out.state.clamped_offset();
        self.updated |= self.offset != offset;
        self.offset = offset;
        out.inner
    }

    fn header(&self) -> f32 {
        if self.workbook { LINE } else { 0. }
    }

    fn grid(&self, ui: &mut Ui, view: Rect, s: &Sheet) -> Option<(Point, bool, bool)> {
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
        if self.workbook {
            for (col, c) in s.columns.iter().enumerate().take(last).skip(first) {
                let rect = Rect::from_min_size(pos2(x(c), clip.top()), vec2(c.width, LINE));
                let selected = col == pos.col;
                if selected {
                    cells.rect_filled(rect, 0, HOVER);
                }
                cells.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    s.column_label(c.index),
                    FontId::monospace(12.),
                    if selected { ACCENT } else { DIM },
                );
                cells.vline(rect.left(), rect.y_range(), Stroke::new(1., BORDER));
            }
        }
        let top = header.bottom() + s.frozen as f32 * LINE;
        let start = (view.top() / LINE) as usize + s.frozen;
        let stop = ((view.bottom() / LINE).ceil() as usize).min(s.rows.len());
        let input = ui.interact(clip, ui.scope_id().with("cells"), Sense::click_and_drag());
        let pointer = input
            .interact_pointer_pos()
            .filter(|_| input.clicked() || input.is_pointer_button_down_on());
        let mut select = None;
        for row in (0..s.frozen).chain(start..stop) {
            let r = &s.rows[row];
            let frozen = row < s.frozen;
            let y = if frozen {
                header.bottom()
            } else {
                origin.y + self.header()
            } + row as f32 * LINE;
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
            if self.workbook && r.number > 1 && (row == 0 || s.rows[row - 1].number + 1 < r.number)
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
            if !self.workbook && s.headers.is_none() && r.cells.len() != s.rows[0].cells.len() {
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
                        s.rows[0].cells.len()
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
                        input.double_clicked(),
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
                    if !self.workbook
                        && row == 0
                        && s.headers.as_ref().is_some_and(|h| h.extra(c.index))
                    {
                        text.insert_str(0, ["− ", "+ "][r.side]);
                    }
                    let mut job =
                        text::LayoutJob::simple_singleline(text, FontId::monospace(13.), color);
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
