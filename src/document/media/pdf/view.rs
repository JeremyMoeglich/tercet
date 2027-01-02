//! Scrolling through the pages and drawing those on screen.
use super::{GAP, Preview};
use crate::{
    document::media::{Frames, worker::Worker},
    find::Find,
    icons::{Icon, Icons},
    keys,
    preferences::Preferences,
    text_menu::{self, FileAction, Item},
    theme::{DIFF, DIM, MINUS, PLUS, label},
    view::{
        HEIGHT, Zoom,
        images::{
            CONTROLS, Files, ImageAction, MARGIN, Panes, caption, copy_requested, file_items,
            frame, layout_item, outline, paint_picture, problem,
        },
    },
};
use eframe::egui::*;

#[derive(Clone, Copy)]
enum Choice {
    Text,
    All,
    Copy,
    Zoom,
    Layout,
    File(FileAction),
}

// Where the texture of a page is kept.
fn slot(side: usize, page: usize) -> usize {
    2 * page + side
}

impl Preview {
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        prefs: &mut Preferences,
        worker: &Worker,
        frames: &mut Frames,
        icons: &Icons,
        find: &mut Find,
        names: [&str; 2],
        active: bool,
        pointer: Option<Pos2>,
        files: &Files,
    ) -> Option<ImageAction> {
        self.search(ui, icons, find);
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let (bar, r) = area.split_top_bottom_at_y(area.top() + CONTROLS);
        if r.width() < 1. || r.height() < 1. {
            return None;
        }
        while let Some(found) = self.comparison.as_ref().and_then(|c| c.news()) {
            self.learn(found);
        }
        self.go_on();

        let ppp = ui.pixels_per_point();
        let panes = Panes::new(r, self.compared(), prefs);
        let window = panes.size();
        let fit = panes.fit(self.size, ppp);
        let response = ui.interact(r, ui.scope_id().with("pages"), Sense::click_and_drag());
        let before = self.zoom;
        // Also over the line between two versions.
        if ui.rect_contains_pointer(r)
            && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
        {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            self.zoom.pan += scroll;
            if zoom != 1. {
                let pane = panes.cell(panes.side(pos.x));
                self.zoom.change(fit, zoom, pos - pane.center());
            }
        }
        let on_text = self.select(ui, &response, &panes, ppp);
        if on_text {
            // For the text.
        } else if response.double_clicked() {
            self.zoom.fit();
        } else if response.dragged() {
            self.zoom.pan += response.drag_delta();
        }
        let scale = self.zoom.scale.unwrap_or(fit) / ppp;
        if active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            self.keys(ui, &panes, pointer, window, scale);
        }
        if self.zoom != before {
            // The reader decides where to be from now on.
            self.leave();
        }
        self.settle(window, fit, ppp);
        let before = self.zoom;
        let chosen = self.menu(&response, &panes, prefs, files, fit, ppp);
        self.bar(ui, icons, bar, fit, names);
        if self.zoom != before {
            self.leave();
        }
        let scale = self.settle(window, fit, ppp);
        response.on_hover_and_drag_cursor(if on_text {
            CursorIcon::Text
        } else if ui.input(|i| i.pointer.any_down()) {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        });

        let mut action = self.texts.copied().map(ImageAction::Text);
        let copy = match chosen {
            Some(Choice::Copy) => self.menu,
            Some(Choice::Text) => {
                self.copy_text(ui.ctx());
                None
            }
            _ if copy_requested(ui, active) && self.has_selection() => {
                self.copy_text(ui.ctx());
                None
            }
            _ if copy_requested(ui, active) => {
                self.page_at(&panes, pointer.filter(|at| r.contains(*at)), ppp)
            }
            _ => None,
        };
        if let Some((side, page)) = copy
            && let Some(Ok(picture)) = self.drawings.picture(side, page)
        {
            self.copied.start(slot(side, page));
            action = Some(ImageAction::Copy(picture));
        }
        if let (Some(Choice::File(file)), Some((side, _))) = (chosen, self.menu) {
            action = Some(ImageAction::File(file, side));
        }
        let shown = self.shown(window, scale);
        let mut slots = vec![];
        for i in shown.clone() {
            let row = &self.rows[i];
            for (side, page) in row.pages.into_iter().enumerate() {
                let Some(page) = page else { continue };
                let image = self.place(&panes, i, side, page, ppp);
                let (cell, clip) = (panes.cell(side), panes.clip(side));
                if !image.intersects(clip) {
                    continue;
                }
                let layer = ui.painter().with_clip_rect(clip);
                layer.rect_filled(image, 0, Color32::WHITE);
                let slot = slot(side, page);
                slots.push(slot);
                match self.drawings.picture(side, page) {
                    Some(Ok(picture)) => {
                        paint_picture(&layer, frames, slot, &picture, image, cell);
                    }
                    Some(Err(error)) => problem(&layer, image.intersect(clip), &error),
                    None => (),
                }
                self.paint_text(&layer, i, side, page, image);
                if self.changed(i) == Some(true) {
                    let pair = row.pages[0].zip(row.pages[1]);
                    match pair.map(|(a, b)| self.drawings.difference([a, b])) {
                        Some(Some(Some(found))) => {
                            outline(&layer, &found, side, image, scale, None);
                        }
                        // Not known yet.
                        Some(None) => (),
                        // All of the page.
                        None | Some(Some(None)) => frame(&layer, image, 1., DIFF[side].sign),
                    }
                }
                self.copied.paint(&layer, slot, image);
            }
        }
        frames.keep(|slot| slots.contains(&slot));
        self.draw_ahead(worker, shown, scale * ppp);
        self.scroll_bar(ui, r, window, scale);
        panes.controls(ui, prefs);
        action
    }

    /// Offers what can be done with the page it was opened on.
    fn menu(
        &mut self,
        response: &Response,
        panes: &Panes,
        prefs: &mut Preferences,
        files: &Files,
        fit: f32,
        ppp: f32,
    ) -> Option<Choice> {
        let at = text_menu::opened(response)?;
        if response.secondary_clicked() {
            self.menu = self.page_at(panes, Some(at), ppp);
        }
        // The file has been read again since.
        let (side, page) = self.menu?;
        let drawn = matches!(self.drawings.picture(side, page), Some(Ok(_)));
        let zoomed = self.zoom.scale.is_some() || fit != 1.;
        let selected = self.has_selection();
        let chosen = text_menu::show(
            response,
            &[
                &[
                    selected.then(|| Item::new("Copy", Some(keys::COPY), Choice::Text)),
                    drawn.then(|| {
                        let key = (!selected).then_some(keys::COPY);
                        Item::new("Copy page as a picture", key, Choice::Copy)
                    }),
                    Some(Item::new(
                        "Select all text",
                        Some(keys::SELECT_ALL),
                        Choice::All,
                    )),
                ],
                &[
                    zoomed.then(|| Item::new(self.zoom.switched(), None, Choice::Zoom)),
                    (self.compared()).then(|| layout_item(prefs, Choice::Layout)),
                ],
                &file_items(files, side, Choice::File),
            ],
        );
        match chosen {
            Some(Choice::Zoom) => {
                let anchor = at - panes.cell(panes.side(at.x)).center();
                self.zoom.switch(fit, anchor);
            }
            Some(Choice::Layout) => prefs.wipe ^= true,
            Some(Choice::All) => self.select_all(side),
            Some(Choice::Text | Choice::Copy | Choice::File(_)) | None => (),
        }
        chosen
    }

    /// The version and number of the page at this point or nearest to it, or
    /// else of the one being read.
    fn page_at(&self, panes: &Panes, at: Option<Pos2>, ppp: f32) -> Option<(usize, usize)> {
        let mut found = None;
        let mut least = f32::INFINITY;
        for i in self.shown(self.window, self.scale) {
            for (side, page) in self.rows[i].pages.into_iter().enumerate() {
                let Some(page) = page else { continue };
                let (image, clip) = (self.place(panes, i, side, page, ppp), panes.clip(side));
                let away = match at {
                    _ if !image.intersects(clip) => continue,
                    Some(at) if clip.contains(at) => image.distance_to_pos(at),
                    None if i == self.row => 0.,
                    _ => continue,
                };
                if away <= least {
                    least = away;
                    found = Some((side, page));
                }
            }
        }
        found
    }

    /// Where a page is on screen.
    pub(super) fn place(
        &self,
        panes: &Panes,
        row: usize,
        side: usize,
        page: usize,
        ppp: f32,
    ) -> Rect {
        let middle = self.middle(row, self.scale) - self.middle(self.row, self.scale);
        let pan = self.zoom.pan + vec2(0., middle as f32);
        panes.place(side, self.files.size(side, page), self.scale, pan, ppp)
    }

    fn leave(&mut self) {
        self.stop = None;
        self.search = None;
        self.approach = false;
        self.moved = true;
    }

    fn keys(&mut self, ui: &Ui, panes: &Panes, at: Option<Pos2>, window: Vec2, scale: f32) {
        if ui.input_mut(|i| keys::consume(i, keys::SELECT_ALL)) {
            let page = self.page_at(panes, at, ui.pixels_per_point());
            self.select_all(page.map_or(1, |(side, _)| side));
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.texts.selection = None;
        }
        // A page that fits is turned. Of a larger one, keep some lines in view.
        let fits = self.rows[self.row].size.y * scale <= window.y;
        let page = window.y - 2. * HEIGHT;
        ui.input(|i| {
            for (key, m, _) in keys::presses(i) {
                if m.alt {
                    continue;
                }
                let down = match key {
                    Key::PageDown => true,
                    Key::PageUp => false,
                    Key::Space => !m.shift,
                    Key::ArrowDown | Key::ArrowUp => {
                        let step = 2. * HEIGHT;
                        self.zoom.pan.y += if key == Key::ArrowUp { step } else { -step };
                        continue;
                    }
                    Key::Home | Key::End if !m.shift => {
                        self.turn(if key == Key::Home { 0 } else { usize::MAX });
                        continue;
                    }
                    _ => continue,
                };
                // The one in the middle comes first if part of it was cut off.
                let past = self.zoom.pan.y;
                match (fits, down) {
                    (true, true) => self.turn(self.row + usize::from(past < 1.)),
                    (true, false) => self.turn(self.row.saturating_sub(usize::from(past > -1.))),
                    (false, true) => self.zoom.pan.y -= page,
                    (false, false) => self.zoom.pan.y += page,
                }
            }
        });
    }

    // From the top of the document to the middle of a page, in points.
    fn middle(&self, row: usize, scale: f32) -> f64 {
        let row = &self.rows[row];
        (row.top + f64::from(row.size.y) / 2.) * f64::from(scale)
    }

    fn height(&self, scale: f32) -> f64 {
        let end = self.rows.last().map(|row| row.top + f64::from(row.size.y));
        end.unwrap_or(0.) * f64::from(scale)
    }

    // The first row that ends below this point.
    fn row_at(&self, y: f64, scale: f32) -> usize {
        let end =
            |row: &super::Row| (row.top + f64::from(row.size.y + GAP / 2.)) * f64::from(scale);
        let row = self.rows.partition_point(|row| end(row) <= y);
        row.min(self.rows.len() - 1)
    }

    pub(super) fn shown(&self, window: Vec2, scale: f32) -> std::ops::Range<usize> {
        let middle = self.middle(self.row, scale) - f64::from(self.zoom.pan.y);
        let half = f64::from(window.y / 2.);
        self.row_at(middle - half, scale)..self.row_at(middle + half, scale) + 1
    }

    // A page can be too tall to show all of its differences at once.
    pub(super) fn step_within_page(&mut self, back: bool) -> bool {
        let row = &self.rows[self.row];
        let [Some(a), Some(b)] = row.pages else {
            return false;
        };
        let Some(Some(found)) = self.drawings.difference([a, b]) else {
            return false;
        };
        let half = self.window.y / 2.;
        let from_middle = |place: &Rect| {
            let middle = place.center().y - row.size.y / 2.;
            middle * self.scale + self.zoom.pan.y
        };
        let mut places = found.places.iter();
        let next = if back {
            places.rfind(|place| from_middle(&place.area) < -half)
        } else {
            places.find(|place| from_middle(&place.area) > half)
        };
        if let Some(place) = next {
            self.zoom.pan.y -= from_middle(&place.area);
            self.reveal_sideways(&place.area);
            self.moved = true;
        }
        next.is_some()
    }

    /// Show a part of a page, and stay if it is on screen already.
    pub(super) fn go_to(&mut self, row: usize, place: &Rect) {
        let middle = self.middle(row, self.scale) - self.middle(self.row, self.scale);
        let size = self.rows[row].size;
        let y = (place.center().y - size.y / 2.) * self.scale;
        let now = middle as f32 + y + self.zoom.pan.y;
        if now.abs() > self.window.y / 2. - HEIGHT {
            self.zoom.pan.y = if size.y * self.scale > self.window.y {
                -y
            } else {
                0.
            };
        } else {
            self.zoom.pan.y += middle as f32;
        }
        self.row = row;
        self.leave();
        self.reveal_sideways(place);
    }

    // Prefer where a line starts if not all of it can be seen.
    fn reveal_sideways(&mut self, place: &Rect) {
        let middle = self.rows[self.row].size.x / 2.;
        let [left, right] = [place.left(), place.right()].map(|x| (x - middle) * self.scale);
        let half = self.window.x / 2. - MARGIN;
        let pan = &mut self.zoom.pan.x;
        if left + *pan < -half || right + *pan > half {
            *pan = (-(left + right) / 2.).max(-half - left);
        }
    }

    // Show the page from the top, and as far down as its first difference.
    fn arrive(&mut self, window: Vec2, scale: f32) {
        if !self.approach {
            return;
        }
        let row = &self.rows[self.row];
        let size = row.size * scale;
        let pan = &mut self.zoom.pan;
        pan.y = ((size.y - window.y) / 2. + MARGIN).max(0.);
        self.approach = false;
        if self.stop != Some(self.row) {
            return;
        }
        let (Some(a), Some(b)) = (row.pages[0], row.pages[1]) else {
            return;
        };
        let Some(found) = self.drawings.difference([a, b]) else {
            self.approach = true;
            return;
        };
        if let Some(place) = found.as_ref().and_then(|found| found.places.first()) {
            let place = &place.area;
            let y = (place.center().y - row.size.y / 2.) * scale;
            if size.y > window.y && y + pan.y > window.y / 2. - MARGIN {
                pan.y = -y;
            }
            self.reveal_sideways(place);
        }
    }

    // Stay within the document and count from the page in the middle. Returns
    // the scale in points.
    pub(super) fn settle(&mut self, window: Vec2, fit: f32, ppp: f32) -> f32 {
        self.window = window;
        let scale = self.zoom.scale.unwrap_or(fit) / ppp;
        if self.zoom.scale.is_none() && self.scale > 0. {
            // The window has another size, or another version fits it.
            self.zoom.pan *= scale / self.scale;
        }
        self.scale = scale;
        self.arrive(window, scale);
        let wide = (self.size.x * scale - window.x) / 2. + MARGIN;
        self.zoom.pan.x = self.zoom.pan.x.clamp(-wide.max(0.), wide.max(0.));
        let height = self.height(scale);
        let half = f64::from(window.y / 2. - MARGIN);
        let at = self.middle(self.row, scale) - f64::from(self.zoom.pan.y);
        let to = if height <= half * 2. {
            height / 2.
        } else {
            at.clamp(half, height - half)
        };
        let row = self.row_at(to, scale);
        if row != self.row || to != at {
            self.row = row;
            self.zoom.pan.y = (self.middle(row, scale) - to) as f32;
        }
        scale
    }

    fn scroll_bar(&mut self, ui: &mut Ui, area: Rect, window: Vec2, scale: f32) {
        let margin = f64::from(MARGIN);
        let total = self.height(scale) + 2. * margin;
        if total <= f64::from(window.y) + 1. {
            return;
        }
        let track = area.with_min_x(area.right() - 13.);
        let part = |y: f64| track.top() + (y / total) as f32 * track.height();
        for (side, ink) in DIFF.iter().enumerate() {
            let marked =
                |i: usize| self.changed(i) == Some(true) && self.rows[i].pages[side].is_some();
            let mut i = 0;
            while i < self.rows.len() {
                let start = i;
                while i < self.rows.len() && marked(i) {
                    i += 1;
                }
                if i > start {
                    let edge = |row: usize, y: f32| {
                        let row = &self.rows[row];
                        part((row.top + f64::from(row.size.y * y)) * f64::from(scale) + margin)
                    };
                    let (top, bottom) = (edge(start, 0.), edge(i - 1, 1.));
                    let mark = Rect::from_min_size(
                        pos2(track.left() + 1. + 3. * side as f32, top),
                        vec2(2.5, (bottom - top).max(2.)),
                    );
                    ui.painter().rect_filled(mark, 0, ink.sign);
                }
                i += 1;
            }
        }
        let half = f64::from(window.y / 2.);
        let middle = self.middle(self.row, scale);
        let top = middle - f64::from(self.zoom.pan.y) - half + margin;
        if let Some(to) = self.bar.whole(ui, area, total, window.y, top) {
            self.zoom.pan.y = (middle - (to + half - margin)) as f32;
            self.leave();
            ui.ctx().request_repaint();
        }
    }

    fn bar(&mut self, ui: &mut Ui, icons: &Icons, bar: Rect, fit: f32, names: [&str; 2]) {
        let mut start = bar.left();
        if self.rows.len() > 1 {
            let area = UiBuilder::new()
                .max_rect(bar.shrink2(vec2(8., 0.)))
                .layout(Layout::left_to_right(Align::Center));
            let pages = ui.scope_builder(area, |ui| self.paging(ui, icons));
            start = pages.response.rect.right() + 8.;
        }
        let center = bar.center().x.max(start + Zoom::WIDTH / 2.);
        let controls = Rect::from_center_size(pos2(center, bar.center().y), vec2(Zoom::WIDTH, 28.));
        self.zoom.controls(ui, icons, controls, fit, None);
        if !self.compared() {
            return;
        }
        let mut right = bar.shrink2(vec2(12., 0.));
        right.min.x = controls.right() + 6.;
        let counts = [0, 1].map(|side| self.files.count(side));
        let changed = self.rows.iter().filter(|row| row.changed).count();
        let (summary, short) = match changed {
            _ if self.comparison.is_some() => ("comparing pages".into(), String::new()),
            0 => ("same pages".into(), "same".into()),
            1 => ("1 page differs".into(), "1".into()),
            n => (format!("{n} pages differ"), n.to_string()),
        };
        let (ink, title) = match self.rows[self.row].pages {
            [None, _] => (PLUS, "added page"),
            [_, None] => (MINUS, "removed page"),
            _ => (DIM, ""),
        };
        let long = format!("{title}    {summary}");
        let variants = [long.trim_start(), summary.as_str(), short.as_str()];
        let variants = &variants[if title.is_empty() { 1 } else { 0 }..];
        let [before, after] = names;
        let [a, b] = counts;
        let detail = format!("{summary}\n{before}   {a} pages\n{after}   {b} pages");
        caption(ui, right, true, ink, variants, &detail);
    }

    fn paging(&mut self, ui: &mut Ui, icons: &Icons) {
        ui.spacing_mut().item_spacing.x = 3.;
        let arrow = |ui: &mut Ui, enabled, icon, tip: &str| {
            ui.add_enabled_ui(enabled, |ui| icons.button(ui, icon, "", false))
                .inner
                .on_hover_text(tip)
                .clicked()
        };
        let last = self.rows.len() - 1;
        if arrow(ui, self.row > 0, Icon::ArrowLeft, "Previous page") {
            self.turn(self.row - 1);
        }
        let here = self.rows[self.row].number() + 1;
        let side = if self.files.count(1) > 0 { 1 } else { 0 };
        let count = self.files.count(side);
        let mut page = here;
        ui.add(
            DragValue::new(&mut page)
                .range(1..=count.max(here))
                .speed(0.1)
                .update_while_editing(false),
        )
        .on_hover_text("Go to page · Home and End jump to the first and last pages");
        if page != here {
            self.turn(self.find([Some(page - 1); 2]));
        }
        ui.label(label(format!("of {count}"), DIM));
        if arrow(ui, self.row < last, Icon::ArrowRight, "Next page") {
            self.turn(self.row + 1);
        }
    }
}
