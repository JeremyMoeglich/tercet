use super::*;
use crate::{
    document::media::{
        Frames, Media, Picture, Pictures, Pixels,
        difference::{Difference, Place, order},
        svg,
        worker::Worker,
    },
    icons::{Icon, Icons},
    keys,
    text_menu::{self, FileAction, Item},
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    #[default]
    Dark,
    Light,
    Checker,
}

/// Around a picture that fits.
pub const MARGIN: f32 = 24.;

/// The height of the controls of a picture.
pub const CONTROLS: f32 = 40.;

impl Background {
    fn paint(self, painter: &Painter, icons: &Icons, rect: Rect, step: f32) {
        match self {
            Self::Dark => painter.rect_filled(rect, 0, BORDER),
            Self::Light => painter.rect_filled(rect, 0, Color32::WHITE),
            Self::Checker => painter.image(
                icons.checker.id(),
                rect,
                // Anchor to the viewport so the pattern stays aligned across the wipe.
                Rect::from_min_size(rect.min / step, rect.size() / step),
                Color32::WHITE,
            ),
        };
    }

    fn controls(&mut self, ui: &mut Ui, icons: &Icons) {
        ui.add_space(6.);
        for (color, name) in [
            (Self::Dark, "Dark"),
            (Self::Light, "Light"),
            (Self::Checker, "Checkerboard"),
        ] {
            let (r, response) = ui.allocate_exact_size(Vec2::splat(22.), Sense::click());
            if response.clicked() {
                *self = color;
            }
            color.paint(ui.painter(), icons, r.shrink(3.), 8.);
            if *self == color || response.hovered() {
                let stroke = Stroke::new(1.5, if *self == color { ACCENT } else { DIM });
                ui.painter().rect_stroke(r, 3, stroke, StrokeKind::Inside);
            }
            response.on_hover_text(format!("{name} background"));
        }
    }
}

/// How large something is shown, and where.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Zoom {
    /// Physical display pixels per source pixel. None tracks the available pane.
    pub scale: Option<f32>,
    /// From the middle of the pane to that of the picture.
    pub pan: Vec2,
}

impl Zoom {
    /// The width of its controls without a background.
    pub const WIDTH: f32 = 162.;

    pub fn change(&mut self, fit: f32, factor: f32, anchor: Vec2) {
        let old = self.scale.unwrap_or(fit);
        let new = (old * factor).clamp(fit.min(1.) / 8., fit.max(128.));
        self.pan = anchor + (self.pan - anchor) * (new / old);
        self.scale = Some(new);
    }

    pub fn fit(&mut self) {
        *self = Self::default();
    }

    /// What `switch` leads to.
    pub fn switched(&self) -> &'static str {
        if self.scale.is_some() {
            "Fit in window"
        } else {
            "Actual size"
        }
    }

    /// Between all of it and its actual size, where the anchor stays in place.
    pub fn switch(&mut self, fit: f32, anchor: Vec2) {
        if self.scale.is_some() {
            return self.fit();
        }
        self.change(fit, fit.recip(), anchor);
        self.scale = Some(1.);
    }

    // The image can go anywhere as long as an edge of it stays in reach.
    fn hold(&mut self, pane: Vec2, image: Vec2) {
        let limit = (pane + image) * 0.5 - image.min(Vec2::splat(48.));
        self.pan = self.pan.clamp(-limit, limit);
    }

    pub fn controls(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        row: Rect,
        fit: f32,
        background: Option<&mut Background>,
    ) {
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 2.;
                if icons
                    .button(ui, Icon::Minus, "", false)
                    .on_hover_text("Zoom out")
                    .clicked()
                {
                    self.change(fit, 0.8, Vec2::ZERO);
                }
                let pct = self.scale.unwrap_or(fit) * 100.;
                let text = if pct < 10. {
                    format!("{pct:.1}%")
                } else {
                    format!("{pct:.0}%")
                };
                let actual = self.scale == Some(1.);
                let scale = Button::new(label(text, FG))
                    .selected(background.is_none() && actual)
                    .frame_when_inactive(false)
                    .stroke(Stroke::NONE);
                let reset = ui
                    .add_sized(vec2(60., 27.), scale)
                    .on_hover_text("Zoom to 100%")
                    .clicked();
                if icons
                    .button(ui, Icon::Plus, "", false)
                    .on_hover_text("Zoom in")
                    .clicked()
                {
                    self.change(fit, 1.25, Vec2::ZERO);
                }
                if reset
                    || background.is_some()
                        && button(ui, "1:1", actual)
                            .on_hover_text("Actual size · one image pixel per screen pixel")
                            .clicked()
                {
                    self.scale = Some(1.);
                    self.pan = Vec2::ZERO;
                }
                let fits = background.is_none() || self.pan == Vec2::ZERO;
                if button(ui, "Fit", fits && self.scale.is_none())
                    .on_hover_text("Fit in the window · double-click")
                    .clicked()
                {
                    self.fit();
                }
                if let Some(background) = background {
                    background.controls(ui, icons);
                }
            },
        );
    }
}

#[derive(Default)]
pub struct ImageZoom {
    at: Zoom,
    // The difference last stepped to. It stays marked, and is where the next
    // step starts, wherever the reader goes from there.
    place: Option<Rect>,
    // Go there once the size of the pane is known.
    approach: bool,
    // The space that both versions share, and where each starts in it.
    size: Vec2,
    corners: [Option<Vec2>; 2],
    copied: Flash,
}

// How far to zoom in from the whole picture to look at one place.
fn closer(place: &Rect, size: Vec2) -> f32 {
    0.4 * (size / place.size()).min_elem()
}

impl ImageZoom {
    // Leave out a place that fills most of the picture. Going there would show
    // the same thing again.
    fn places(images: &Pictures) -> impl DoubleEndedIterator<Item = &Rect> {
        let size = images.size();
        let places = images.difference().map(|d| &d.places[..]);
        places
            .unwrap_or_default()
            .iter()
            .map(|place| &place.area)
            .filter(move |place| closer(place, size) > 1.)
    }

    pub fn has_places(images: &Pictures) -> bool {
        Self::places(images).next().is_some()
    }

    /// Go to the next place where the two pictures differ, if there is one.
    pub fn step(&mut self, images: &Pictures, back: bool, wrap: bool) -> bool {
        let here = self.place.filter(|_| !wrap);
        let here = here.as_ref().map(order);
        let mut places = Self::places(images);
        let next = if back {
            places.rfind(|place| here.is_none_or(|here| order(place) < here))
        } else {
            places.find(|place| here.is_none_or(|here| order(place) > here))
        };
        self.place = next.copied().or(self.place);
        self.approach |= next.is_some();
        next.is_some()
    }
}

/// Where two versions are on screen: next to each other, or on top of each
/// other with a line between them that the reader wipes across.
pub struct Panes {
    area: Rect,
    line: f32,
    split: bool,
    wipe: bool,
    margin: f32,
}

impl Panes {
    pub fn new(area: Rect, both: bool, prefs: &Preferences) -> Self {
        let wipe = both && prefs.wipe;
        Self {
            area,
            line: if wipe {
                area.left() + area.width() * prefs.wipe_at
            } else {
                divider_position(area, prefs.divider)
            },
            split: both && !wipe,
            wipe,
            margin: MARGIN,
        }
    }

    /// The middle of this is the middle of the picture.
    pub fn cell(&self, side: usize) -> Rect {
        if self.split {
            pane(self.area, self.line, side)
        } else {
            self.area
        }
    }

    /// The part that belongs to one version.
    pub fn clip(&self, side: usize) -> Rect {
        if self.wipe {
            pane(self.area, self.line, side)
        } else {
            self.cell(side)
        }
    }

    pub fn side(&self, x: f32) -> usize {
        usize::from(x > self.line)
    }

    pub fn size(&self) -> Vec2 {
        self.cell(0).size().min(self.cell(1).size())
    }

    /// The scale at which all of a picture can be seen.
    pub fn fit(&self, size: Vec2, ppp: f32) -> f32 {
        let room = (self.size() - Vec2::splat(2. * self.margin)).max(Vec2::splat(1.));
        (room / size).min_elem() * ppp
    }

    /// Where something of this size is while it is this far from the middle.
    pub fn place(&self, side: usize, size: Vec2, scale: f32, pan: Vec2, ppp: f32) -> Rect {
        use emath::GuiRounding;
        // Keep 1:1 exact at fractional display scales, even on odd-sized panes.
        let display = (size * scale)
            .round_to_pixels(ppp)
            .max(Vec2::splat(1. / ppp));
        let origin = self.cell(side).center() + pan - display * 0.5;
        Rect::from_min_size(origin.round_to_pixels(ppp), display)
    }

    pub fn controls(&self, ui: &Ui, prefs: &mut Preferences) {
        let (r, x) = (self.area, self.line);
        if self.split {
            split_divider(ui, r, x, &mut prefs.divider);
        }
        if !self.wipe {
            return;
        }
        let handle = Rect::from_x_y_ranges(x - 7. ..=x + 7., r.y_range());
        let res = ui
            .interact(handle, ui.scope_id().with("wipe"), Sense::click_and_drag())
            .on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
        if res.double_clicked() {
            prefs.wipe_at = 0.5;
            ui.ctx().request_repaint();
        } else if res.dragged()
            && let Some(pos) = res.interact_pointer_pos()
        {
            prefs.wipe_at = ((pos.x - r.left()) / r.width()).clamp(0., 1.);
            ui.ctx().request_repaint();
        }
        let p = ui.painter();
        p.vline(x, r.y_range(), Stroke::new(1.5, ACCENT));
        // Out of the way of a difference in the middle.
        p.rect_filled(
            Rect::from_center_size(pos2(x, r.bottom() - 36.), vec2(6., 30.)),
            3,
            ACCENT,
        );
    }
}

/// Paint the part of a picture that is in the cell.
pub fn paint_picture(
    painter: &Painter,
    frames: &mut Frames,
    slot: usize,
    picture: &Arc<Picture>,
    image: Rect,
    cell: Rect,
) {
    use emath::GuiRounding;
    let ppp = painter.pixels_per_point();
    // Scrolling reuses a texture that has all of it.
    let small = (image.size() * ppp).max_elem() <= svg::MAX_EDGE as f32;
    let crop = if small {
        image
    } else {
        image.intersect(cell).round_to_pixels(ppp)
    };
    if !image.intersects(cell) || !crop.is_positive() {
        return;
    }
    if let Pixels::Preview(preview) = &picture.pixels {
        let unit = image.size() / picture.size;
        let visible = image.intersect(cell).translate(-image.min.to_vec2());
        preview.look(Rect::from_min_max(
            (visible.min.to_vec2() / unit).to_pos2(),
            (visible.max.to_vec2() / unit).to_pos2(),
        ));
    }
    match frames.draw(slot, picture, image, crop, ppp) {
        Ok(id) => {
            let whole = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
            painter.image(id, crop, whole, Color32::WHITE);
        }
        Err(err) => problem(painter, image.intersect(cell), &format!("{err:#}")),
    }
}

pub fn problem(painter: &Painter, area: Rect, text: &str) {
    let font = FontId::proportional(13.);
    let text = painter.layout(text.to_owned(), font, MINUS, area.width() - 8.);
    let place = Align2::CENTER_CENTER.anchor_size(area.center(), text.size());
    painter.galley(place.min, text, MINUS);
}

/// Outline where one version differs from the other. `room` is where both have
/// space on screen.
pub fn outline(
    painter: &Painter,
    difference: &Difference,
    side: usize,
    room: Rect,
    scale: f32,
    current: Option<Rect>,
) {
    for Place { area: place, faint } in &difference.places {
        let corner = |at: Pos2| room.min + at.to_vec2() * scale;
        let area = Rect::from_min_max(corner(place.min), corner(place.max)).expand(3.);
        // Stay visible however small the place is on screen.
        let area = Rect::from_center_size(area.center(), area.size().max(Vec2::splat(12.)));
        let width = if current == Some(*place) { 2. } else { 1. };
        let ink = if *faint { DIM } else { DIFF[side].sign };
        frame(painter, area, width, ink);
    }
}

/// An outline that stands out from whatever is behind it.
pub fn frame(painter: &Painter, area: Rect, width: f32, ink: Color32) {
    let edge = Stroke::new(width + 2., Color32::from_black_alpha(150));
    for stroke in [edge, Stroke::new(width, ink)] {
        painter.rect_stroke(area, 2, stroke, StrokeKind::Middle);
    }
}

pub fn copy_requested(ui: &Ui, active: bool) -> bool {
    active
        && !ui.ctx().egui_wants_keyboard_input()
        && !Popup::is_any_open(ui.ctx())
        && ui.input(|i| i.events.contains(&Event::Copy))
}

/// The menu entry for the other way to show two versions.
pub fn layout_item<A>(prefs: &Preferences, action: A) -> Item<A> {
    let title = if prefs.wipe {
        "Compare side by side"
    } else {
        "Compare with wipe"
    };
    Item::new(title, Some(keys::SPLIT), action)
}

/// What can be done with each version outside of Tercet.
pub type Files = [Vec<Item<FileAction>>; 2];

pub fn file_items<A>(
    files: &Files,
    side: usize,
    action: impl Fn(FileAction) -> A,
) -> Vec<Option<Item<A>>> {
    let items = files[side].iter().cloned();
    items.map(|item| Some(item.map(&action))).collect()
}

/// Marks for a moment which picture was copied.
#[derive(Default)]
pub struct Flash(Option<(usize, Instant)>);

impl Flash {
    pub fn start(&mut self, slot: usize) {
        self.0 = Some((slot, Instant::now()));
    }

    pub fn paint(&mut self, painter: &Painter, slot: usize, image: Rect) {
        let Some((_, since)) = self.0.filter(|(copied, _)| *copied == slot) else {
            return;
        };
        let left = Duration::from_millis(700).saturating_sub(since.elapsed());
        if left.is_zero() {
            self.0 = None;
            return;
        }
        painter.ctx().request_repaint_after(left);
        let area = image.intersect(painter.clip_rect()).shrink(2.);
        let stroke = Stroke::new(4., ACCENT);
        painter.rect_stroke(area, 0, stroke, StrokeKind::Middle);
    }
}

pub struct ImageView<'a> {
    pub images: &'a mut Pictures,
    pub names: [&'a str; 2],
    pub active: bool,
    /// Also while the window ignores it because of a key.
    pub pointer: Option<Pos2>,
    /// In full screen, the controls lie over the picture. This is their opacity.
    pub full: Option<f32>,
    pub files: Files,
}

pub enum ImageAction {
    /// A version to use somewhere else.
    Copy(Arc<Picture>),
    /// What is selected, or why it can't be read.
    Text(Result<String, String>),
    /// Turn it on or off.
    FullScreen,
    /// For one of the versions.
    File(FileAction, usize),
}

fn dimensions(picture: &Picture) -> String {
    format!("{} × {}", picture.size.x, picture.size.y)
}

/// What the menu of a picture or video offers.
#[derive(Clone, Copy)]
enum Choice {
    Copy,
    Play,
    Listen,
    Zoom,
    Layout,
    Pixels,
    FullScreen,
    File(FileAction),
}

impl ImageView<'_> {
    fn result(&self) -> Option<String> {
        let difference = self.images.difference()?;
        let pics = || self.images.pics.iter().flatten();
        Some(match difference.places.len() {
            0 if pics().any(|pic| pic.reduced().is_some()) => "looks the same".into(),
            0 if pics().any(|pic| pic.animated) => "same first frame".into(),
            0 if !self.same_size() => "otherwise the same".into(),
            0 => "same pixels".into(),
            _ if difference.faint() => "differs faintly".into(),
            1 => "1 difference".into(),
            n => format!("{n} differences"),
        })
    }

    fn same_size(&self) -> bool {
        let [a, b] = &self.images.pics;
        a.as_ref().map(|pic| pic.size) == b.as_ref().map(|pic| pic.size)
    }

    /// What was chosen for the version that the menu was opened on.
    fn menu(
        &self,
        response: &Response,
        side: usize,
        prefs: &Preferences,
        zoom: &Zoom,
        fit: f32,
    ) -> Option<Choice> {
        let both = self.images.pics.iter().all(Option::is_some);
        let player = match &self.images.media {
            Media::Video(player) => Some(player),
            _ => None,
        };
        let copy = if player.is_some() {
            "Copy frame"
        } else {
            "Copy picture"
        };
        let full = if self.full.is_some() {
            "Leave full screen"
        } else {
            "Full screen"
        };
        text_menu::show(
            response,
            &[
                &[(self.images.pics[side].is_some())
                    .then(|| Item::new(copy, Some(keys::COPY), Choice::Copy))],
                &[
                    player.map(|p| Item::new(p.toggle_title(), Some(keys::PLAY), Choice::Play)),
                    player.and_then(|p| listen_item(p, side, self.names[side], Choice::Listen)),
                ],
                &[
                    (zoom.scale.is_some() || fit != 1.)
                        .then(|| Item::new(zoom.switched(), None, Choice::Zoom)),
                    self.images.pics[side].as_ref().and_then(|pic| {
                        pic.drawing()?;
                        let title = match prefs.pixels {
                            true => "Show sharp at any size".to_owned(),
                            false => format!("Show in {} pixels", dimensions(pic)),
                        };
                        Some(Item::new(title, None, Choice::Pixels))
                    }),
                    both.then(|| layout_item(prefs, Choice::Layout)),
                    Some(Item::new(full, Some(keys::FULL_SCREEN), Choice::FullScreen)),
                ],
                &file_items(&self.files, side, Choice::File),
            ],
        )
    }

    fn bar(
        &self,
        ui: &mut Ui,
        icons: &Icons,
        view: &mut View,
        prefs: &mut Preferences,
        bar: Rect,
        fit: f32,
    ) {
        let all = bar.width() > 276.;
        let size = vec2(if all { 276. } else { Zoom::WIDTH }, 28.);
        let controls = Rect::from_center_size(bar.center(), size);
        let background = all.then_some(&mut prefs.background);
        view.zoom.at.controls(ui, icons, controls, fit, background);
        let margin = bar.shrink2(vec2(12., 0.));
        let mut right = margin;
        right.min.x = controls.right() + 6.;
        let drawing = (self.images.pics.iter().flatten()).find(|pic| pic.drawing().is_some());
        if let Some(pic) = drawing.filter(|_| all && right.width() > 180.) {
            let (area, rest) = right.split_left_right_at_x(right.left() + 84.);
            right = rest;
            let about = format!(
                "Show the {} pixels that this drawing has at its own size",
                dimensions(pic)
            );
            ui.put(area, Checkbox::new(&mut prefs.pixels, label("Pixels", FG)))
                .on_hover_text(about);
        }
        let both = self.images.pics.iter().all(Option::is_some);
        let result = self.result();
        let mut left = margin;
        left.max.x = controls.left() - 6.;
        for (i, pic) in self.images.pics.iter().enumerate() {
            let Some(pic) = pic else { continue };
            let n = self.images.file_info.bytes[i].unwrap_or_default();
            let mut dimensions = dimensions(pic);
            if pic.reduced().is_some() {
                dimensions += " reduced";
            }
            let name = self.names[i];
            let size = size_label(n);
            let end = both && i == 1;
            // Two of the same dimensions leave room for this instead.
            let result = result.as_ref().filter(|_| end);
            let fact = match result {
                Some(result) if self.same_size() => result.clone(),
                Some(result) => format!("{dimensions}    {result}"),
                None => dimensions.clone(),
            };
            let info = format!("{fact}    {size}");
            let title = format!("{name}    {info}");
            let short = result.map_or(&*size, |result| result);
            let variants = [title.as_str(), &info, &fact, short, &size];
            let mut detail = format!("{name}    {dimensions}   ·   {n} bytes");
            if let Some(result) = result {
                detail += &format!("   ·   {result}");
            }
            if let Some(size) = pic.reduced() {
                let (w, h) = (size.x, size.y);
                detail += &format!("\nReduced to {w} × {h} to fit in graphics memory");
            }
            caption(
                ui,
                if end { right } else { left },
                end,
                DIM,
                &variants[usize::from(!both)..],
                &detail,
            );
        }
    }

    pub fn show(
        self,
        ui: &mut Ui,
        view: &mut View,
        prefs: &mut Preferences,
        worker: &Worker,
        frames: &mut Frames,
        icons: &Icons,
    ) -> anyhow::Result<Option<ImageAction>> {
        use emath::GuiRounding;
        self.images.advance(ui.ctx())?;
        if let Media::Video(player) = &mut self.images.media
            && !player.visual
        {
            return Ok(super::audio::show(
                ui,
                icons,
                player,
                &mut prefs.volume,
                self.names,
                &self.files,
                self.active,
            ));
        }
        let pics = &self.images.pics;
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let (bar, below) = area.split_top_bottom_at_y(area.top() + CONTROLS);
        let r = if self.full.is_some() { area } else { below };
        if r.width() < 1. || r.height() < 1. {
            return Ok(None);
        }
        let ppp = ui.pixels_per_point();
        let both = pics.iter().all(Option::is_some);
        let mut panes = Panes::new(r, both, prefs);
        if self.full.is_some() {
            panes.margin = 0.;
        }
        let size = self.images.size();
        if size.x <= 0. || size.y <= 0. {
            return Ok(None);
        }
        let fit = panes.fit(size, ppp);
        let zoom = &mut view.zoom;
        // A version of another size leaves the rest where it is.
        let corner = |i: usize| pics[i].is_some().then(|| self.images.corner(i));
        let corners = [0, 1].map(corner);
        if let Some(moved) = (0..2).find_map(|i| Some(corners[i]? - zoom.corners[i]?)) {
            let scale = zoom.at.scale.unwrap_or_default() / ppp;
            zoom.at.pan += ((size - zoom.size) / 2. - moved) * scale;
            zoom.place = zoom.place.map(|place| place.translate(moved));
        }
        (zoom.size, zoom.corners) = (size, corners);
        if std::mem::take(&mut zoom.approach)
            && let Some(place) = zoom.place
        {
            zoom.at.fit();
            let scale = (fit * closer(&place, size)).min(4. * ppp);
            if scale > fit {
                zoom.at.scale = Some(scale);
                zoom.at.pan = (size * 0.5 - place.center().to_vec2()) * scale / ppp;
            }
        }
        let response = ui.interact(r, ui.scope_id().with("image-pan"), Sense::click_and_drag());
        // Also over the line between two versions.
        if ui.rect_contains_pointer(r)
            && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
        {
            // The wheel zooms with and without Ctrl.
            let speed = ui.ctx().options(|o| o.input_options.scroll_zoom_speed);
            let factor = ui.input(|i| (i.smooth_scroll_delta.y * speed).exp() * i.zoom_delta());
            if factor != 1. {
                let pane = panes.cell(panes.side(pos.x));
                zoom.at.change(fit, factor, pos - pane.center());
            }
        }
        let mut action = None;
        if response.double_clicked() {
            if zoom.at == Zoom::default() {
                action = Some(ImageAction::FullScreen);
            }
            zoom.at.fit();
        } else if response.dragged() {
            zoom.at.pan += response.drag_delta();
        }
        let last = usize::from(pics[1].is_some());
        let side = |at: Pos2| if both { panes.side(at.x) } else { last };
        let mut copied = None;
        if copy_requested(ui, self.active) {
            let pointer = self.pointer.filter(|at| r.contains(*at));
            copied = Some(pointer.map_or(last, side));
        }
        if let Some(at) = text_menu::opened(&response) {
            let side = side(at);
            match self.menu(&response, side, prefs, &zoom.at, fit) {
                Some(Choice::Copy) => copied = Some(side),
                Some(Choice::Zoom) => zoom.at.switch(fit, at - panes.cell(side).center()),
                Some(Choice::Layout) => prefs.wipe ^= true,
                Some(Choice::Pixels) => prefs.pixels ^= true,
                Some(Choice::FullScreen) => action = Some(ImageAction::FullScreen),
                Some(Choice::File(file)) => action = Some(ImageAction::File(file, side)),
                Some(choice @ (Choice::Play | Choice::Listen)) => {
                    if let Media::Video(player) = &mut self.images.media {
                        match choice {
                            Choice::Play => player.toggle(),
                            _ => player.listen(side),
                        }
                        ui.ctx().request_repaint();
                    }
                }
                None => (),
            }
        }
        if let Some(side) = copied {
            zoom.copied.start(side);
            action = self.images.pics[side].clone().map(ImageAction::Copy);
        }
        let scale = zoom.at.scale.unwrap_or(fit) / ppp;
        zoom.at.hold(panes.size(), size * scale);
        response.on_hover_and_drag_cursor(if ui.input(|i| i.pointer.any_down()) {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        });
        let images = &*self.images;
        for (i, pic) in images.pics.iter().enumerate() {
            let Some(pic) = pic else { continue };
            let room = panes.place(i, size, scale, zoom.at.pan, ppp);
            let start = room.min + images.corner(i) * scale;
            let extent = (pic.size * scale).round_to_pixels(ppp);
            let extent = extent.max(Vec2::splat(1. / ppp));
            let image = Rect::from_min_size(start.round_to_pixels(ppp), extent);
            let (cell, layer) = (panes.cell(i), ui.painter().with_clip_rect(panes.clip(i)));
            if images.transparent() {
                let area = image.intersect(cell);
                if area.is_positive() {
                    prefs.background.paint(&layer, icons, area, 20.);
                }
            }
            let shown = pic.fixed.get().filter(|_| prefs.pixels).unwrap_or(pic);
            paint_picture(&layer, frames, i, shown, image, cell);
            if let Some(difference) = images.difference() {
                outline(&layer, difference, i, room, scale, zoom.place);
            }
            zoom.copied.paint(&layer, i, image);
        }
        // What was painted tells which part is missing.
        let drawn = images.pics.iter().flatten();
        worker.request(if prefs.pixels {
            drawn.filter_map(svg::fix).collect()
        } else {
            drawn
                .flat_map(|pic| svg::refine(pic, scale * ppp))
                .collect()
        });
        panes.controls(ui, prefs);

        let mut ui = ui.new_child(UiBuilder::new().max_rect(bar));
        match self.full {
            Some(0.) => ui.set_invisible(),
            Some(opacity) => {
                ui.set_opacity(opacity);
                ui.painter().rect_filled(bar, 0, PANEL);
                // What misses a button must not reach the picture behind it.
                ui.interact(bar, ui.scope_id().with("bar"), Sense::click_and_drag());
            }
            None => (),
        }
        let (bar, corner) = bar.split_left_right_at_x(bar.right() - 38.);
        if let Media::Video(player) = &mut self.images.media {
            let volume = &mut prefs.volume;
            media_bar(&mut ui, icons, player, volume, bar, self.names, self.active);
        } else {
            self.bar(&mut ui, icons, view, prefs, bar, fit);
        }
        let (icon, name, key) = if self.full.is_some() {
            (Icon::Minimize, "Leave full screen", keys::ESCAPE)
        } else {
            (Icon::Maximize, "Full screen", keys::FULL_SCREEN)
        };
        let corner = UiBuilder::new()
            .max_rect(corner)
            .layout(Layout::left_to_right(Align::Center));
        let pressed = ui.scope_builder(corner, |ui| {
            let key = ui.ctx().format_shortcut(&key);
            let button = icons.button(ui, icon, "", false);
            button.on_hover_text(format!("{name}   {key}")).clicked()
        });
        if pressed.inner {
            action = Some(ImageAction::FullScreen);
        }
        Ok(action)
    }
}

/// Hear this version, or nothing. None if there is nothing to hear.
pub(super) fn listen_item<A>(
    player: &crate::document::media::video::Player,
    side: usize,
    name: &str,
    action: A,
) -> Option<Item<A>> {
    let on = player.sound(side)?;
    let both = player.tracks().iter().all(Option::is_some);
    let mute = Some(keys::MUTE);
    (player.problem().is_none()).then(|| match on {
        true => Item::new("Mute", mute, action),
        false if both => Item::new(format!("Listen to {name}"), None, action),
        false => Item::new("Unmute", mute, action),
    })
}

pub(super) fn media_bar(
    ui: &mut Ui,
    icons: &Icons,
    player: &mut crate::document::media::video::Player,
    volume: &mut u8,
    bar: Rect,
    names: [&str; 2],
    active: bool,
) {
    let both = player.tracks().iter().all(Option::is_some);
    let mut bar = bar;
    if (0..2).any(|i| player.sound(i).is_some()) && bar.width() > 520. {
        let slider;
        (bar, slider) = bar.split_left_right_at_x(bar.right() - 84.);
        volume_slider(ui, slider, volume);
    }
    let spare = (bar.width() - 274.).max(0.);
    let width = if both {
        (spare / 2.).min(193.)
    } else {
        spare.min(134.)
    };
    let (left, rest) = bar.split_left_right_at_x(bar.left() + if both { width } else { 0. });
    let (center, right) = rest.split_left_right_at_x(bar.right() - width);
    player.controls(ui, center, icons, volume, active);
    for (i, track) in player.tracks().into_iter().enumerate() {
        let Some(track) = track else {
            continue;
        };
        let end = i == 1 || !both;
        let mut area = if end { right } else { left }.shrink2(vec2(9., 0.));
        if let Some(on) = player.sound(i)
            && area.width() >= 24.
        {
            let sound;
            if end {
                (area, sound) = area.split_left_right_at_x(area.right() - 24.);
            } else {
                (sound, area) = area.split_left_right_at_x(area.left() + 24.);
            }
            let id = ui.scope_id().with(("audio", i));
            let button = ui.interact(sound.expand(4.), id, Sense::click());
            let edge = if end {
                sound.right() - 8.
            } else {
                sound.left() + 8.
            };
            let problem = player.problem();
            let help = match (problem, listen_item(player, i, names[i], ())) {
                (None, Some(item)) => item.help(ui),
                (problem, _) => format!("No sound · {}", problem.unwrap_or_default()),
            };
            let on = on && problem.is_none();
            let icon = if on { Icon::Volume2 } else { Icon::VolumeX };
            let color = if on || button.hovered() { FG } else { DIM };
            icons.paint(ui.painter(), icon, pos2(edge, sound.center().y), 15., color);
            if button
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(help)
                .clicked()
            {
                player.listen(i);
            }
        }
        let name = names[i];
        let ended = format!("{name} ended");
        let dim = track.summary.as_str();
        let full = format!("{name}    {dim}");
        let variants = if player.ended(i) {
            [ended.as_str(), "Ended"]
        } else if both {
            [full.as_str(), name]
        } else {
            [dim, ""]
        };
        caption(ui, area, end, DIM, &variants, &track.detail);
    }
}

fn volume_slider(ui: &mut Ui, area: Rect, settled: &mut u8) {
    use crate::document::media::audio;
    let track = Rect::from_center_size(area.center(), vec2(area.width() - 24., 3.));
    let response = ui.interact(
        track.expand2(vec2(7., 12.)),
        ui.scope_id().with("volume"),
        Sense::click_and_drag(),
    );
    if (response.is_pointer_button_down_on() || response.clicked())
        && let Some(at) = response.interact_pointer_pos()
    {
        let volume = remap_clamp(at.x, track.x_range(), 0.0..=100.);
        audio::set_volume(volume.round() as u8);
    }
    if response.drag_stopped() || response.clicked() {
        audio::settle_volume(settled);
    }
    let volume = audio::volume();
    let color = if response.hovered() || response.dragged() {
        FG
    } else {
        DIM
    };
    let x = track.left() + track.width() * f32::from(volume) / 100.;
    let painter = ui.painter();
    painter.rect_filled(track, 1, BORDER);
    painter.rect_filled(track.with_max_x(x), 1, color);
    painter.circle_filled(pos2(x, track.center().y), 4., color);
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(format!("Volume {volume}%   ↑ / ↓"));
}

pub fn caption(ui: &Ui, area: Rect, right: bool, color: Color32, variants: &[&str], detail: &str) {
    if !area.is_positive() {
        return;
    }
    let painter = ui.painter();
    let font = FontId::proportional(13.);
    if let Some(text) = variants
        .iter()
        .map(|s| painter.layout_no_wrap(s.to_string(), font.clone(), color))
        .find(|t| t.size().x <= area.width())
    {
        let x = if right {
            area.right() - text.size().x
        } else {
            area.left()
        };
        painter.galley(pos2(x, area.center().y - text.size().y * 0.5), text, color);
    }
    let id = ui.scope_id().with(("preview-info", right));
    ui.interact(area, id, Sense::hover()).on_hover_text(detail);
}

#[test]
fn image_zoom_keeps_the_source_point_under_the_pointer() {
    let mut zoom = Zoom::default();
    let fit = 0.75;
    let anchor = vec2(96., -48.);
    zoom.change(fit, 2., anchor);
    zoom.pan += vec2(18., -3.);
    let source = (anchor - zoom.pan) / zoom.scale.unwrap();
    zoom.change(fit, 1.25, anchor);
    assert_eq!((anchor - zoom.pan) / zoom.scale.unwrap(), source);
}

#[test]
fn stepping_goes_on_from_the_last_place_after_the_file_changes() {
    let place = |x: f32, y: f32, size: f32| Rect::from_min_size(pos2(x, y), Vec2::splat(size));
    let compare = |areas: Vec<Rect>| {
        let faint = false;
        let places = areas
            .into_iter()
            .map(|area| Place { area, faint })
            .collect();
        let picture = || Picture::new(Vec2::splat(100.), Pixels::Vector(Default::default()));
        Pictures {
            pics: [Some(picture().into()), Some(picture().into())],
            file_info: Default::default(),
            media: Media::Image(Some(Arc::new(Difference {
                corners: [Vec2::ZERO; 2],
                places,
            }))),
        }
    };
    let (first, second, third) = (place(50., 0., 5.), place(0., 20., 5.), place(9., 60., 5.));
    let mut zoom = ImageZoom::default();
    // One in the middle that fills the picture.
    let images = compare(vec![first, place(0., 10., 90.), second]);
    assert!(zoom.step(&images, false, false));
    assert_eq!(zoom.place, Some(first));
    assert!(zoom.step(&images, false, false));
    assert_eq!(zoom.place, Some(second));
    assert!(!zoom.step(&images, false, false));

    let images = compare(vec![first, place(0., 21., 5.), third]);
    assert!(zoom.step(&images, true, false));
    assert_eq!(zoom.place, Some(first));
    assert!(!zoom.step(&images, true, false));
    assert!(zoom.step(&images, true, true));
    assert_eq!(zoom.place, Some(third));
}
