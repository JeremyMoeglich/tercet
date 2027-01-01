//! A local, read-only column browser over the two Git revisions.
mod array;
pub mod format;
mod index;
pub mod input;
mod preview;
pub mod schema;
mod search;
use self::index::{Index, Part, snippet};
use crate::icons::Icon;
use crate::{
    find::{Find, Finder, Pattern},
    format::FileInfo,
    icons::Icons,
    keys,
    paint::{Foil, Surface},
    text_menu::{self, Item},
    theme::*,
    transfer::Transfer,
};
use eframe::egui::*;
use std::sync::Arc;

fn resolve(data: &Index, pointer: &str, side: usize) -> Option<usize> {
    let mut id = 0;
    for key in pointer.strip_prefix('/')?.split('/') {
        let part = if data.is_records(id) || data.raw(id, side).starts_with('[') {
            Part::Item([key.parse().ok()?; 2])
        } else {
            Part::Field(key.replace("~1", "/").replace("~0", "~").into())
        };
        id = data.child(id, &part, side)?;
        if data.nodes[id].span[side].is_empty() {
            return None;
        }
    }
    // Reject malformed escapes and non-canonical indices such as 01.
    (data.pointer_on(id, side) == pointer).then_some(id)
}

#[derive(PartialEq)]
pub struct Location {
    path: Vec<(Part, Option<Box<str>>)>,
    side: usize,
    changes_only: bool,
}

/// Of the fields in a column, and of the name above them.
const ROW: f32 = 32.;
const HEAD: f32 = 36.;

pub struct Explorer {
    data: Arc<Index>,
    selected: usize,
    // The same field in every record, including the selected one.
    related: Vec<usize>,
    moved: bool,
    columns: Vec<Column>,
    changes_only: bool,
    reveal: bool,
    // How many fields of a column fit on screen.
    page: usize,
    finder: Finder<usize>,
    preview: preview::Preview,
    hint: schema::Hint,
    side: usize,
    load: Option<String>,
}
struct Column {
    parent: usize,
    children: std::ops::Range<usize>,
    filtered: Option<Vec<usize>>,
}

impl Column {
    fn len(&self) -> usize {
        self.filtered
            .as_ref()
            .map_or_else(|| self.children.len(), Vec::len)
    }

    fn get(&self, pos: usize) -> Option<usize> {
        match &self.filtered {
            Some(members) => members.get(pos).copied(),
            None => self.children.clone().nth(pos),
        }
    }

    fn position(&self, id: usize) -> Option<usize> {
        match &self.filtered {
            Some(members) => members.binary_search(&id).ok(),
            None => self
                .children
                .contains(&id)
                .then(|| id - self.children.start),
        }
    }
}

fn change(node: &index::Node) -> Option<(&'static str, Color32)> {
    if !node.changed() {
        None
    } else if node.span[0].is_empty() {
        Some(("Added", PLUS))
    } else if node.span[1].is_empty() {
        Some(("Deleted", MINUS))
    } else {
        Some(("Modified", ACCENT))
    }
}

fn kind(data: &Index, id: usize) -> (&'static str, Icon, Color32) {
    if data.is_records(id) {
        return ("JSON Lines", Icon::ListTree, ACCENT);
    }
    match data.value(id).as_bytes().first() {
        Some(b'{') => ("Object", Icon::Braces, ACCENT),
        Some(b'[') => ("Array", Icon::Brackets, MEMBER),
        Some(b'"') => ("String", Icon::Quote, STRING),
        Some(b't' | b'f') => ("Boolean", Icon::ToggleLeft, format::BOOLEAN),
        Some(b'n') => ("Null", Icon::CircleOff, format::NULL),
        None => ("Missing", Icon::CircleOff, DIM),
        _ => ("Number", Icon::Hash, CONSTANT),
    }
}

fn short(s: &str, n: usize) -> String {
    let mut chars = s.chars();
    let mut text: String = chars
        .by_ref()
        .take(n)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        text.push('…');
    }
    if text.is_empty() {
        return "\"\"".into();
    }
    text
}

// One line, cut at the end where fit would cut the middle of a name.
fn line(ui: &Ui, text: &str, size: f32, room: f32, color: Color32) -> Arc<Galley> {
    let font = FontId::proportional(size);
    let mut job = text::LayoutJob::simple_singleline(short(text, 256), font, color);
    job.wrap = text::TextWrapping::truncate_at_width(room);
    ui.painter().layout_job(job)
}

impl crate::document::Navigation for Explorer {
    fn has_changes(&self) -> bool {
        self.changes() != 0
    }
    fn handles_escape(&self, finding: bool) -> bool {
        !finding && self.preview.has_selection()
    }

    fn step_change(&mut self, back: bool, wrap: bool) -> bool {
        let node = &self.data.nodes[self.selected];
        let first = node.changes.start;
        let next = if back {
            first.checked_sub(1)
        } else {
            // Enter a changed container before passing its first field.
            let here = node.changed() && !self.data.shared_container(self.selected);
            Some(first + u32::from(here)).filter(|&i| i < self.changes())
        };
        if let Some(i) = next {
            self.select(self.data.change_at(i));
            true
        } else if wrap && self.changes() > 0 {
            self.edge(back);
            true
        } else {
            false
        }
    }

    fn has_matches(&self) -> bool {
        self.finder.has_matches()
    }

    fn selected_text(&self) -> Option<String> {
        self.preview.selected_line().map(Into::into)
    }
}
impl Explorer {
    pub fn parse(
        data: [Option<String>; 2],
        file_info: FileInfo,
        encoding: &'static str,
        lines: bool,
        cancel: &impl Fn() -> bool,
    ) -> anyhow::Result<Self> {
        let data = Arc::new(Index::parse(data, file_info, encoding, lines, cancel)?);
        let root = &data.nodes[0];
        let first = root
            .children
            .clone()
            .find(|&id| data.nodes[id].changed())
            .or_else(|| root.children.clone().next())
            .unwrap_or(0);
        let mut viewer = Self {
            data,
            selected: 0,
            related: vec![],
            moved: false,
            columns: vec![],
            changes_only: false,
            reveal: false,
            page: 1,
            finder: Default::default(),
            preview: Default::default(),
            hint: Default::default(),
            side: 1,
            load: None,
        };
        viewer.select(first);
        Ok(viewer)
    }

    pub fn info(&self) -> (FileInfo, &'static str) {
        (self.data.file_info, self.data.encoding)
    }

    pub fn take_location(&mut self) -> Option<Location> {
        if !std::mem::take(&mut self.moved) {
            return None;
        }
        let side = self.side;
        let path = self
            .data
            .path(self.selected)
            .into_iter()
            .skip(1)
            .map(|id| self.data.address(id, side))
            .collect();
        Some(Location {
            path,
            side,
            changes_only: self.changes_only,
        })
    }

    pub fn restore(&mut self, location: &Location) {
        self.changes_only = location.changes_only && self.changes() != 0;
        self.columns.clear();
        self.related.clear();
        let mut id = 0;
        let side = if self.data.compare {
            location.side
        } else {
            self.data.nodes[0].side()
        };
        for (key, record) in &location.path {
            let Some(next) = self.data.reopen(id, key, side, record.as_deref()) else {
                break;
            };
            if self.changes_only && !self.data.nodes[next].changed() {
                break;
            }
            id = next;
        }
        self.select(id);
        if !self.data.nodes[id].span[side].is_empty() {
            self.side = side;
        }
        // Keep both addresses when visiting one side. Refresh them on
        // returning to a comparison, which may have moved the record.
        self.moved = self.data.compare;
    }

    pub fn select_source(&mut self, side: usize, line: usize, column: usize) {
        self.select(self.data.at_source(side, line, column));
        self.side = side;
    }

    pub fn refresh_schema(&mut self, changed: impl FnOnce(&str) -> bool) {
        if self.hint.local().is_some_and(changed) {
            self.hint = Default::default();
        }
    }

    pub fn schema_request(&mut self) -> Option<schema::Request> {
        (self.hint.new_field() || self.load.is_some()).then(|| {
            self.hint
                .selected(&self.data, self.selected, self.side, self.load.take())
        })
    }

    pub fn source(&self, preferred: usize) -> (usize, usize, usize) {
        let span = &self.data.nodes[self.selected].span;
        let side = if span[preferred].is_empty() {
            1 - preferred
        } else {
            preferred
        };
        let before = &self.data.source[side][..span[side].start];
        let (line, col) = input::position(before);
        (side, line, col)
    }

    fn changes(&self) -> u32 {
        self.data.nodes[0].changes.end
    }

    pub fn edge(&mut self, back: bool) {
        let n = self.changes();
        if n > 0 {
            self.select(self.data.change_at(if back { n - 1 } else { 0 }));
        }
    }

    pub fn copy_value(&self, ctx: &Context, transfer: &mut Transfer) {
        let data = &self.data;
        let id = self.selected;
        let side = data.nodes[id].side();
        if !data.is_records(id) && data.raw(id, side).starts_with('"') {
            transfer.json_string(
                ctx,
                data.source[side].clone(),
                data.nodes[id].span[side].clone(),
            );
        } else {
            transfer.raw(ctx, data.source[side].clone(), data.fragment(id, side));
        }
    }

    pub fn pointer(&self) -> String {
        self.data.pointer(self.selected)
    }

    fn select(&mut self, id: usize) {
        self.moved = true;
        self.selected = id;
        self.hint = Default::default();
        self.side = self.data.nodes[id].side();
        self.load = None;
        self.reveal = true;
        if self.related.binary_search(&id).is_err() {
            self.related = self.data.related(id);
            if self.changes_only {
                self.related.retain(|&n| self.data.nodes[n].changed());
            }
        }
        let mut keep = 0;
        for parent in self.data.path(id) {
            let children = self.data.nodes[parent].children.clone();
            if children.is_empty() {
                break;
            }
            if self.columns.get(keep).is_none_or(|c| c.parent != parent) {
                self.columns.truncate(keep);
                let filtered =
                    (self.changes_only && self.data.shared_container(parent)).then(|| {
                        children
                            .clone()
                            .filter(|&n| self.data.nodes[n].changed())
                            .collect()
                    });
                self.columns.push(Column {
                    parent,
                    children,
                    filtered,
                });
            }
            keep += 1;
        }
        self.columns.truncate(keep);
    }

    fn toggle_changes(&mut self) {
        self.changes_only = !self.changes_only;
        self.columns.clear();
        self.related.clear();
        let mut id = self.selected;
        while self.changes_only && id != 0 && !self.data.nodes[id].changed() {
            id = self.data.nodes[id].parent;
        }
        self.select(id);
        self.finder.refresh();
    }

    fn navigate(&self, key: Key, across_records: bool) -> Option<usize> {
        let data = &self.data;
        let node = &data.nodes[self.selected];
        if across_records && matches!(key, Key::ArrowUp | Key::ArrowDown) {
            let at = self.related.partition_point(|&n| n < self.selected);
            return if key == Key::ArrowUp {
                self.related[..at].last().copied()
            } else {
                self.related[at..]
                    .iter()
                    .copied()
                    .find(|&n| n != self.selected)
            };
        }
        if key == Key::ArrowLeft {
            return Some(node.parent);
        }
        if key == Key::ArrowRight || self.selected == 0 {
            return self
                .columns
                .iter()
                .find(|c| c.parent == self.selected)?
                .get(0);
        }
        let siblings = self.columns.iter().find(|c| c.parent == node.parent)?;
        let pos = siblings.position(self.selected)?;
        let index = match key {
            Key::ArrowUp => pos.checked_sub(1)?,
            Key::ArrowDown => pos + 1,
            Key::PageUp => pos.saturating_sub(self.page),
            Key::PageDown => (pos + self.page).min(siblings.len() - 1),
            Key::Home => 0,
            Key::End => siblings.len() - 1,
            _ => return None,
        };
        siblings.get(index)
    }

    // The columns already list the items of a single array.
    fn lists_related(&self) -> bool {
        let parent = |n: Option<&usize>| n.map(|&n| self.data.nodes[n].parent);
        parent(self.related.first()) != parent(self.related.last())
    }

    fn controls(&mut self, ui: &mut Ui) {
        if !self.data.compare {
            return;
        }
        let compact = ui.available_width() < 630.;
        let count = self.changes();
        if count == 0 {
            ui.label(label(
                if self.data.source_changed && compact {
                    "Source differs"
                } else if self.data.source_changed {
                    "No field changes · Source differs"
                } else {
                    "No field changes"
                },
                DIM,
            ))
            .on_hover_text("Use Source to see comments, formatting and key order");
            return;
        }
        let node = &self.data.nodes[self.selected];
        let text = if node.changed() && !self.data.shared_container(self.selected) {
            format!("{} / {count}", node.changes.start + 1)
        } else if count == 1 {
            "1 change".to_owned()
        } else {
            format!("{count} changes")
        };
        let width = widest(
            ui,
            &[format!("{count} changes"), format!("{count} / {count}")],
        );
        if ui.available_width() > 340. + width {
            steady(ui, label(text, DIM), width)
                .on_hover_text("Use the change arrows to visit changed fields");
            ui.separator();
        }
        let mut only = self.changes_only;
        if (only || ui.available_width() > 300.)
            && ui.checkbox(&mut only, label("Changes only", FG)).changed()
        {
            self.toggle_changes();
        }
    }

    fn breadcrumbs(&self, ui: &mut Ui, icons: &Icons, path: &[usize]) -> Option<usize> {
        let data = &self.data;
        let mut pick = None;
        let name = |id: usize| {
            let n = &data.nodes[id];
            if let Part::Item([before, after]) = n.key
                && before != after
                && n.span.iter().all(|span| !span.is_empty())
            {
                format!("{before} → {after}")
            } else {
                short(&data.key(id), 64)
            }
        };
        let mut budget = ui.available_width() - 88.;
        let mut start = path.len();
        // Keep the selected key, collapsing older parents into one menu.
        while start > 1 {
            let key = name(path[start - 1]);
            let room = measure(ui, &key).min(202.) + 43.;
            if budget < room + if start > 2 { 42. } else { 0. } && start < path.len() {
                break;
            }
            budget -= room;
            start -= 1;
        }
        if button(ui, "$", self.selected == 0)
            .on_hover_text("Root")
            .clicked()
        {
            pick = Some(0);
        }
        if start > 1 {
            ui.menu_button("…", |ui| {
                for &id in &path[1..start] {
                    if ui.button(short(&name(id), 36)).clicked() {
                        pick = Some(id);
                        ui.close();
                    }
                }
            });
        }
        for &id in &path[start..] {
            let (r, _) = ui.allocate_exact_size(vec2(10., 16.), Sense::hover());
            icons.paint(ui.painter(), Icon::ChevronRight, r.center(), 13., DIM);
            let name = name(id);
            let title = fit(ui, &name, (ui.available_width() - 62.).min(202.));
            if button(ui, title, id == self.selected)
                .on_hover_text(name)
                .clicked()
            {
                pick = Some(id);
            }
        }
        if icons
            .button(ui, Icon::Copy, "", false)
            .on_hover_text("Copy JSON pointer   Ctrl+Shift+C")
            .clicked()
        {
            ui.ctx().copy_text(data.pointer(self.selected));
        }
        pick
    }

    /// Returns whether to go to the selected field in the text. `text` is what
    /// that is called.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        find: &mut Find,
        transfer: &mut Transfer,
        text: &'static str,
        active: bool,
    ) -> bool {
        let active = active && !Popup::is_any_open(ui.ctx());
        if active && !ui.ctx().egui_wants_keyboard_input() {
            ui.input(|input| {
                for (key, modifiers, _) in crate::keys::presses(input) {
                    if !modifiers.alt
                        && matches!(
                            key,
                            Key::ArrowUp
                                | Key::ArrowDown
                                | Key::ArrowLeft
                                | Key::ArrowRight
                                | Key::PageUp
                                | Key::PageDown
                                | Key::Home
                                | Key::End
                        )
                    {
                        if let Some(n) = self.navigate(key, modifiers.command) {
                            self.select(n);
                        }
                        // A wheel scroll can hide even the first or last item.
                        self.reveal = true;
                    }
                }
            });
        }
        let mut pick = None;
        ui.horizontal(|ui| {
            ui.set_min_height(27.);
            ui.spacing_mut().item_spacing.x = 2.;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.);
                self.controls(ui);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_space(6.);
                    pick = self.breadcrumbs(ui, icons, &self.data.path(self.selected));
                });
            });
        });
        let scan = |ctx: &Context, pattern: &Pattern, from| {
            search::search(ctx, self.data.clone(), pattern, self.changes_only, from)
        };
        let hint = "Find key, value or /path";
        let hit = (self.finder).show(ui, icons, find, hint, self.selected, scan);
        pick = hit.or(pick);
        if let Some(n) = pick.take() {
            self.select(n);
        }
        let path = self.data.path(self.selected);
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        if !area.is_positive() {
            return false;
        }
        self.page = ((area.height() - HEAD) / ROW).max(1.) as usize;
        let inspector = if self.columns.is_empty() {
            area.width()
        } else {
            (area.width() * 0.32)
                .clamp(265., 440.)
                .min(area.width() * 0.48)
        };
        let width = area.width() - inspector;
        // Reserve space for deeper levels so opening a child never resizes its parent.
        let slots = ((width / 228.) as usize).clamp(1, 3);
        let column_width = width / slots as f32;
        let start = self.columns.len().saturating_sub(slots);
        let mut panel = |id: usize, x: f32, w: f32| {
            let rect = Rect::from_min_size(area.min + vec2(x, 0.), vec2(w, area.height()));
            let mut child = ui.new_child(
                UiBuilder::new()
                    .id_salt(("json", id))
                    .max_rect(rect)
                    .layout(Layout::top_down(Align::Min)),
            );
            child.set_clip_rect(rect.intersect(ui.clip_rect()));
            child.spacing_mut().item_spacing.y = 0.;
            child
                .painter()
                .hline(rect.x_range(), rect.top(), Stroke::new(1., BORDER));
            child
                .painter()
                .vline(rect.left(), rect.y_range(), Stroke::new(1., BORDER));
            child
        };
        let mut menu = None;
        for (i, column) in self.columns.iter().enumerate().skip(start) {
            let x = (i - start) as f32 * column_width;
            let mut child = panel(column.parent, x, column_width);
            let selected = path.get(i + 1).copied();
            let hit = self.column(&mut child, icons, foil, column, selected, &mut menu);
            pick = hit.or(pick);
        }
        let mut child = panel(usize::MAX, width, inspector);
        let hit = self.inspector(&mut child, icons, foil, transfer, &mut menu);
        pick = hit.or(pick);
        let chosen = menu.and_then(|row| row_menu(&row, text));
        match chosen {
            Some(Choice::Value) => self.copy_value(ui.ctx(), transfer),
            Some(Choice::Pointer) => ui.ctx().copy_text(self.pointer()),
            Some(Choice::Text) | None => (),
        }
        if active
            && !self.preview.has_selection()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.events.contains(&Event::Copy))
        {
            self.copy_value(ui.ctx(), transfer);
        }
        self.reveal = false;
        if let Some(n) = pick {
            self.select(n);
        }
        matches!(chosen, Some(Choice::Text))
    }

    /// Whether the reader picked a row. Its menu also needs it selected, and
    /// closes when another value takes its place.
    fn picked(&self, id: usize, row: Response, menu: &mut Option<Response>) -> bool {
        let right = row.secondary_clicked();
        let picked = right || row.clicked();
        if right || id == self.selected && row.context_menu_opened() {
            *menu = Some(row);
        }
        picked
    }

    fn column(
        &self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        column: &Column,
        selected: Option<usize>,
        menu: &mut Option<Response>,
    ) -> Option<usize> {
        let data = &self.data;
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEAD), Sense::hover());
        let p = ui.painter();
        p.rect_filled(bar.shrink(1.), 0, HEADER);
        let (title, icon, color) = kind(data, column.parent);
        icons.paint(p, icon, bar.left_center() + vec2(18., 0.), 16., color);
        let title = if column.parent == 0 {
            title.into()
        } else {
            fit(
                ui,
                &short(&data.key(column.parent), 128),
                (bar.width() - 113.) * 0.9,
            )
        };
        p.text(
            bar.left_center() + vec2(34., 0.),
            Align2::LEFT_CENTER,
            title,
            FontId::proportional(14.),
            FG,
        );
        p.text(
            bar.right_center() - vec2(14., 0.),
            Align2::RIGHT_CENTER,
            column.len(),
            FontId::monospace(12.),
            DIM,
        );
        if column.len() == 0 {
            ui.add_space(10.);
            ui.label(label("  No matching changes", DIM));
            return None;
        }
        let reveal = selected
            .filter(|_| self.reveal)
            .and_then(|id| column.position(id));
        // Align what the items of an array say behind the widest index.
        let last = column.get(column.len() - 1).unwrap();
        let indent = 32. + measure(ui, &data.key(last)) + 9.;
        let list = row_list(ui, "fields", ROW, ui.available_height(), reveal);
        let mut pick = None;
        list.show_rows(ui, ROW, column.len(), |ui, range| {
            for i in range {
                let id = column.get(i).unwrap();
                let n = &data.nodes[id];
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let p = ui.painter().with_clip_rect(r);
                let on_path = selected == Some(id);
                let ink = foil.row(
                    &p,
                    Surface::Field,
                    r,
                    (id == self.selected).then_some(response.id),
                    on_path || response.hovered(),
                );
                let (_, icon, color) = kind(data, id);
                let center = r.left_center();
                let status = change(n).map_or(ink.dim, |(_, color)| {
                    p.rect_filled(Rect::from_min_size(r.min, vec2(2., ROW)), 0, color);
                    color
                });
                icons.paint(&p, icon, center + vec2(17., 0.), 14., color);
                let key = data.key(id);
                let summary = data.summary(id);
                let right = r.right_center() - vec2(27., 0.);
                let says = data.identity(id).is_some();
                let end = p
                    .text(
                        center + vec2(32., 0.),
                        Align2::LEFT_CENTER,
                        fit(ui, &short(&key, 128), r.width() * 0.46),
                        FontId::proportional(13.),
                        if says { ink.dim } else { ink.fg },
                    )
                    .right();
                if says {
                    let color = if n.changed() { status } else { ink.fg };
                    let room = right.x - r.left() - indent;
                    let text = line(ui, &summary, 13., room, color);
                    p.galley(center + vec2(indent, -text.size().y / 2.), text, color);
                } else {
                    p.text(
                        right,
                        Align2::RIGHT_CENTER,
                        short(&summary, ((right.x - end - 12.) / 7.6).max(1.) as usize),
                        FontId::monospace(12.),
                        status,
                    );
                }
                if !n.children.is_empty() {
                    icons.paint(
                        &p,
                        Icon::ChevronRight,
                        r.right_center() - vec2(13., 0.),
                        14.,
                        ink.dim,
                    );
                }
                let response = response
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(format!("{}   {}", snippet(&key), summary));
                if self.picked(id, response, menu) {
                    pick = Some(id);
                }
            }
        });
        pick
    }
    fn inspector(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        transfer: &mut Transfer,
        menu: &mut Option<Response>,
    ) -> Option<usize> {
        let id = self.selected;
        let data = &self.data;
        let node = &data.nodes[id];
        let (ty, icon, color) = kind(data, id);
        let mut pick = None;
        let bounds = ui.max_rect();
        ui.painter().rect_filled(bounds.shrink(1.), 0, PANEL);
        let mut inner = ui.new_child(UiBuilder::new().max_rect(bounds.shrink2(vec2(13., 8.))));
        let ui = &mut inner;
        ui.spacing_mut().item_spacing.y = 5.;
        ui.horizontal(|ui| {
            ui.add(icons.image(icon, color));
            ui.label(label(ty, color));
            if let Some((name, c)) = change(node) {
                ui.label(label(name, c));
            }
        });
        ui.add(Label::new(RichText::new(short(&data.key(id), 110)).size(17.).strong()).wrap());
        ui.add_space(3.);
        let listed = self.lists_related();
        let available = ui.available_height() - self.hint.height(ui);
        let limit = (available * if listed { 0.55 } else { 1. }).max(80.);
        self.preview.show(ui, icons, transfer, data, id, limit);
        self.load = self.hint.inspector(ui, listed);
        if !listed {
            return pick;
        }
        ui.add_space(5.);
        ui.separator();
        ui.label(label(
            format!("Related values    ·    {}", self.related.len()),
            FG,
        ))
        .on_hover_text("Ctrl + Up / Down follows this path across records");
        ui.spacing_mut().item_spacing.y = 0.;
        const H: f32 = 29.;
        let reveal = self
            .reveal
            .then(|| self.related.binary_search(&id).ok())
            .flatten();
        let related = row_list(ui, "related", H, ui.available_height(), reveal);
        related.show_rows(ui, H, self.related.len(), |ui, range| {
            for &n in &self.related[range] {
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), H), Sense::click());
                let p = ui.painter().with_clip_rect(r);
                let ink = foil.row(&p, Surface::Field, r, None, n == id || response.hovered());
                if let Some((_, color)) = change(&data.nodes[n]) {
                    p.rect_filled(Rect::from_min_size(r.min, vec2(2., H)), 0, color);
                }
                let path = data.path(n);
                let index = path
                    .windows(2)
                    .filter(|p| data.nodes[p[1]].field().is_none() && data.items(p[0]).len() > 1)
                    .map(|p| format!("[{}]", data.key(p[1])))
                    .collect::<String>();
                let value = data.summary(n);
                let mut x = p
                    .text(
                        r.left_center() + vec2(8., 0.),
                        Align2::LEFT_CENTER,
                        index,
                        FontId::monospace(12.),
                        ink.dim,
                    )
                    .right();
                let owner = path.into_iter().rfind(|&n| data.nodes[n].field().is_none());
                let says = owner.and_then(|n| data.identity(n));
                let itself = owner == Some(n) && says.is_some();
                let room = r.right() - x - 19.;
                if let Some(says) = says
                    && (itself || says != value.trim_matches('"') && room > 120.)
                {
                    let room = if itself { room } else { room * 0.4 };
                    let text = line(ui, &says, 12., room, ink.fg);
                    let at = pos2(x + 9., r.center().y - text.size().y / 2.);
                    x = at.x + text.size().x;
                    p.galley(at, text, ink.fg);
                }
                if value.starts_with("\"#")
                    && let Ok(swatch) = Color32::from_hex(value.trim_matches('"'))
                {
                    p.rect_filled(
                        Rect::from_center_size(pos2(x + 14., r.center().y), vec2(12., 12.)),
                        3,
                        swatch,
                    );
                    x += 21.;
                }
                if !itself {
                    p.text(
                        r.right_center() - vec2(10., 0.),
                        Align2::RIGHT_CENTER,
                        short(&value, ((r.right() - x - 19.) / 7.6) as usize),
                        FontId::monospace(12.),
                        kind(data, n).2,
                    );
                }
                let response = response
                    .on_hover_text(value)
                    .on_hover_cursor(CursorIcon::PointingHand);
                if self.picked(n, response, menu) {
                    pick = Some(n);
                }
            }
        });
        pick
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Value,
    Pointer,
    Text,
}

fn row_menu(row: &Response, text: &'static str) -> Option<Choice> {
    let item = |title, key, choice| Some(Item::new(title, Some(key), choice));
    text_menu::show(
        row,
        &[
            &[
                item("Copy value", keys::COPY, Choice::Value),
                item("Copy JSON pointer", keys::COPY_LOCATION, Choice::Pointer),
            ],
            &[item(text, keys::DEFINITION, Choice::Text)],
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Navigation;
    #[test]
    fn column_scroll_follows_both_edges_and_respects_manual_scroll() {
        let ctx = Context::default();
        let frame = |reveal, manual| {
            let mut offset = 0.;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(240., 160.))),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                let mut area = row_list(ui, "fields", 32., ui.available_height(), reveal);
                if let Some(y) = manual {
                    area = area.vertical_scroll_offset(y);
                }
                let result = area.show_rows(ui, 32., 100, |_, _| {});
                offset = result.state.clamped_offset().y;
            })
            .drop_without_applying_deltas();
            offset
        };
        // Five rows fit. Moving inside the viewport must not shift it.
        assert_eq!(frame(None, Some(320.)), 320.);
        assert_eq!(frame(None, None), 320.);
        assert_eq!(frame(Some(13), None), 320.);
        assert_eq!(frame(Some(15), None), 352.);
        assert_eq!(frame(Some(10), None), 320.);
        assert_eq!(frame(Some(1), None), 32.);
        assert_eq!(frame(Some(99), None), 3040.);
        assert_eq!(frame(Some(0), None), 0.);
    }

    #[test]
    fn single_record_ndjson_has_a_record_column_and_source_coordinates() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [None, Some("// first\n\n  {\"name\":\"A\",}\n".into())],
            "ndjson".into(),
            "UTF-8",
            input::lines_path("test.NDJSON"),
            &|| false,
        )?;
        assert_eq!(e.source(1), (1, 2, 2));
        assert_eq!(e.data.pointer(e.selected), "/0");
        e.restore(&Location {
            path: vec![
                (Part::Item([0; 2]), None),
                (Part::Field("name".into()), None),
            ],
            side: 1,
            changes_only: false,
        });
        assert_eq!(e.source(0), (1, 2, 10));
        assert_eq!(e.data.pointer(e.selected), "/0/name");
        Ok(())
    }

    #[test]
    fn deleted_fields_jump_to_the_old_source_and_restore_by_key() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [
                Some("{\n  \"gone\": 1,\n  \"same\": true\n}".into()),
                Some(r#"{"same":true}"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        assert_eq!(e.source(1), (0, 1, 10));
        let path = e.take_location().unwrap();
        e.select(0);
        e.toggle_changes();
        assert_eq!(e.columns[0].filtered, Some(vec![1]));
        e.restore(&path);
        assert_eq!(e.data.pointer(e.selected), "/gone");
        Ok(())
    }

    #[test]
    fn shifted_records_keep_both_source_addresses() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [
                Some(r#"[{"id":"a","value":0,"gone":true},{"id":"b","value":2}]"#.into()),
                Some(r#"[{"id":"x"},{"id":"a","value":1},{"id":"b","value":3}]"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        assert_eq!(e.changes(), 4);
        e.select_source(0, 0, 13);
        assert_eq!(e.pointer(), "/1/value");
        assert_eq!(resolve(&e.data, "/0/value", 0), Some(e.selected));
        assert_eq!(resolve(&e.data, "/1/value", 1), Some(e.selected));
        assert_eq!(e.source(0), (0, 0, 19));
        assert_eq!(e.source(1), (1, 0, 30));
        let saved = e.take_location().unwrap();
        let mut disk = Explorer::parse(
            [
                None,
                Some(r#"[{"id":"a","value":7},{"id":"b","value":8}]"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        disk.restore(&saved);
        assert_eq!(disk.pointer(), "/0/value");
        assert!(e.step_change(false, true));
        assert_eq!(e.pointer(), "/0/gone");
        let visit = e.take_location().unwrap();
        assert!(e.step_change(false, true));
        assert_eq!(e.pointer(), "/2/value");
        e.restore(&visit);
        assert_eq!(e.pointer(), "/0/gone");
        assert_eq!(e.data.value(e.selected), "true");
        Ok(())
    }

    #[test]
    fn change_stops_follow_paths_and_skip_replaced_subtrees() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [
                Some(r#"{"a":[1,2],"keep":0,"x":{"0":false,"z":1},"gone":{"p":true}}"#.into()),
                Some(r#"{"a":[3,2],"keep":0,"x":["first","second"],"add":[1,2,3]}"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        assert_eq!(e.changes(), 4);
        for at in ["/a/0", "/x", "/gone", "/add", "/a/0"] {
            assert!(e.step_change(false, true));
            assert_eq!(e.pointer(), at);
        }
        assert!(!e.step_change(true, false));
        assert!(e.step_change(true, true));
        assert_eq!(e.pointer(), "/add");
        e.select(e.data.change_at(1));
        assert_eq!(e.data.summary(e.selected), "2 items");
        let object_key = e.navigate(Key::ArrowRight, false).unwrap();
        let item = e.data.items(e.selected).start;
        for target in [item, object_key] {
            e.select(target);
            assert_eq!(e.pointer(), "/x/0");
            assert_eq!(
                resolve(&e.data, &e.pointer(), usize::from(target == item)),
                Some(target)
            );
            let saved = e.take_location().unwrap();
            e.select(0);
            e.restore(&saved);
            assert_eq!(e.selected, target);
            assert_eq!(
                e.navigate(Key::ArrowDown, true),
                (target == item).then_some(item + 1)
            );
        }
        Ok(())
    }

    #[test]
    fn find_starts_from_the_selected_field_but_goes_to_a_pointer() -> anyhow::Result<()> {
        // The older version comes first where the two differ.
        let e = Explorer::parse(
            [
                Some(r#"{"a":[{"x":"hit"}],"b":"hit","c":"hit"}"#.into()),
                Some(r#"{"new":0,"a":[{"x":"hit"},{"x":"hit"}],"c":"hit"}"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        let find = |query: &str, regex: bool, from: &str| {
            let from = (0..2).find_map(|side| resolve(&e.data, from, side));
            let mut pattern = Pattern::default();
            (pattern.query, pattern.regex) = (query.into(), regex);
            let ctx = Context::default();
            let work = search::search(&ctx, e.data.clone(), &pattern, false, from.unwrap());
            let found = loop {
                match work.get() {
                    Some(found) => break found,
                    None => std::thread::yield_now(),
                }
            };
            let next = found.hits.get(found.first).or(found.hits.first());
            (found.hits.len(), next.map(|&id| e.data.pointer(id)))
        };
        let at = |s: &str| Some(s.to_owned());
        assert_eq!(find("hit", false, "/a/0/x"), (4, at("/a/0/x")));
        assert_eq!(find("hit", false, "/a/1"), (4, at("/a/1/x")));
        assert_eq!(find("^hit$", true, "/b"), (4, at("/b")));
        assert_eq!(find("/a/0/x", false, "/c"), (1, at("/a/0/x")));
        Ok(())
    }

    #[test]
    fn traverses_columns_and_holds_path_across_records() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [
                None,
                Some(r#"[{"user":{"name":"A"}},{},{"user":{"name":"B"}}]"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        e.select(e.navigate(Key::ArrowRight, false).unwrap());
        e.select(e.navigate(Key::ArrowRight, false).unwrap());
        assert_eq!(e.data.pointer(e.selected), "/0/user/name");
        assert_eq!(e.columns.len(), 3);
        e.select(e.navigate(Key::ArrowDown, true).unwrap());
        assert_eq!(e.data.pointer(e.selected), "/2/user/name");
        assert!(e.lists_related());
        assert_eq!(e.navigate(Key::ArrowDown, true), None);
        e.select(e.navigate(Key::ArrowLeft, false).unwrap());
        assert_eq!(e.data.pointer(e.selected), "/2/user");
        e.select(e.navigate(Key::ArrowLeft, false).unwrap());
        e.select(e.navigate(Key::ArrowUp, true).unwrap());
        assert_eq!(e.data.pointer(e.selected), "/1");
        assert!(!e.lists_related());
        Ok(())
    }
}
