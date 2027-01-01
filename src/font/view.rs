//! The controls of a font, and its page on screen.
use super::{
    Choice, Look, Note, Preview, Scene, Shown, Turn,
    draw::{self, Drawn, LABEL, TITLE, Window},
};
use crate::{
    document::media::Texture,
    find::{self, Find, Pattern},
    icons::{Icon, Icons},
    keys,
    preferences::{FONT_SIZES, Preferences},
    text_menu::{self, FileAction, Item},
    theme::*,
    view::{
        HEIGHT,
        images::{Files, file_items},
    },
    work::Work,
};
use eframe::{egui::*, egui_wgpu::RenderState};
use std::{fmt::Write, sync::Arc, time::Duration};

pub enum Action {
    Copy(String),
    File(FileAction, usize),
}

#[derive(Clone, Copy)]
enum Choose {
    Character,
    Code,
    Name,
    File(FileAction),
}

const SCROLL_BAR: f32 = 13.;
const AXIS: f32 = 230.;
const ROW: f32 = 30.;

/// As it is written in a text about it.
fn code(code: u32) -> String {
    format!("U+{code:04X}")
}

/// Characters without a meaning of their own, which icon fonts use.
fn private(code: u32) -> bool {
    matches!(code, 0xe000..=0xf8ff | 0xf0000..)
}

// A number as the designer wrote it.
fn plain(value: f32) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl Scene {
    fn label(&self, cell: usize) -> String {
        let found = self.cells[cell];
        let named = || self.glyph_name(cell).map(str::to_owned);
        match found.code {
            Some(c) if private(c) => named().unwrap_or_else(|| code(c)),
            Some(c) => code(c),
            None => named().unwrap_or_else(|| {
                let glyph = found.glyphs[1].or(found.glyphs[0]);
                format!("#{}", glyph.unwrap_or_default())
            }),
        }
    }

    fn character(&self, cell: usize) -> Option<char> {
        self.cells.get(cell)?.code.and_then(char::from_u32)
    }
}

impl Preview {
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        find: &mut Find,
        prefs: &mut Preferences,
        gpu: &RenderState,
        names: [&str; 2],
        active: bool,
        pointer: Option<Pos2>,
        files: &Files,
    ) -> Option<Action> {
        self.arrive(ui.ctx());
        self.search(ui, icons, find);
        ui.spacing_mut().item_spacing.y = 0.;
        self.controls(ui, icons, prefs, active);
        self.axes(ui);
        self.notes(ui, names);

        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let sides: Vec<usize> = (0..2).filter(|&i| self.scene.faces[i].is_some()).collect();
        let width = ((area.width() - SCROLL_BAR) / sides.len() as f32).floor();
        if width < 1. || area.height() < 1. {
            return None;
        }
        let pane = |n: usize| {
            let left = area.left() + n as f32 * width;
            Rect::from_x_y_ranges(left..=left + width, area.y_range())
        };
        let look = Look {
            text: match prefs.specimen.is_empty() {
                true => self.scene.sample.clone(),
                false => prefs.specimen.clone(),
            },
            size: prefs.font_size,
            values: self.values.clone(),
            width,
            ppp: ui.pixels_per_point(),
        };
        let response = ui.interact(area, ui.scope_id().with("glyphs"), Sense::click());
        if ui.rect_contains_pointer(area) {
            let size = prefs.font_size * ui.input(|i| i.zoom_delta());
            prefs.font_size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        }
        let top = self.scroll(ui, area, active);
        self.request(ui.ctx(), gpu, look, top, area.height());
        let Some(shown) = &self.shown else {
            if let Some((_, error)) = &self.failed {
                crate::view::images::problem(ui.painter(), area, error);
                return None;
            }
            // Say nothing about the many that take a moment.
            let wait = Duration::from_millis(150).saturating_sub(self.opened.elapsed());
            if wait.is_zero() {
                paint_spinner(ui, Rect::from_center_size(area.center(), Vec2::splat(18.)));
            } else {
                ui.ctx().request_repaint_after(wait);
            }
            return None;
        };

        let (scene, drawn) = (shown.scene.clone(), &shown.drawn);
        let layout = &drawn.layout;
        let visible = top..top + f64::from(area.height());
        // Of the whole page, so that pictures and labels move together.
        let origin = {
            use emath::GuiRounding;
            let round = |y: f64| ((area.top() as f64 - y) as f32).round_to_pixels(drawn.look.ppp);
            move |y: f64| round(top - y)
        };
        let cell_at = |at: Pos2| {
            let n = ((at.x - area.left()) / width) as usize;
            let side = *sides.get(n)?;
            let y = top + f64::from(at.y - area.top());
            Some((side, layout.cell_at(at.x - pane(n).left(), y)))
        };
        let place = |n: usize, cell: usize| {
            let (x, y) = layout.place(cell)?;
            let corner = pos2(pane(n).left() + x, origin(y));
            Some(Rect::from_min_size(corner, layout.cell))
        };

        let hovered = response
            .hover_pos()
            .filter(|at| area.contains(*at))
            .and_then(cell_at);
        let hovered = hovered.and_then(|(side, cell)| Some((side, cell?)));
        let same = Arc::ptr_eq(&scene, &self.scene);
        let mut action = None;
        for (n, &side) in sides.iter().enumerate() {
            let painter = ui.painter().with_clip_rect(pane(n).intersect(area));
            for cell in layout.cells(&visible) {
                let Some(rect) = place(n, cell) else { continue };
                let (found, marked) = (
                    scene.cells[cell],
                    same && self.finder.marks().binary_search(&cell).is_ok(),
                );
                if marked {
                    painter.rect_filled(rect.shrink(1.), 4, MATCH);
                } else if hovered.is_some_and(|(_, at)| at == cell) {
                    painter.rect_filled(rect.shrink(1.), 4, HOVER);
                }
                if same && self.selected == Some(cell) {
                    let stroke = Stroke::new(1.5, ACCENT);
                    painter.rect_stroke(rect.shrink(1.), 4, stroke, StrokeKind::Inside);
                }
                if found.glyphs[side].is_none() {
                    continue;
                }
                let alone = sides.len() > 1 && found.glyphs[1 - side].is_none();
                let ink = if alone { DIFF[side].sign } else { DIM };
                let text = fit_at(ui, &scene.label(cell), rect.width() - 6., 11.);
                let at = pos2(rect.center().x, rect.bottom() - LABEL / 2.);
                painter.text(
                    at,
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(11.),
                    ink,
                );
            }
            for ((title, _), (_, y)) in scene
                .sections
                .iter()
                .filter(|(_, c)| !c.is_empty())
                .zip(&layout.sections)
            {
                let at = pos2(pane(n).left() + draw::MARGIN, origin(*y));
                if n == 0 && at.y < area.bottom() && at.y + TITLE > area.top() {
                    let font = FontId::new(14., FontFamily::Name(BOLD.into()));
                    painter.text(at, Align2::LEFT_TOP, title, font, FG);
                }
            }
            let (Some(version), Some(texture)) = (&drawn.versions[side], &shown.textures[side])
            else {
                continue;
            };
            let size = vec2(f32::from(version.extent[0]), f32::from(version.extent[1]));
            let corner = pos2(pane(n).left(), origin(drawn.part.start));
            let image = Rect::from_min_size(corner, size / drawn.look.ppp);
            let whole = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
            painter.image(texture.id, image, whole, Color32::WHITE);
            for &cell in version.errors.keys() {
                if let Some(rect) = place(n, cell) {
                    let font = FontId::proportional(20.);
                    let at = rect.center() - vec2(0., LABEL / 2.);
                    painter.text(at, Align2::CENTER_CENTER, "!", font, MINUS);
                }
            }
            if let Some(problem) = &version.problem {
                let room = Rect::from_min_size(
                    pos2(pane(n).left() + draw::MARGIN, origin(4.)),
                    vec2(width - 2. * draw::MARGIN, 16.),
                );
                let text = cut(ui, problem, room.width(), 13., MINUS);
                painter.galley(room.min, text, MINUS);
            }
        }
        if sides.len() > 1 {
            let line = Stroke::new(1., BORDER);
            ui.painter().vline(pane(0).right(), area.y_range(), line);
        }

        if response.clicked() {
            let at = response.interact_pointer_pos().and_then(cell_at);
            let cell = at.and_then(|(_, cell)| cell).filter(|_| same);
            self.moved |= self.selected != cell;
            self.selected = cell;
        }
        if response.secondary_clicked() {
            self.menu = response.interact_pointer_pos().and_then(cell_at);
            if let Some((_, Some(cell))) = self.menu.filter(|_| same) {
                self.selected = Some(cell);
            }
        }
        if text_menu::opened(&response).is_some()
            && let Some((side, cell)) = self.menu
        {
            let cell = cell.filter(|cell| *cell < scene.cells.len());
            let character = cell.and_then(|cell| scene.character(cell));
            let name = cell.and_then(|cell| scene.glyph_name(cell));
            let chosen = text_menu::show(
                &response,
                &[
                    &[
                        character.map(|_| {
                            Item::new("Copy character", Some(keys::COPY), Choose::Character)
                        }),
                        character.map(|c| {
                            Item::new(format!("Copy {}", code(c.into())), None, Choose::Code)
                        }),
                        name.map(|_| Item::new("Copy glyph name", None, Choose::Name)),
                    ],
                    &file_items(files, side, Choose::File),
                ],
            );
            action = match chosen {
                Some(Choose::Character) => character.map(|c| Action::Copy(c.into())),
                Some(Choose::Code) => character.map(|c| Action::Copy(code(c.into()))),
                Some(Choose::Name) => name.map(|name| Action::Copy(name.to_owned())),
                Some(Choose::File(file)) => Some(Action::File(file, side)),
                None => None,
            };
        } else if let Some((side, cell)) = hovered {
            let n = sides.iter().position(|s| *s == side).unwrap_or(0);
            if let Some(rect) = place(n, cell) {
                beside(&response, rect.intersect(area)).show(|ui| {
                    describe(ui, &scene, drawn, cell, names);
                });
            }
        }
        if crate::view::images::copy_requested(ui, active) {
            let under = pointer.filter(|at| area.contains(*at)).and_then(cell_at);
            let cell = self
                .selected
                .or(under.and_then(|(_, cell)| cell))
                .filter(|_| same);
            let text = cell.and_then(|cell| {
                let character = scene.character(cell).map(String::from);
                character.or_else(|| scene.glyph_name(cell).map(str::to_owned))
            });
            action = text.map(Action::Copy).or(action);
        }

        let total = layout.height;
        if let Some(to) = self.bar.whole(ui, area, total, area.height(), top) {
            self.go(to);
            ui.ctx().request_repaint();
        }
        action
    }

    /// Take over what has been read or drawn in the meantime.
    fn arrive(&mut self, ctx: &Context) {
        if let Some(turn) = &mut self.turn {
            if matches!(turn.scene, Work::Empty) {
                let (files, fonts) = (self.files.clone(), self.choices[turn.choice].fonts);
                turn.scene = Work::thread(ctx, move |cancel| {
                    Scene::open(&files, fonts, cancel).map_err(|error| format!("{error:#}"))
                });
            }
            let failed = turn.scene.error().map(str::to_owned);
            let scene = failed.map(Err).or_else(|| turn.scene.take());
            if let Some(scene) = scene {
                let Turn { choice, change, .. } = self.turn.take().unwrap();
                match scene {
                    Ok(scene) => {
                        self.choice = choice;
                        self.scene = Arc::new(scene);
                        self.spot = Default::default();
                        self.selected = None;
                        self.menu = None;
                        self.failed = None;
                        self.finder.refresh();
                        self.moved = true;
                        let last = self.scene.changed.checked_sub(1);
                        if let (Some(back), Some(last)) = (change, last) {
                            self.select(if back { last } else { 0 });
                        }
                    }
                    Err(error) => {
                        self.refused = Some(format!("{}: {error}", self.choices[choice].name));
                    }
                }
            }
        }
        // The picture that it replaces isn't used in this frame any more.
        if let Some(shown) = self.drawing.take() {
            self.shown = Some(shown);
            self.failed = None;
        }
    }

    fn request(&mut self, ctx: &Context, gpu: &RenderState, look: Look, top: f64, height: f32) {
        if self.drawing.pending() {
            return;
        }
        if let Some(error) = self.drawing.error() {
            self.failed = Some((look.clone(), error.to_owned()));
            self.drawing = Work::Empty;
        }
        if self
            .failed
            .as_ref()
            .is_some_and(|(failed, _)| *failed == look)
        {
            return;
        }
        let current = self
            .shown
            .as_ref()
            .filter(|shown| shown.drawn.look == look && Arc::ptr_eq(&shown.scene, &self.scene));
        // Something that changes all the time doesn't get more than it shows.
        let ahead = match (&self.shown, current) {
            (Some(_), None) => 0.,
            _ => height / 2.,
        };
        if let Some(Drawn { layout, part, .. }) = current.map(|shown| &shown.drawn) {
            let near = f64::from(height) / 4.;
            let start = (top - near).max(0.);
            let end = (top + f64::from(height) + near).min(layout.height);
            // A large window may not get more than it needs.
            let full = part.end - part.start < f64::from(height) + near;
            let (start, end) = match full && part.start <= top {
                true => (top, (top + f64::from(height)).min(layout.height)),
                false => (start, end),
            };
            if part.start <= start && end <= part.end + 1. {
                return;
            }
        }
        let window = Window {
            spot: self.spot,
            height,
            ahead,
            most: gpu.device.limits().max_texture_dimension_2d,
        };
        let (scene, gpu) = (self.scene.clone(), gpu.clone());
        self.drawing = Work::thread(ctx, move |cancel| {
            let mut drawn = draw::draw(&scene, look, window, cancel);
            let textures = drawn.versions.each_mut().map(|version| {
                let version = version.as_mut()?;
                let [width, height] = version.extent.map(u32::from);
                let texture = Texture::new(&gpu, width, height, &version.pixels);
                version.pixels = vec![];
                Some(texture)
            });
            Shown {
                scene,
                drawn,
                textures,
            }
        });
    }

    fn go(&mut self, top: f64) {
        if let Some(shown) = &self.shown {
            self.spot = shown.drawn.layout.spot(top);
            self.moved = true;
        }
    }

    /// Returns how far down the window is on the page.
    fn scroll(&mut self, ui: &Ui, area: Rect, active: bool) -> f64 {
        let Some(shown) = &self.shown else {
            return 0.;
        };
        let layout = shown.drawn.layout.clone();
        let same = Arc::ptr_eq(&shown.scene, &self.scene);
        let was = layout.limit(layout.top(self.spot), area.height());
        let mut top = was;
        if ui.rect_contains_pointer(area) {
            top -= f64::from(ui.input(|i| i.smooth_scroll_delta().y));
        }
        let page = f64::from(area.height() - 2. * HEIGHT);
        if active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            let step = 2. * f64::from(HEIGHT);
            let columns = layout.columns as isize;
            let pressed: Vec<_> = ui.input(|i| keys::presses(i).collect());
            for (key, m, _) in pressed {
                if m.any() && !(m.shift_only() && key == Key::Space) {
                    continue;
                }
                let by = match key {
                    Key::ArrowLeft => -1,
                    Key::ArrowRight => 1,
                    Key::ArrowUp => -columns,
                    Key::ArrowDown => columns,
                    _ => 0,
                };
                if let Some(cell) = self.selected.filter(|_| by != 0 && same) {
                    let next = cell.checked_add_signed(by);
                    if let Some(next) = next.filter(|next| *next < self.scene.cells.len()) {
                        self.select(next);
                    }
                    continue;
                }
                match key {
                    Key::ArrowUp => top -= step,
                    Key::ArrowDown => top += step,
                    Key::PageUp => top -= page,
                    Key::PageDown => top += page,
                    Key::Space if m.shift => top -= page,
                    Key::Space => top += page,
                    Key::Home => top = 0.,
                    Key::End => top = layout.height,
                    Key::Escape => {
                        self.moved |= self.selected.take().is_some();
                    }
                    _ => (),
                }
            }
        }
        if same
            && self.reveal
            && let Some((_, y)) = self.selected.and_then(|cell| layout.place(cell))
        {
            self.reveal = false;
            let (height, cell) = (f64::from(area.height()), f64::from(layout.cell.y));
            if y < top || y + cell > top + height {
                top = y - (height - cell).max(0.) / 3.;
            }
        }
        top = layout.limit(top, area.height());
        if top != was {
            self.go(top);
        }
        top
    }

    fn controls(&mut self, ui: &mut Ui, icons: &Icons, prefs: &mut Preferences, active: bool) {
        const SIZES: f32 = 140.;
        let room = ui.available_width() - 24.;
        let several = self.choices.len() > 1;
        let named = !self.scene.instances().is_empty();
        let menus = (usize::from(several) + usize::from(named)) as f32;
        let menu = ((room - SIZES) / (menus + 2.)).clamp(70., 190.);
        // Without enough room beside it, the text gets a row of its own.
        let beside = room - SIZES - menus * (menu + 24.) >= 140.;
        let bar = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            let size = vec2(ui.available_width(), 40.);
            let (row, _) = ui.allocate_exact_size(size, Sense::hover());
            let area = UiBuilder::new()
                .max_rect(row.shrink2(vec2(12., 0.)))
                .layout(Layout::right_to_left(Align::Center));
            ui.scope_builder(area, |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                add(ui);
            });
        };
        if !beside {
            bar(ui, &mut |ui| self.specimen(ui, icons, prefs, active));
        }
        bar(ui, &mut |ui| {
            if named {
                self.named_instances(ui, menu);
            }
            if several {
                self.fonts(ui, menu);
            }
            sizes(ui, icons, prefs);
            if beside {
                self.specimen(ui, icons, prefs, active);
            }
        });
    }

    fn fonts(&mut self, ui: &mut Ui, width: f32) {
        let wanted = self.turn.as_ref().map_or(self.choice, |turn| turn.choice);
        let mut chosen = wanted;
        select(ui, "font", width, &self.choices[wanted].name, |ui| {
            for (i, Choice { name, changed, .. }) in self.choices.iter().enumerate() {
                let name = fit(ui, name, 300.);
                let note = if *changed { "   differs" } else { "" };
                menu_value(ui, &mut chosen, i, (label(name, FG), label(note, DIM)));
            }
        });
        if chosen != wanted {
            self.turn(chosen, None);
        }
    }

    fn named_instances(&mut self, ui: &mut Ui, width: f32) {
        let current = self.instance();
        let mut chosen = current;
        let scene = self.scene.clone();
        let instances = scene.instances();
        let title = current.map_or("Custom", |i| &instances[i].name);
        select(ui, "instance", width, title, |ui| {
            for (i, instance) in instances.iter().enumerate() {
                let values = instance.values.iter();
                let values: Vec<_> = values
                    .map(|(tag, v)| format!("{tag} {}", plain(*v)))
                    .collect();
                let name = fit(ui, &instance.name, 300.);
                menu_value(ui, &mut chosen, Some(i), name).on_hover_text(values.join("\n"));
            }
        });
        if let Some(i) = chosen.filter(|_| chosen != current) {
            for &(tag, value) in &instances[i].values {
                self.set(tag, value);
            }
        }
    }

    fn specimen(&self, ui: &mut Ui, icons: &Icons, prefs: &mut Preferences, active: bool) {
        let id = ui.scope_id().with("specimen");
        let edit = TextEdit::singleline(&mut prefs.specimen)
            .id(id)
            .desired_width(f32::INFINITY)
            .background_color(ui.visuals().widgets.inactive.weak_bg_fill)
            .hint_text(&*self.scene.sample)
            .return_key(None)
            .margin(Margin {
                left: 10,
                right: 29,
                top: 6,
                bottom: 6,
            });
        let field = ui.add(edit);
        let mut clear =
            active && field.lost_focus() && ui.input_mut(|i| keys::consume(i, keys::ESCAPE));
        if !prefs.specimen.is_empty() {
            let at = pos2(field.rect.right() - 15., field.rect.center().y);
            let icon = Rect::from_center_size(at, Vec2::splat(16.));
            let button = ui
                .interact(icon.expand(5.), id.with("clear"), Sense::click())
                .on_hover_cursor(CursorIcon::Default)
                .on_hover_text("Show the usual text   Esc");
            let color = if button.hovered() { FG } else { DIM };
            icons.image(Icon::X, color).paint_at(ui, icon);
            clear |= button.clicked();
        }
        if clear {
            prefs.specimen.clear();
        }
        field.on_hover_text("Type to see your own text");
    }

    fn axes(&mut self, ui: &mut Ui) {
        if self.scene.axes.is_empty() {
            return;
        }
        let scene = self.scene.clone();
        let room = ui.available_width() - 24.;
        let columns = (room / AXIS).floor().max(1.) as usize;
        let columns = columns.min(scene.axes.len().max(3));
        let width = (room / columns as f32).floor();
        let rows = scene.axes.len().div_ceil(columns);
        let most = (ui.available_height() * 0.4).max(ROW);
        let list = ScrollArea::vertical().id_salt("axes").max_height(most);
        list.auto_shrink([false, true]).show(ui, |ui| {
            let size = vec2(ui.available_width(), rows as f32 * ROW + 6.);
            let (area, _) = ui.allocate_exact_size(size, Sense::hover());
            for (i, axis) in scene.axes.iter().enumerate() {
                let corner = area.min
                    + vec2(
                        12. + (i % columns) as f32 * width,
                        (i / columns) as f32 * ROW,
                    );
                let cell = Rect::from_min_size(corner, vec2(width - 18., ROW));
                let here = UiBuilder::new()
                    .max_rect(cell)
                    .id_salt(("axis", i))
                    .layout(Layout::left_to_right(Align::Center));
                ui.scope_builder(here, |ui| {
                    let mut value = self.value(axis);
                    if let Some(value) = axis_control(ui, axis, &mut value) {
                        self.set(axis.tag, value);
                    }
                });
            }
        });
    }

    fn notes(&self, ui: &mut Ui, names: [&str; 2]) {
        let several = self.scene.faces.iter().all(Option::is_some);
        let text = |(note, text): &(Note, String)| match note {
            Note::Problem(side) if several => format!("{}: {text}", names[*side]),
            _ => text.clone(),
        };
        let notes = self.scene.notes.iter();
        let wrong = self.refused.iter().map(|text| (MINUS, text.clone()));
        let notes = wrong.chain(notes.map(|note| {
            let ink = if note.0 == Note::Difference {
                DIM
            } else {
                MINUS
            };
            (ink, text(note))
        }));
        let notes: Vec<_> = notes.collect();
        let all: Vec<_> = notes.iter().map(|(_, text)| text.as_str()).collect();
        let Some((ink, _)) = notes.first() else {
            return;
        };
        let size = vec2(ui.available_width(), 24.);
        let (row, response) = ui.allocate_exact_size(size, Sense::hover());
        let text = cut(ui, &all.join("   ·   "), row.width() - 28., 13., *ink);
        ui.painter()
            .galley(row.left_top() + vec2(14., 2.), text, *ink);
        response.on_hover_text(all.join("\n"));
    }

    fn search(&mut self, ui: &mut Ui, icons: &Icons, find: &mut Find) {
        let here = self.selected.or(self.spot.cell).unwrap_or(0);
        let marked = self.selected;
        let all = &self.scene;
        let scan = |ctx: &Context, pattern: &Pattern, from| {
            let scene = all.clone();
            // A single letter is one to look for, and not a part of names.
            let mut letters = pattern.query.chars();
            let letter = letters
                .next()
                .filter(|_| letters.next().is_none() && !pattern.regex);
            let mut cell = 0;
            let mut text = String::new();
            find::scan::<Vec<usize>>(ctx, pattern, move |found, re, slice| {
                while cell < scene.cells.len() {
                    if slice.checkpoint(cell, || false) {
                        return false;
                    }
                    let matches = if let Some(letter) = letter {
                        scene.character(cell) == Some(letter)
                    } else {
                        text.clear();
                        if let Some(c) = scene.cells[cell].code {
                            // Each on its own line, for ^ and $.
                            let _ = writeln!(text, "{}", code(c));
                        }
                        text.push_str(scene.glyph_name(cell).unwrap_or_default());
                        re.is_match(&text)
                    };
                    if matches {
                        found.hits.push(cell);
                    }
                    cell += 1;
                }
                found.first = found.hits.partition_point(|hit| *hit < from);
                found.ahead = found.hits.get(found.first).copied() != marked;
                true
            })
        };
        let hint = "Find a character, U+ code or glyph name";
        let next: Option<usize> = self.finder.show(ui, icons, find, hint, here, scan);
        if let Some(cell) = next {
            self.select(cell);
        }
    }
}

fn sizes(ui: &mut Ui, icons: &Icons, prefs: &mut Preferences) {
    ui.spacing_mut().item_spacing.x = 2.;
    let mut size = prefs.font_size;
    let larger = icons.button(ui, Icon::Plus, "", false);
    if larger.on_hover_text("Larger").clicked() {
        size *= 1.25;
    }
    let value = DragValue::new(&mut size).speed(0.5).max_decimals(0);
    ui.add_sized(vec2(56., 27.), value.suffix(" px"))
        .on_hover_text("Size of the text and of the glyphs   Ctrl+scroll");
    let smaller = icons.button(ui, Icon::Minus, "", false);
    if smaller.on_hover_text("Smaller").clicked() {
        size /= 1.25;
    }
    prefs.font_size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
    ui.spacing_mut().item_spacing.x = 8.;
}

fn select(ui: &mut Ui, id: &str, width: f32, title: &str, add: impl FnOnce(&mut Ui)) {
    let title = fit(ui, title, width - 34.);
    ComboBox::from_id_salt(id)
        .selected_text(label(title, FG))
        .width(width)
        .height(420.)
        .show_ui(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.;
            add(ui);
        });
}

/// Returns where the reader moves it.
fn axis_control(ui: &mut Ui, axis: &super::Axis, value: &mut f32) -> Option<f32> {
    let before = *value;
    let range = axis.least..=axis.most;
    ui.spacing_mut().item_spacing.x = 6.;
    let room = ui.available_width();
    let name = (room * 0.3).min(110.);
    let help = format!(
        "{} ({})\n{} to {}, usually {}\nDouble-click to go back there",
        axis.name,
        axis.tag,
        plain(axis.least),
        plain(axis.most),
        plain(axis.default)
    );
    let title = fit(ui, &axis.name, name);
    let title = Label::new(label(title, DIM))
        .selectable(false)
        .sense(Sense::click());
    let title = ui.add_sized(vec2(name, ROW), |ui: &mut Ui| {
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(title))
            .inner
    });
    ui.spacing_mut().slider_width = (room - name - 62. - 12.).max(20.);
    let slider = Slider::new(value, range.clone()).show_value(false);
    let slider = ui.add_enabled(axis.least < axis.most, slider);
    let speed = f64::from(axis.most - axis.least) / 400.;
    let number = DragValue::new(value)
        .range(range)
        .speed(speed)
        .custom_formatter(|v, _| plain(v as f32));
    ui.add_sized(vec2(62., 24.), number);
    if title.double_clicked() || slider.double_clicked() {
        *value = axis.default;
    }
    title.on_hover_text(help);
    (*value != before).then_some(*value)
}

fn describe(ui: &mut Ui, scene: &Scene, drawn: &Drawn, cell: usize, names: [&str; 2]) {
    let found = scene.cells[cell];
    if let Some(c) = scene.character(cell) {
        let shown = if c.is_control() || private(c.into()) {
            code(c.into())
        } else {
            format!("{c}   {}", code(c.into()))
        };
        ui.label(shown);
    }
    for side in 0..2 {
        let Some(face) = &scene.faces[side] else {
            continue;
        };
        let both = scene.faces.iter().all(Option::is_some);
        let title = if both {
            format!("{}   ", names[side])
        } else {
            String::new()
        };
        let Some(glyph) = found.glyphs[side] else {
            ui.label(label(format!("{title}not there"), DIM));
            continue;
        };
        let name = face
            .name(glyph)
            .map(|name| format!("{name}   "))
            .unwrap_or_default();
        let font = face.at(&drawn.look.values);
        let advance = font.glyph_metrics().h_advance(glyph.into());
        ui.label(label(
            format!("{title}{name}glyph {glyph}   {} wide", plain(advance)),
            DIM,
        ));
        let errors = drawn.versions[side].as_ref().map(|version| &version.errors);
        if let Some(error) = errors.and_then(|errors| errors.get(&cell)) {
            ui.label(label(error, MINUS));
        }
    }
}
