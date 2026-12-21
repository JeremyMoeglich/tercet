//! A local, read-only column browser over the two Git revisions.
pub mod format;
mod index;
pub mod input;
mod preview;
use self::index::{Index, snippet};
use crate::icons::Icon;
use crate::{
    icons::Icons,
    pages::FileInfo,
    paint::{Foil, Surface},
    theme::*,
    transfer::Transfer,
};
use eframe::egui::*;
use std::sync::{Arc, OnceLock};

enum Part {
    Field(Box<str>),
    Item(usize),
}

impl Part {
    fn child(&self, data: &Index, id: usize) -> Option<usize> {
        match self {
            Self::Field(name) => data.nodes[id]
                .children
                .clone()
                .find(|&n| data.nodes[n].key.as_ref() == Some(name)),
            Self::Item(index) => data.items(id).nth(*index),
        }
    }
}

fn resolve(data: &Index, pointer: &str, side: usize) -> Option<usize> {
    let mut id = 0;
    for key in pointer.strip_prefix('/')?.split('/') {
        let part = if data.is_records(id) || data.raw(id, side).starts_with('[') {
            Part::Item(key.parse().ok()?)
        } else {
            Part::Field(key.replace("~1", "/").replace("~0", "~").into())
        };
        id = part.child(data, id)?;
        if data.nodes[id].span[side].is_empty() {
            return None;
        }
    }
    // Reject malformed escapes and non-canonical indices such as 01.
    (data.pointer(id) == pointer).then_some(id)
}

pub struct Location {
    path: Vec<Part>,
    changes_only: bool,
}

pub struct Explorer {
    data: Arc<Index>,
    selected: usize,
    moved: bool,
    columns: Vec<Column>,
    changes_only: bool,
    reveal: bool,
    pub focus_search: bool,
    search: Option<Search>,
    preview: preview::Preview,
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
#[derive(Default)]
struct Search {
    query: String,
    results: Arc<OnceLock<Vec<usize>>>,
    current: Option<usize>,
}

impl Search {
    fn start(&mut self, ctx: &Context, data: &Arc<Index>, changes_only: bool) {
        self.current = None;
        self.results = Arc::default();
        if self.query.is_empty() {
            return;
        }
        let output = Arc::downgrade(&self.results);
        let ctx = ctx.clone();
        let data = data.clone();
        let query = self.query.clone();
        std::thread::spawn(move || {
            // Don't scan a large document on each keystroke.
            if data.nodes.len() > 10000 {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            if output.strong_count() == 0 {
                return;
            }
            // A copied pointer can designate different fields on either
            // side if an object and array exchanged places.
            let mut found = Vec::new();
            for side in [1, 0] {
                if let Some(id) = resolve(&data, &query, side)
                    && (!changes_only || data.nodes[id].changed())
                    && !found.contains(&id)
                {
                    found.push(id);
                }
            }
            if found.is_empty()
                && let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(&query))
                    .case_insensitive(true)
                    .build()
            {
                let paths = query.contains('/');
                for (id, node) in data.nodes.iter().enumerate() {
                    if id % 512 == 0 && output.strong_count() == 0 {
                        return;
                    }
                    if changes_only && !node.changed() {
                        continue;
                    }
                    if pattern.is_match(&data.key(id))
                        || (paths && pattern.is_match(&data.pointer(id)))
                        || !data.is_records(id)
                            && (0..2).any(|s| {
                                let raw = data.raw(id, s);
                                !raw.starts_with(['[', '{'])
                                    && (pattern.is_match(raw)
                                        || raw.contains('\\')
                                            && serde_json::from_str::<String>(raw)
                                                .is_ok_and(|s| pattern.is_match(&s)))
                            })
                    {
                        found.push(id);
                    }
                }
            }
            if let Some(output) = output.upgrade() {
                let _ = output.set(found);
                ctx.request_repaint();
            }
        });
    }

    fn step(&mut self, back: bool) -> Option<usize> {
        let found = self.results.get()?.as_slice();
        let len = found.len();
        if len == 0 {
            return None;
        }
        let i = match (self.current, back) {
            (None, false) => 0,
            (None, true) => len - 1,
            (Some(i), true) => (i + len - 1) % len,
            (Some(i), false) => (i + 1) % len,
        };
        self.current = Some(i);
        Some(found[i])
    }

    fn bar(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        focus: bool,
        data: &Arc<Index>,
        changes: bool,
    ) -> Option<usize> {
        let mut field = TextEdit::singleline(&mut self.query)
            .id_salt("json-find")
            .desired_width((ui.available_width() - 266.).clamp(90., 390.))
            .margin(6)
            .hint_text("Find key, value or /path")
            .show(ui);
        let edit = field.response;
        if focus {
            edit.request_focus();
            field
                .state
                .cursor
                .set_char_range(Some(text::CCursorRange::select_all(&field.galley)));
            field.state.store(ui.ctx(), edit.id);
        }
        if edit.changed() {
            self.start(ui.ctx(), data, changes);
        }
        if self.query.is_empty() {
            return None;
        }
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if enter {
            edit.request_focus();
        }
        let mut select = None;
        if let Some(results) = self.results.get() {
            let len = results.len();
            if len == 0 {
                ui.label(label("No matches", DIM));
            } else {
                let current = self.current.unwrap_or(0);
                ui.label(label(format!("{} / {len}", current + 1), DIM));
                let prev = icons
                    .button(ui, Icon::ArrowUp, "", false)
                    .on_hover_text("Previous match   Shift+F3")
                    .clicked();
                let next = icons
                    .button(ui, Icon::ArrowDown, "", false)
                    .on_hover_text("Next match   F3")
                    .clicked();
                if self.current.is_none() || prev || next || enter {
                    select = self.step(prev || enter && ui.input(|i| i.modifiers.shift));
                }
            }
        } else {
            ui.spinner();
        }
        select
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
        Some(b'[') => ("Array", Icon::Brackets, Color32::from_rgb(140, 193, 248)),
        Some(b'"') => ("String", Icon::Quote, Color32::from_rgb(245, 207, 143)),
        Some(b't' | b'f') => ("Boolean", Icon::ToggleLeft, PLUS),
        Some(b'n') => ("Null", Icon::CircleOff, DIM),
        None => ("Missing", Icon::CircleOff, DIM),
        _ => ("Number", Icon::Hash, Color32::from_rgb(134, 219, 235)),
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

// Scroll only when navigating, so the wheel can still move a column
// independently of its selection. Both lists use contiguous, fixed-height rows.
fn row_list(ui: &Ui, salt: impl AsIdSalt, height: f32, reveal: Option<usize>) -> ScrollArea {
    let list = ScrollArea::vertical().id_salt(&salt);
    let Some(row) = reveal else {
        return list;
    };
    // ScrollArea hashes its salt before passing it to make_persistent_id.
    let id = ui.make_persistent_id(IdSalt::new(salt));
    let offset = scroll_area::State::load(ui.ctx(), id).map_or(0., |s| s.clamped_offset().y);
    let top = row as f32 * height;
    let room = (ui.available_height() - height).max(0.);
    list.vertical_scroll_offset(offset.clamp((top - room).max(0.), top))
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
            moved: false,
            columns: vec![],
            changes_only: false,
            reveal: false,
            focus_search: false,
            search: None,
            preview: Default::default(),
        };
        viewer.select(first);
        Ok(viewer)
    }

    pub fn info(&self) -> (FileInfo, &'static str) {
        (self.data.file_info, self.data.encoding)
    }

    pub fn handles_escape(&self) -> bool {
        self.search.is_some() || self.preview.has_selection()
    }

    pub fn take_location(&mut self) -> Option<Location> {
        if !std::mem::take(&mut self.moved) {
            return None;
        }
        let path = self
            .data
            .path(self.selected)
            .into_iter()
            .skip(1)
            .map(|id| {
                let node = &self.data.nodes[id];
                match &node.key {
                    Some(key) => Part::Field(key.clone()),
                    None => Part::Item(id - self.data.items(node.parent).start),
                }
            })
            .collect();
        Some(Location {
            path,
            changes_only: self.changes_only,
        })
    }

    pub fn restore(&mut self, location: &Location) {
        self.changes_only = location.changes_only && self.changes() != 0;
        self.columns.clear();
        let mut id = 0;
        for key in &location.path {
            let Some(next) = key.child(&self.data, id) else {
                break;
            };
            if self.changes_only && !self.data.nodes[next].changed() {
                break;
            }
            id = next;
        }
        self.select(id);
        self.moved = false;
    }

    pub fn select_source(&mut self, side: usize, line: usize, column: usize) {
        self.select(self.data.at_source(side, line, column));
    }

    pub fn source(&self, preferred: usize) -> (usize, usize, usize) {
        let span = &self.data.nodes[self.selected].span;
        let side = if span[preferred].is_empty() {
            1 - preferred
        } else {
            preferred
        };
        let before = &self.data.source[side][..span[side].start];
        let line = before.bytes().filter(|&b| b == b'\n').count();
        let col = before.rsplit('\n').next().unwrap().encode_utf16().count();
        (side, line, col)
    }

    pub fn changes(&self) -> u32 {
        self.data.nodes[0].changes.end
    }

    pub fn step_change(&mut self, back: bool) {
        let count = self.changes();
        if count == 0 {
            return;
        }
        let first = self.data.nodes[self.selected].changes.start;
        let direct =
            self.data.nodes[self.selected].changed() && !self.data.shared_container(self.selected);
        let i = if back {
            first.checked_sub(1).unwrap_or(count - 1)
        } else {
            (first + u32::from(direct)) % count
        };
        self.select(self.data.change_at(i));
    }

    pub fn step_match(&mut self, back: bool) {
        let Some(search) = self.search.as_mut().filter(|s| !s.query.is_empty()) else {
            self.focus_search = true;
            return;
        };
        if let Some(id) = search.step(back) {
            self.select(id);
        }
    }

    pub fn copy_value(&self, ctx: &Context, transfer: &mut Transfer) {
        let data = &self.data;
        let id = self.selected;
        let side = usize::from(!data.nodes[id].span[1].is_empty());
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
        self.reveal = true;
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

    fn toggle_changes(&mut self, ctx: &Context) {
        self.changes_only = !self.changes_only;
        self.columns.clear();
        let mut id = self.selected;
        while self.changes_only && id != 0 && !self.data.nodes[id].changed() {
            id = self.data.nodes[id].parent;
        }
        self.select(id);
        if let Some(search) = &mut self.search {
            search.start(ctx, &self.data, self.changes_only);
        }
    }

    fn navigate(&self, key: Key, alt: bool) -> Option<usize> {
        let data = &self.data;
        let node = &data.nodes[self.selected];
        if alt && matches!(key, Key::ArrowUp | Key::ArrowDown) {
            let path = data.path(self.selected);
            let at = self.array(&path)?;
            let range = data.items(path[at]);
            let item = path[at + 1];
            let candidate = |next| {
                let field = data.related(next, &path[at + 2..]).unwrap_or(next);
                (!self.changes_only || data.nodes[field].changed()).then_some(field)
            };
            return if key == Key::ArrowUp {
                (range.start..item).rev().find_map(candidate)
            } else {
                (item + 1..range.end).find_map(candidate)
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
            Key::Home => 0,
            Key::End => siblings.len() - 1,
            _ => return None,
        };
        siblings.get(index)
    }

    fn array(&self, path: &[usize]) -> Option<usize> {
        path.windows(2)
            .rposition(|pair| self.data.nodes[pair[1]].key.is_none())
    }

    fn controls(&mut self, ui: &mut Ui, icons: &Icons) {
        let compact = ui.available_width() < 630.;
        let searching = self.search.is_some();
        if icons
            .button(
                ui,
                Icon::Search,
                if compact { "" } else { "Find" },
                searching,
            )
            .on_hover_text("Find key, value or JSON pointer   Ctrl+F")
            .clicked()
        {
            self.focus_search = !searching;
            self.search = None;
        }
        if !self.data.compare {
            return;
        }
        let count = self.changes();
        if count == 0 {
            ui.label(label("No field changes", DIM));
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
        for (back, icon, name) in [
            (false, Icon::ChevronDown, "Next changed field   Ctrl+Down"),
            (true, Icon::ChevronUp, "Previous changed field   Ctrl+Up"),
        ] {
            if icons
                .button(ui, icon, "", false)
                .on_hover_text(format!("{name}\n{text}"))
                .clicked()
            {
                self.step_change(back);
            }
        }
        let width = measure(ui, &format!("{count} changes"))
            .max(measure(ui, &format!("{count} / {count}")))
            + 4.;
        if ui.available_width() > 340. + width {
            ui.add_sized([width, 27.], Label::new(label(text, DIM)).truncate());
            ui.separator();
        }
        let mut only = self.changes_only;
        if ui.checkbox(&mut only, label("Changes only", FG)).changed() {
            self.toggle_changes(ui.ctx());
        }
    }

    fn breadcrumbs(&self, ui: &mut Ui, icons: &Icons, path: &[usize]) -> Option<usize> {
        let data = &self.data;
        let mut pick = None;
        let mut budget = ui.available_width() - 88.;
        let mut start = path.len();
        // Keep the selected key, collapsing older parents into one menu.
        while start > 1 {
            let key = short(&data.key(path[start - 1]), 64);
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
                    if ui.button(short(&data.key(id), 36)).clicked() {
                        pick = Some(id);
                        ui.close();
                    }
                }
            });
        }
        for &id in &path[start..] {
            let (r, _) = ui.allocate_exact_size(vec2(10., 16.), Sense::hover());
            icons.paint(ui.painter(), Icon::ChevronRight, r.center(), 13., DIM);
            let name = short(&data.key(id), 64);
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

    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        transfer: &mut Transfer,
        active: bool,
    ) {
        let active = active && !Popup::is_any_open(ui.ctx());
        if active && !ui.ctx().egui_wants_keyboard_input() {
            ui.input(|input| {
                for event in &input.events {
                    let Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                    else {
                        continue;
                    };
                    if matches!(
                        key,
                        Key::ArrowUp
                            | Key::ArrowDown
                            | Key::ArrowLeft
                            | Key::ArrowRight
                            | Key::Home
                            | Key::End
                    ) {
                        if let Some(n) = self.navigate(*key, modifiers.alt) {
                            self.select(n);
                        }
                        // A wheel scroll can hide even the first or last item.
                        self.reveal = true;
                    }
                }
            });
        }
        if active && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.search = None;
        }
        let mut pick = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.);
                self.controls(ui, icons);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_space(6.);
                    pick = self.breadcrumbs(ui, icons, &self.data.path(self.selected));
                });
            });
        });
        if self.focus_search {
            self.search.get_or_insert_default();
        }
        if let Some(search) = &mut self.search {
            let close = ui
                .horizontal(|ui| {
                    ui.add_space(8.);
                    ui.spacing_mut().item_spacing.x = 3.;
                    pick = search
                        .bar(
                            ui,
                            icons,
                            std::mem::take(&mut self.focus_search),
                            &self.data,
                            self.changes_only,
                        )
                        .or(pick);
                    icons
                        .button(ui, Icon::X, "", false)
                        .on_hover_text("Close find   Esc")
                        .clicked()
                })
                .inner;
            if close {
                self.search = None;
            }
        }
        if let Some(n) = pick.take() {
            self.select(n);
        }
        let path = self.data.path(self.selected);
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        if !area.is_positive() {
            return;
        }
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
        for (i, column) in self.columns.iter().enumerate().skip(start) {
            let x = (i - start) as f32 * column_width;
            let mut child = panel(column.parent, x, column_width);
            let selected = path.get(i + 1).copied();
            if let Some(hit) = self.column(&mut child, icons, foil, column, selected) {
                pick = Some(hit);
            }
        }
        let mut child = panel(usize::MAX, width, inspector);
        if let Some(hit) = self.inspector(&mut child, icons, foil, transfer, &path) {
            pick = Some(hit);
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
    }

    fn column(
        &self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        column: &Column,
        selected: Option<usize>,
    ) -> Option<usize> {
        const H: f32 = 32.;
        let data = &self.data;
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.), Sense::hover());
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
        let list = row_list(ui, "fields", H, reveal);
        let mut pick = None;
        list.show_rows(ui, H, column.len(), |ui, range| {
            for i in range {
                let id = column.get(i).unwrap();
                let n = &data.nodes[id];
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), H), Sense::click());
                let p = ui.painter().with_clip_rect(r);
                let on_path = selected == Some(id);
                let ink = foil.row(
                    &p,
                    Surface::Field,
                    r,
                    id == self.selected,
                    on_path || response.hovered(),
                );
                let (_, icon, color) = kind(data, id);
                let center = r.left_center();
                let status = change(n).map_or(ink.dim, |(_, color)| {
                    p.rect_filled(Rect::from_min_size(r.min, vec2(2., H)), 0, color);
                    color
                });
                icons.paint(&p, icon, center + vec2(17., 0.), 14., color);
                let key = data.key(id);
                let title = fit(ui, &short(&key, 128), r.width() * 0.46);
                let end = p
                    .text(
                        center + vec2(32., 0.),
                        Align2::LEFT_CENTER,
                        title,
                        FontId::proportional(13.),
                        ink.fg,
                    )
                    .right();
                let right = r.right_center() - vec2(27., 0.);
                let summary = data.summary(id);
                p.text(
                    right,
                    Align2::RIGHT_CENTER,
                    short(&summary, ((right.x - end - 12.) / 7.6).max(1.) as usize),
                    FontId::monospace(12.),
                    status,
                );
                if !n.children.is_empty() {
                    icons.paint(
                        &p,
                        Icon::ChevronRight,
                        r.right_center() - vec2(13., 0.),
                        14.,
                        ink.dim,
                    );
                }
                if response
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(format!("{}   {}", snippet(&key), summary))
                    .clicked()
                {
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
        path: &[usize],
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
        let at = self.array(path);
        let limit = (ui.available_height() * if at.is_some() { 0.55 } else { 1. }).max(80.);
        self.preview.show(ui, icons, transfer, data, id, limit);
        let Some(level) = at else {
            return pick;
        };
        let siblings = data.items(path[level]);
        let tail = &path[level + 2..];
        ui.add_space(5.);
        ui.separator();
        ui.label(label(
            format!(
                "{}    ·    {}",
                if !tail.is_empty() {
                    "Related values"
                } else if data.is_records(path[level]) {
                    "Records"
                } else {
                    "Array items"
                },
                siblings.len()
            ),
            FG,
        ))
        .on_hover_text("Alt + Up / Down follows this path across records");
        ui.spacing_mut().item_spacing.y = 0.;
        const H: f32 = 29.;
        let reveal = self.reveal.then_some(path[level + 1] - siblings.start);
        let related = row_list(ui, ("related", path[level]), H, reveal);
        related.show_rows(ui, H, siblings.len(), |ui, range| {
            for i in range {
                let item = siblings.start + i;
                let field = data.related(item, tail);
                let target = field.unwrap_or(item);
                let enabled = !self.changes_only || data.nodes[target].changed();
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), H), Sense::click());
                let p = ui.painter().with_clip_rect(r);
                let ink = foil.row(
                    &p,
                    Surface::Field,
                    r,
                    false,
                    path[level + 1] == item || response.hovered(),
                );
                if let Some((_, color)) = field.and_then(|n| change(&data.nodes[n])) {
                    p.rect_filled(Rect::from_min_size(r.min, vec2(2., H)), 0, color);
                }
                let value = field
                    .map(|n| data.summary(n))
                    .unwrap_or_else(|| "Missing".into());
                let x = p
                    .text(
                        r.left_center() + vec2(8., 0.),
                        Align2::LEFT_CENTER,
                        format!("[{i}]"),
                        FontId::monospace(12.),
                        ink.dim,
                    )
                    .right();
                let mut x = x;
                if !tail.is_empty()
                    && let Some(name) = data.identity(item)
                    && name != value
                    && r.right() - x > 140.
                {
                    let display = short(
                        name.trim_matches('"'),
                        ((r.right() - x) * 0.4 / 7.5) as usize,
                    );
                    x = p
                        .text(
                            pos2(x + 9., r.center().y),
                            Align2::LEFT_CENTER,
                            display,
                            FontId::proportional(12.),
                            ink.fg,
                        )
                        .right();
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
                let color = if enabled {
                    field.map_or(ink.dim, |n| kind(data, n).2)
                } else {
                    ink.dim
                };
                p.text(
                    r.right_center() - vec2(10., 0.),
                    Align2::RIGHT_CENTER,
                    short(&value, ((r.right() - x - 19.) / 7.6) as usize),
                    FontId::monospace(12.),
                    color,
                );
                if enabled
                    && response
                        .on_hover_text(value)
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                {
                    pick = Some(target);
                }
            }
        });
        pick
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                let mut area = row_list(ui, "fields", 32., reveal);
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
            path: vec![Part::Item(0), Part::Field("name".into())],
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
        e.toggle_changes(&Context::default());
        assert_eq!(e.columns[0].filtered, Some(vec![1]));
        e.restore(&path);
        assert_eq!(e.data.pointer(e.selected), "/gone");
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
            e.step_change(false);
            assert_eq!(e.pointer(), at);
        }
        e.step_change(true);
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
    fn traverses_columns_and_holds_path_across_records() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [
                None,
                Some(r#"[{"user":{"name":"A"}},{"user":{"name":"B"}}]"#.into()),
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
        assert_eq!(e.data.pointer(e.selected), "/1/user/name");
        assert_eq!(e.navigate(Key::ArrowDown, true), None);
        e.select(e.navigate(Key::ArrowLeft, false).unwrap());
        assert_eq!(e.data.pointer(e.selected), "/1/user");
        Ok(())
    }
}
