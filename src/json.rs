//! A local, read-only column browser over the two Git revisions.
mod index;
use self::index::{Index, snippet};
use crate::{
    icons::Icons,
    pages::FileType,
    paint::{Foil, Surface},
    theme::*,
    transfer::Transfer,
};
use eframe::egui::*;
use lucide_static_svg::Icon;
use std::sync::{Arc, OnceLock};

pub struct Explorer {
    data: Arc<Index>,
    selected: usize,
    columns: Vec<Column>,
    changes_only: bool,
    reveal: bool,
    pub focus_search: bool,
    search: Search,
}
struct Column {
    parent: usize,
    members: Vec<usize>,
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
            let mut found = Vec::new();
            if let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(&query))
                .case_insensitive(true)
                .build()
            {
                let paths = query.contains('/');
                for (id, node) in data.nodes.iter().enumerate() {
                    if id % 512 == 0 && output.strong_count() == 0 {
                        return;
                    }
                    if changes_only && !node.changed {
                        continue;
                    }
                    if pattern.is_match(&data.key(id))
                        || (paths && pattern.is_match(&data.pointer(id)))
                        || (0..2).any(|s| {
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

    fn bar(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        focus: bool,
        data: &Arc<Index>,
        changes: bool,
    ) -> Option<usize> {
        let edit = ui.add(
            TextEdit::singleline(&mut self.query)
                .id_salt("json-find")
                .desired_width((ui.available_width() - 200.).clamp(90., 245.))
                .margin(6)
                .hint_text("Find key, value or /path"),
        );
        if focus {
            edit.request_focus();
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
                    .on_hover_text("Previous match")
                    .clicked();
                let next = icons
                    .button(ui, Icon::ArrowDown, "", false)
                    .on_hover_text("Next match")
                    .clicked();
                if self.current.is_none() || prev || next || enter {
                    let i = if prev || enter && ui.input(|i| i.modifiers.shift) {
                        (current + len - 1) % len
                    } else if next || enter {
                        (current + 1) % len
                    } else {
                        0
                    };
                    self.current = Some(i);
                    select = Some(results[i]);
                }
            }
        } else {
            ui.spinner();
        }
        if icons
            .button(ui, Icon::X, "", false)
            .on_hover_text("Clear search")
            .clicked()
        {
            *self = Self::default();
        }
        select
    }
}

fn kind(raw: &str) -> (&'static str, Icon, Color32) {
    match raw.as_bytes().first() {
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

impl Explorer {
    pub fn parse(
        data: [Option<String>; 2],
        file_type: FileType,
        encoding: &'static str,
        cancel: &impl Fn() -> bool,
    ) -> anyhow::Result<Self> {
        let data = Arc::new(Index::parse(data, file_type, encoding, cancel)?);
        let root = &data.nodes[0];
        let first = root
            .children
            .clone()
            .find(|&id| data.nodes[id].changed)
            .or_else(|| root.children.clone().next())
            .unwrap_or(0);
        let mut viewer = Self {
            data,
            selected: 0,
            columns: vec![],
            changes_only: false,
            reveal: false,
            focus_search: false,
            search: Search::default(),
        };
        viewer.select(first);
        Ok(viewer)
    }

    pub fn info(&self) -> (FileType, &'static str) {
        (self.data.file_type, self.data.encoding)
    }

    pub fn searching(&self) -> bool {
        !self.search.query.is_empty()
    }

    pub fn remember(&self) -> Vec<String> {
        self.data
            .path(self.selected)
            .into_iter()
            .skip(1)
            .map(|id| self.data.key(id).into_owned())
            .collect()
    }

    pub fn restore(&mut self, path: &[String]) {
        let mut id = 0;
        for key in path {
            let children = self.data.nodes[id].children.clone();
            let next = if self.data.value(id).starts_with('[') {
                key.parse()
                    .ok()
                    .and_then(|index| children.into_iter().nth(index))
            } else {
                children.into_iter().find(|&n| self.data.key(n) == *key)
            };
            let Some(next) = next else { break };
            id = next;
        }
        self.select(id);
    }

    fn source(&self) -> (usize, bool) {
        let span = &self.data.nodes[self.selected].span;
        let base = span[1].is_empty();
        let side = usize::from(!base);
        let line = self.data.source[side].as_bytes()[..span[side].start]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        (line, base)
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    fn select(&mut self, id: usize) {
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
                let members = children
                    .filter(|&n| !self.changes_only || self.data.nodes[n].changed)
                    .collect();
                self.columns.push(Column { parent, members });
            }
            keep += 1;
        }
        self.columns.truncate(keep);
    }

    fn toggle_changes(&mut self, ctx: &Context) {
        self.changes_only = !self.changes_only;
        self.columns.clear();
        let mut id = self.selected;
        while self.changes_only && id != 0 && !self.data.nodes[id].changed {
            id = self.data.nodes[id].parent;
        }
        self.select(id);
        self.search.start(ctx, &self.data, self.changes_only);
    }

    fn navigate(&self, key: Key, alt: bool) -> Option<usize> {
        let data = &self.data;
        let node = &data.nodes[self.selected];
        if alt && matches!(key, Key::ArrowUp | Key::ArrowDown) {
            let path = data.path(self.selected);
            let at = self.array(&path)?;
            let range = data.nodes[path[at]].children.clone();
            let item = path[at + 1];
            let next = if key == Key::ArrowUp {
                item.checked_sub(1)?
            } else {
                item + 1
            };
            return range
                .contains(&next)
                .then(|| data.related(next, &path[at + 2..]).unwrap_or(next))
                .filter(|&n| !self.changes_only || data.nodes[n].changed);
        }
        if key == Key::ArrowLeft {
            return Some(node.parent);
        }
        if key == Key::ArrowRight || self.selected == 0 {
            return self
                .columns
                .iter()
                .find(|c| c.parent == self.selected)?
                .members
                .first()
                .copied();
        }
        let siblings = &self
            .columns
            .iter()
            .find(|c| c.parent == node.parent)?
            .members;
        let pos = siblings.binary_search(&self.selected).ok()?;
        match key {
            Key::ArrowUp => siblings.get(pos.checked_sub(1)?),
            Key::ArrowDown => siblings.get(pos + 1),
            Key::Home => siblings.first(),
            Key::End => siblings.last(),
            _ => None,
        }
        .copied()
    }

    fn array(&self, path: &[usize]) -> Option<usize> {
        path.windows(2)
            .rposition(|pair| self.data.value(pair[0]).starts_with('['))
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        transfer: &mut Transfer,
        active: bool,
    ) -> Option<(usize, bool)> {
        let mut source = false;
        if active && !ui.ctx().egui_wants_keyboard_input() {
            ui.input(|input| {
                for event in &input.events {
                    if let Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                    {
                        match key {
                            Key::F12 => source = true,
                            Key::ArrowUp
                            | Key::ArrowDown
                            | Key::ArrowLeft
                            | Key::ArrowRight
                            | Key::Home
                            | Key::End => {
                                if let Some(n) = self.navigate(*key, modifiers.alt) {
                                    self.select(n);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            });
        }
        if active && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.search = Default::default();
        }
        let mut pick = None;
        ui.horizontal(|ui| {
            ui.add_space(6.);
            icons.paint(
                ui.painter(),
                Icon::Search,
                ui.cursor().min + vec2(8., 14.),
                15.,
                DIM,
            );
            ui.add_space(18.);
            pick = self.search.bar(
                ui,
                icons,
                std::mem::take(&mut self.focus_search),
                &self.data,
                self.changes_only,
            );
            if self.data.compare && button(ui, "Changes only", self.changes_only).clicked() {
                self.toggle_changes(ui.ctx());
            }
        });
        if let Some(n) = pick.take() {
            self.select(n);
        }
        let path = self.data.path(self.selected);
        let data = &self.data;
        ui.horizontal(|ui| {
            ui.add_space(4.);
            let mut budget = ui.available_width() - 134.;
            let mut start = path.len();
            while start > 1 {
                let size = short(&data.key(path[start - 1]), 24).chars().count() as f32 * 8. + 42.;
                if budget < size && start < path.len() {
                    break;
                }
                budget -= size;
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
                let (r, _) = ui.allocate_exact_size(vec2(12., 16.), Sense::hover());
                icons.paint(ui.painter(), Icon::ChevronRight, r.center(), 13., DIM);
                if button(ui, short(&data.key(id), 24), id == self.selected).clicked() {
                    pick = Some(id);
                }
            }
            if icons
                .button(ui, Icon::Copy, "", false)
                .on_hover_text("Copy JSON pointer")
                .clicked()
            {
                ui.ctx().copy_text(data.pointer(self.selected));
            }
            if icons
                .button(ui, Icon::CodeXml, "", false)
                .on_hover_text("Show in JSON source   F12")
                .clicked()
            {
                source = true;
            }
        });
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        if !area.is_positive() {
            return None;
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
        self.reveal = false;
        if let Some(n) = pick {
            self.select(n);
        }
        source.then(|| self.source())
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
        let (title, icon, color) = kind(data.value(column.parent));
        icons.paint(p, icon, bar.left_center() + vec2(18., 0.), 16., color);
        let title = if column.parent == 0 {
            title.into()
        } else {
            short(
                &data.key(column.parent),
                ((bar.width() - 126.) / 7.) as usize,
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
            column.members.len(),
            FontId::monospace(12.),
            DIM,
        );
        if column.members.is_empty() {
            ui.add_space(10.);
            ui.label(label("  No matching changes", DIM));
            return None;
        }
        let mut list = ScrollArea::vertical().id_salt("fields");
        if self.reveal
            && let Some(pos) = selected.and_then(|id| column.members.binary_search(&id).ok())
        {
            let height = ui.available_height();
            let offset = scroll_area::State::load(ui.ctx(), ui.make_persistent_id("fields"))
                .map_or(0., |s| s.clamped_offset().y);
            let y = pos as f32 * H;
            if y < offset || y + H > offset + height {
                list = list.vertical_scroll_offset((y - height * 0.4).max(0.));
            }
        }
        let mut pick = None;
        list.show_rows(ui, H, column.members.len(), |ui, range| {
            for &id in &column.members[range] {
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
                let raw = data.value(id);
                let (_, icon, color) = kind(raw);
                let center = r.left_center();
                let status = if n.span[0].is_empty() {
                    PLUS
                } else if n.span[1].is_empty() {
                    MINUS
                } else {
                    ACCENT
                };
                if n.changed {
                    p.rect_filled(Rect::from_min_size(r.min, vec2(2., H)), 0, status);
                }
                icons.paint(&p, icon, center + vec2(17., 0.), 14., color);
                let key = data.key(id);
                let title = short(&key, ((r.width() * 0.46) / 7.5) as usize);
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
                    if n.changed { status } else { ink.dim },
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
        &self,
        ui: &mut Ui,
        icons: &Icons,
        foil: &Foil,
        transfer: &mut Transfer,
        path: &[usize],
    ) -> Option<usize> {
        let id = self.selected;
        let data = &self.data;
        let node = &data.nodes[id];
        let raw = data.value(id);
        let (ty, icon, color) = kind(raw);
        let mut pick = None;
        let bounds = ui.max_rect();
        ui.painter().rect_filled(bounds.shrink(1.), 0, PANEL);
        let mut inner = ui.new_child(UiBuilder::new().max_rect(bounds.shrink2(vec2(13., 8.))));
        let ui = &mut inner;
        ui.spacing_mut().item_spacing.y = 5.;
        ui.horizontal(|ui| {
            ui.add(icons.image(icon, color));
            ui.label(label(ty, color));
            if node.changed {
                let (name, c) = if node.span[0].is_empty() {
                    ("Added", PLUS)
                } else if node.span[1].is_empty() {
                    ("Deleted", MINUS)
                } else {
                    ("Modified", ACCENT)
                };
                ui.label(label(name, c));
            }
        });
        ui.add(Label::new(RichText::new(short(&data.key(id), 110)).size(17.).strong()).wrap());
        ui.add_space(3.);
        let at = self.array(path);
        let show_both = data.compare && node.changed && node.span.iter().all(|s| !s.is_empty());
        let limit = (ui.available_height() * if at.is_some() { 0.49 } else { 0.95 }).max(80.);
        ScrollArea::vertical()
            .id_salt(("json-preview", id))
            .max_height(limit)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for side in 0..2 {
                    let value = data.raw(id, side);
                    if value.is_empty() || side == 0 && !show_both && !node.span[1].is_empty() {
                        continue;
                    }
                    let c = if node.changed {
                        if side == 0 { MINUS } else { PLUS }
                    } else {
                        DIM
                    };
                    ui.horizontal(|ui| {
                        ui.label(label(
                            if !data.compare || !node.changed {
                                "Value"
                            } else if side == 0 {
                                "Previous"
                            } else {
                                "Current"
                            },
                            c,
                        ));
                        if icons
                            .button(ui, Icon::Copy, "", false)
                            .on_hover_text("Copy original JSON")
                            .clicked()
                        {
                            transfer.raw(
                                ui.ctx(),
                                data.source[side].clone(),
                                node.span[side].clone(),
                            );
                        }
                    });
                    let text = if value.len() > 4096 {
                        format!("{}…", &value[..value.floor_char_boundary(4096)])
                    } else {
                        serde_json::from_str::<String>(value).unwrap_or_else(|_| value.to_owned())
                    };
                    if text.starts_with('#')
                        && let Ok(swatch) = Color32::from_hex(&text)
                    {
                        let (r, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 42.), Sense::hover());
                        ui.painter().rect_filled(r, 5, swatch);
                    } else if (text.starts_with("https://") || text.starts_with("http://"))
                        && let Ok(url) = url::Url::parse(&text)
                        && let Some(host) = url.host_str()
                    {
                        ui.label(label(host, ACCENT));
                    }
                    Frame::new()
                        .fill(FIELD)
                        .inner_margin(9)
                        .corner_radius(5)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                Label::new(
                                    RichText::new(if text.is_empty() {
                                        "\"\"".into()
                                    } else {
                                        text
                                    })
                                    .monospace()
                                    .color(CODE),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        });
                }
            });
        let Some(level) = at else {
            return pick;
        };
        let siblings = data.nodes[path[level]].children.clone();
        let tail = &path[level + 2..];
        ui.add_space(5.);
        ui.separator();
        ui.label(label(
            format!(
                "{}    ·    {}",
                if tail.is_empty() {
                    "Array items"
                } else {
                    "Related values"
                },
                siblings.len()
            ),
            FG,
        ))
        .on_hover_text("Alt + Up / Down follows this path across records");
        ui.spacing_mut().item_spacing.y = 0.;
        let mut related = ScrollArea::vertical().id_salt(("related", path[level]));
        if self.reveal {
            related = related.vertical_scroll_offset(
                ((path[level + 1] - siblings.start) as f32 * 29. - ui.available_height() * 0.4)
                    .max(0.),
            );
        }
        related.show_rows(ui, 29., siblings.len(), |ui, range| {
            for i in range {
                let item = siblings.start + i;
                let field = data.related(item, tail);
                let target = field.unwrap_or(item);
                let enabled = !self.changes_only || data.nodes[target].changed;
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 29.), Sense::click());
                let p = ui.painter().with_clip_rect(r);
                let ink = foil.row(
                    &p,
                    Surface::Field,
                    r,
                    false,
                    path[level + 1] == item || response.hovered(),
                );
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
                    field.map_or(ink.dim, |n| kind(data.value(n)).2)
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
    fn deleted_fields_jump_to_the_old_source_and_restore_by_key() -> anyhow::Result<()> {
        let mut e = Explorer::parse(
            [
                Some("{\n  \"gone\": 1,\n  \"same\": true\n}".into()),
                Some(r#"{"same":true}"#.into()),
            ],
            Default::default(),
            "UTF-8",
            &|| false,
        )?;
        assert_eq!(e.source(), (1, true));
        let path = e.remember();
        e.select(0);
        e.toggle_changes(&Context::default());
        assert_eq!(e.columns[0].members, vec![1]);
        e.restore(&path);
        assert_eq!(e.data.pointer(e.selected), "/gone");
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
