use super::*;
use crate::{
    document::media::{Pagination, Pictures, difference::order},
    icons::{Icon, Icons},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    #[default]
    Dark,
    Light,
    Checker,
}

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

#[derive(Default)]
pub struct ImageZoom {
    // Physical display pixels per source pixel. None tracks the available pane.
    scale: Option<f32>,
    pan: Vec2,
    // The difference last stepped to. It stays marked, and is where the next
    // step starts, wherever the reader goes from there.
    place: Option<Rect>,
    // Go there once the size of the pane is known.
    approach: bool,
}

// How far to zoom in from the whole picture to look at one place.
fn closer(place: &Rect, size: Vec2) -> f32 {
    0.4 * (size / place.size()).min_elem()
}

impl ImageZoom {
    fn change(&mut self, fit: f32, factor: f32, anchor: Vec2) {
        let old = self.scale.unwrap_or(fit);
        let new = (old * factor).clamp(fit.min(1.) / 8., fit.max(128.));
        self.pan = anchor + (self.pan - anchor) * (new / old);
        self.scale = Some(new);
    }

    fn fit(&mut self) {
        self.scale = None;
        self.pan = Vec2::ZERO;
    }

    // Leave out a place that fills most of the picture. Going there would show
    // the same thing again.
    fn places(images: &Pictures) -> impl DoubleEndedIterator<Item = &Rect> {
        let size = images.size();
        let places = images.difference().map(|d| &d.places[..]);
        places
            .unwrap_or_default()
            .iter()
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

    // The image can go anywhere as long as an edge of it stays in reach.
    fn hold(&mut self, pane: Vec2, image: Vec2) {
        let limit = (pane + image) * 0.5 - image.min(Vec2::splat(48.));
        self.pan = self.pan.clamp(-limit, limit);
    }

    fn controls(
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
                if button(ui, "Fit", self.scale.is_none() && self.pan == Vec2::ZERO)
                    .on_hover_text("Fit image · double-click")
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

pub struct ImageView<'a> {
    pub images: &'a mut Pictures,
    pub names: [&'a str; 2],
    pub target: usize,
    pub active: bool,
}

impl ImageView<'_> {
    fn paging(&self, ui: &mut Ui, icons: &Icons, pdf: &Pagination) -> Option<usize> {
        let [a, b] = pdf.counts;
        let count = a.max(b);
        let target = self.target;
        let mut page = target + 1;
        if self.active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            ui.input(|i| {
                for (key, modifiers, _) in crate::keys::presses(i) {
                    match key {
                        Key::PageDown if !modifiers.any() => page = (page + 1).min(count),
                        Key::PageUp if !modifiers.any() => page = page.saturating_sub(1).max(1),
                        Key::Home if !modifiers.alt && !modifiers.shift => page = 1,
                        Key::End if !modifiers.alt && !modifiers.shift => page = count,
                        _ => {}
                    }
                }
            });
        }

        ui.spacing_mut().item_spacing.x = 3.;
        let arrow = |ui: &mut Ui, enabled, icon, tip: &str| {
            ui.add_enabled_ui(enabled, |ui| icons.button(ui, icon, "", false))
                .inner
                .on_hover_text(tip)
                .clicked()
        };
        if arrow(ui, page > 1, Icon::ArrowLeft, "Previous page   Page Up") {
            page -= 1;
        }
        ui.add(
            DragValue::new(&mut page)
                .range(1..=count)
                .speed(0.1)
                .update_while_editing(false),
        )
        .on_hover_text("Go to page · Home and End jump to the first and last pages");
        ui.label(label(format!("of {count}"), DIM));
        if arrow(ui, page < count, Icon::ArrowRight, "Next page   Page Down") {
            page += 1;
        }
        let (space, _) = ui.allocate_exact_size(Vec2::splat(14.), Sense::hover());
        if page != pdf.page + 1 {
            paint_spinner(ui, space);
        }
        (page != target + 1).then_some(page - 1)
    }

    // Two pictures that were compared have the same dimensions, so the second
    // caption has room for this instead.
    fn result(&self) -> Option<String> {
        let difference = self.images.difference()?;
        let mut pics = self.images.pics.iter().flatten();
        Some(match difference.places.len() {
            0 if pics.any(|pic| pic.reduced().is_some()) => "looks the same".into(),
            0 => "same pixels".into(),
            _ if difference.faint => "differs faintly".into(),
            1 => "1 difference".into(),
            n => format!("{n} differences"),
        })
    }

    fn bar(
        &self,
        ui: &mut Ui,
        icons: &Icons,
        view: &mut View,
        prefs: &mut Preferences,
        bar: Rect,
        fit: f32,
    ) -> Option<usize> {
        let pdf = self.images.pdf();
        let backgrounds = pdf.is_none();
        let mut page = None;
        let mut start = bar.left();
        if let Some(pdf) = pdf
            && pdf.counts.iter().any(|&count| count > 1)
        {
            let nav = ui.scope_builder(
                UiBuilder::new()
                    .max_rect(bar.shrink2(vec2(8., 0.)))
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| self.paging(ui, icons, pdf),
            );
            start = nav.response.rect.right() + 8.;
            page = nav.inner;
        }
        let width = if backgrounds { 276. } else { 158. };
        let center = pos2(bar.center().x.max(start + width / 2.), bar.center().y);
        let controls = Rect::from_center_size(center, vec2(width, 28.));
        view.zoom.controls(
            ui,
            icons,
            controls,
            fit,
            backgrounds.then_some(&mut prefs.background),
        );
        let margin = bar.shrink2(vec2(12., 0.));
        let mut right = margin;
        right.min.x = controls.right() + 6.;
        if let Some(pdf) = pdf {
            let [a, b] = pdf.counts;
            if a != b && a.min(b) > 0 {
                let [before, after] = self.names;
                let detail = format!("Pages\n{before}   {a}\n{after}   {b}");
                let counts = format!("{a} → {b}");
                let title = format!("{counts} pages");
                let (ink, variants) = if pdf.page >= a {
                    (PLUS, ["Added page", "Added", "+"])
                } else if pdf.page >= b {
                    (MINUS, ["Removed page", "Removed", "−"])
                } else {
                    (
                        DIM,
                        [title.as_str(), &counts, if b > a { "+" } else { "−" }],
                    )
                };
                caption(ui, right, true, ink, &variants, &detail);
            }
        } else {
            let both = self.images.pics.iter().all(Option::is_some);
            let result = self.result();
            let mut left = margin;
            left.max.x = controls.left() - 6.;
            for (i, pic) in self.images.pics.iter().enumerate() {
                let Some(pic) = pic else { continue };
                let n = self.images.file_info.bytes[i].unwrap_or_default();
                let mut dimensions = format!("{} × {}", pic.size.x, pic.size.y);
                if pic.reduced().is_some() {
                    dimensions += " reduced";
                }
                let name = self.names[i];
                let size = size_label(n);
                let end = both && i == 1;
                let fact = result.as_ref().filter(|_| end).unwrap_or(&dimensions);
                let info = format!("{fact}    {size}");
                let title = format!("{name}    {info}");
                let variants = [title.as_str(), &info, fact, &size];
                let mut detail = format!("{name}    {dimensions}   ·   {n} bytes");
                if let Some(result) = result.as_ref().filter(|_| end) {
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
        page
    }
    pub fn show(
        self,
        ui: &mut Ui,
        view: &mut View,
        prefs: &mut Preferences,
        svg: &mut crate::document::media::svg::Refiner,
        frames: &mut crate::document::media::Frames,
        icons: &Icons,
    ) -> anyhow::Result<Option<usize>> {
        use emath::GuiRounding;
        if let crate::document::media::Media::Video(player) = &mut self.images.media
            && !player.visual
        {
            super::audio::show(
                ui,
                icons,
                player,
                &mut prefs.volume,
                self.names,
                self.active,
            )?;
            return Ok(None);
        }
        let pics = &self.images.pics;
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let (bar, r) = area.split_top_bottom_at_y(area.top() + 40.);
        if r.width() < 1. || r.height() < 1. {
            return Ok(None);
        }
        let ppp = ui.pixels_per_point();
        let both = pics.iter().all(Option::is_some);
        let wipe = prefs.wipe && both;
        let split = both && !wipe;
        let split_at = divider_position(r, prefs.divider);
        let cell = |i| if split { pane(r, split_at, i) } else { r };
        let width = cell(0).width().min(cell(1).width());
        let size = self.images.size();
        if size.x <= 0. || size.y <= 0. {
            return Ok(None);
        }
        let fit = ((width - 48.).max(1.) / size.x).min((r.height() - 48.).max(1.) / size.y) * ppp;
        let zoom = &mut view.zoom;
        if std::mem::take(&mut zoom.approach)
            && let Some(place) = zoom.place
        {
            zoom.fit();
            let scale = (fit * closer(&place, size)).min(4. * ppp);
            if scale > fit {
                zoom.scale = Some(scale);
                zoom.pan = (size * 0.5 - place.center().to_vec2()) * scale / ppp;
            }
        }
        let response = ui.interact(r, ui.scope_id().with("image-pan"), Sense::click_and_drag());
        if let Some(pos) = response.hover_pos() {
            let factor = ui.input(|i| {
                let scroll = i.smooth_scroll_delta.y;
                let steps = (scroll / (3. * HEIGHT)).clamp(-5., 5.);
                1.125_f32.powf(steps) * i.zoom_delta()
            });
            if factor != 1. {
                let pane = cell(usize::from(pos.x > split_at));
                zoom.change(fit, factor, pos - pane.center());
            }
        }
        if response.double_clicked() {
            zoom.fit();
        } else if response.dragged() {
            zoom.pan += response.drag_delta();
        }
        let page = if let crate::document::media::Media::Video(player) = &mut self.images.media {
            media_bar(
                ui,
                icons,
                player,
                &mut prefs.volume,
                bar,
                self.names,
                self.active,
            )?;
            None
        } else {
            self.bar(ui, icons, view, prefs, bar, fit)
        };
        let images = self.images;
        let pics = &images.pics;
        let zoom = &mut view.zoom;
        let scale = zoom.scale.unwrap_or(fit) / ppp;
        zoom.hold(vec2(width, r.height()), size * scale);
        response.on_hover_and_drag_cursor(if ui.input(|i| i.pointer.any_down()) {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        });
        let x = r.left() + r.width() * prefs.wipe_at;
        let p = ui.painter();
        svg.request(pics, scale * ppp);
        for (i, pic) in pics.iter().enumerate() {
            let Some(pic) = pic else { continue };
            let cell = cell(i);
            // Keep 1:1 exact at fractional display scales, even on odd-sized panes.
            let display = (pic.size * scale)
                .round_to_pixels(ppp)
                .max(Vec2::splat(1. / ppp));
            let origin = (cell.center() + zoom.pan - display * 0.5).round_to_pixels(ppp);
            let image = Rect::from_min_size(origin, display);
            let crop = image.intersect(cell).round_to_pixels(ppp);
            let clip = if wipe { pane(cell, x, i) } else { cell };
            let layer = p.with_clip_rect(clip);
            if crop.is_positive() {
                if matches!(images.media, crate::document::media::Media::Image(_)) {
                    prefs.background.paint(&layer, icons, crop, 20.);
                }
                match frames.draw(i, pic, image, crop, ppp) {
                    Ok(id) => {
                        let whole = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
                        layer.image(id, crop, whole, Color32::WHITE);
                    }
                    Err(err) => {
                        layer.text(
                            cell.center(),
                            Align2::CENTER_CENTER,
                            err.to_string(),
                            FontId::proportional(13.),
                            MINUS,
                        );
                    }
                }
            }
            if let Some(difference) = images.difference() {
                let ink = if difference.faint {
                    DIM
                } else {
                    [MINUS, PLUS][i]
                };
                for place in &difference.places {
                    let corner = |at: Pos2| image.min + at.to_vec2() * scale;
                    let area = Rect::from_min_max(corner(place.min), corner(place.max)).expand(3.);
                    // Stay visible however small the place is on screen, and
                    // whatever color is behind it.
                    let area =
                        Rect::from_center_size(area.center(), area.size().max(Vec2::splat(12.)));
                    let width = if zoom.place == Some(*place) { 2. } else { 1. };
                    let edge = Stroke::new(width + 2., Color32::from_black_alpha(150));
                    for stroke in [edge, Stroke::new(width, ink)] {
                        layer.rect_stroke(area, 2, stroke, StrokeKind::Middle);
                    }
                }
            }
        }
        if wipe {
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
            p.vline(x, r.y_range(), Stroke::new(1.5, ACCENT));
            // Out of the way of a difference in the middle.
            p.rect_filled(
                Rect::from_center_size(pos2(x, r.bottom() - 36.), vec2(6., 30.)),
                3,
                ACCENT,
            );
        } else if split {
            split_divider(ui, r, split_at, &mut prefs.divider);
        }
        Ok(page)
    }
}

pub(super) fn media_bar(
    ui: &mut Ui,
    icons: &Icons,
    player: &mut crate::document::media::video::Player,
    volume: &mut u8,
    bar: Rect,
    names: [&str; 2],
    active: bool,
) -> anyhow::Result<()> {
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
    player.controls(ui, center, icons, volume, active)?;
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
            let help = match problem {
                Some(problem) => format!("No sound · {problem}"),
                None if on => "Mute   M".into(),
                None if both => format!("Listen to {}", names[i]),
                None => "Unmute   M".into(),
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
    Ok(())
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

fn caption(ui: &Ui, area: Rect, right: bool, color: Color32, variants: &[&str], detail: &str) {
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
    let mut zoom = ImageZoom::default();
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
    use crate::document::media::{Media, Picture, Pixels, difference::Difference};
    let place = |x: f32, y: f32, size: f32| Rect::from_min_size(pos2(x, y), Vec2::splat(size));
    let compare = |places| {
        let picture = || Picture {
            size: Vec2::splat(100.),
            pixels: Pixels::Vector(Default::default()),
        };
        Pictures {
            pics: [Some(picture().into()), Some(picture().into())],
            file_info: Default::default(),
            media: Media::Image(Some(Difference {
                places,
                faint: false,
            })),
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
