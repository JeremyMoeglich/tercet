use super::*;
use crate::{document::Pictures, icons::Icons};

#[derive(Clone, Copy, PartialEq, Default)]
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

fn size_label(n: u64) -> String {
    for (unit, bytes) in [("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)] {
        if n >= bytes {
            return format!("{:.1} {unit}", n as f64 / bytes as f64);
        }
    }
    format!("{n} B")
}

#[derive(Default)]
pub struct ImageZoom {
    // Physical display pixels per source pixel. None tracks the available pane.
    scale: Option<f32>,
    pan: Vec2,
}

impl ImageZoom {
    fn change(&mut self, fit: f32, factor: f32, anchor: Vec2) {
        let old = self.scale.unwrap_or(fit);
        let new = (old * factor).clamp(fit.min(1.) / 8., fit.max(128.));
        self.pan = anchor + (self.pan - anchor) * (new / old);
        self.scale = Some(new);
    }

    fn controls(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        row: Rect,
        fit: f32,
        background: Option<&mut Background>,
    ) {
        use lucide_static_svg::Icon;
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
                let (readout, _) = ui.allocate_exact_size(vec2(60., 27.), Sense::hover());
                ui.painter().text(
                    readout.center(),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(13.),
                    FG,
                );
                if icons
                    .button(ui, Icon::Plus, "", false)
                    .on_hover_text("Zoom in")
                    .clicked()
                {
                    self.change(fit, 1.25, Vec2::ZERO);
                }
                if button(ui, "1:1", self.scale == Some(1.))
                    .on_hover_text("Actual size · one image pixel per screen pixel")
                    .clicked()
                {
                    self.scale = Some(1.);
                    self.pan = Vec2::ZERO;
                }
                if button(ui, "Fit", self.scale.is_none())
                    .on_hover_text("Fit image · double-click")
                    .clicked()
                {
                    *self = Self::default();
                }
                if let Some(background) = background {
                    background.controls(ui, icons);
                }
            },
        );
    }
}

pub fn images(
    ui: &mut Ui,
    images: &Pictures,
    view: &mut View,
    svg: &mut crate::document::svg::Refiner,
    vectors: &mut crate::document::svg::Vectors,
    icons: &Icons,
) {
    use crate::document::Pixels;
    use emath::GuiRounding;
    let pics = &images.pics;
    let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    let (bar, r) = area.split_top_bottom_at_y(area.top() + 40.);
    if r.width() < 1. || r.height() < 1. {
        return;
    }
    let ppp = ui.pixels_per_point();
    let both = pics.iter().all(Option::is_some);
    let wipe = view.wipe && both;
    let split = both && !wipe;
    let split_at = divider_position(r, view.split_fraction);
    let cell = |i| if split { pane(r, split_at, i) } else { r };
    let width = cell(0).width().min(cell(1).width());
    let size = pics
        .iter()
        .flatten()
        .map(|pic| pic.size)
        .fold(Vec2::ZERO, Vec2::max);
    if size.x <= 0. || size.y <= 0. {
        return;
    }
    let fit = ((width - 48.).max(1.) / size.x).min((r.height() - 48.).max(1.) / size.y) * ppp;
    let zoom = &mut view.zoom;
    let response = ui.interact(r, ui.scope_id().with("image-pan"), Sense::click_and_drag());
    if let Some(pos) = response.hover_pos() {
        let factor = ui.input_mut(|i| {
            let scroll = std::mem::take(&mut i.smooth_scroll_delta.y);
            let steps = (scroll / (3. * HEIGHT)).clamp(-5., 5.);
            1.125_f32.powf(steps) * i.zoom_delta()
        });
        if factor != 1. {
            let pane = cell(usize::from(pos.x > split_at));
            zoom.change(fit, factor, pos - pane.center());
        }
    }
    if response.double_clicked() {
        *zoom = ImageZoom::default();
    } else if response.dragged() {
        zoom.pan += response.drag_delta();
    }
    let backgrounds = images.pdf.is_none() && bar.width() > 278.;
    let controls = Rect::from_center_size(
        bar.center(),
        vec2(if backgrounds { 276. } else { 200. }, 28.),
    );
    zoom.controls(
        ui,
        icons,
        controls,
        fit,
        backgrounds.then_some(&mut view.background),
    );
    let scale = zoom.scale.unwrap_or(fit) / ppp;
    let limit = (size * (scale - fit / ppp) * 0.5).max(Vec2::ZERO);
    zoom.pan = zoom.pan.clamp(-limit, limit);
    if limit != Vec2::ZERO {
        response.on_hover_and_drag_cursor(if ui.input(|i| i.pointer.any_down()) {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        });
    }
    let x = r.left() + r.width() * view.fraction;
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
            if images.pdf.is_none() {
                view.background.paint(&layer, icons, crop, 20.);
            }
            let (id, rect) = match &pic.pixels {
                Pixels::Bitmap(tex) => (tex.id, image),
                Pixels::Preview(preview) => (preview.texture.id, image),
                Pixels::Vector(scene) => match vectors.frame(i, pic, scene, image, crop, ppp) {
                    Ok(id) => (id, crop),
                    Err(err) => {
                        layer.text(
                            cell.center(),
                            Align2::CENTER_CENTER,
                            err.to_string(),
                            FontId::proportional(13.),
                            MINUS,
                        );
                        continue;
                    }
                },
            };
            layer.image(
                id,
                rect,
                Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                Color32::WHITE,
            );
        }
        let mut area = bar.shrink2(vec2(12., 0.));
        let right = both && i == 1;
        if right {
            area.min.x = controls.right() + 6.;
        } else {
            area.max.x = controls.left() - 6.;
        }
        if area.width() > 28. {
            let n = images.file_info.bytes[i].unwrap_or_default();
            let dimensions = format!("{} × {}", pic.size.x, pic.size.y);
            let name = if i == 0 { "Previous" } else { "Current" };
            let size = size_label(n);
            let text = if area.width() > 230. && both {
                format!("{name}    {dimensions}    {size}")
            } else if area.width() > 145. {
                format!("{dimensions}    {size}")
            } else if area.width() > 82. {
                dimensions.clone()
            } else {
                size
            };
            let align = if right {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            };
            p.with_clip_rect(area).text(
                align.pos_in_rect(&area),
                align,
                text,
                FontId::proportional(13.),
                DIM,
            );
            ui.interact(area, ui.scope_id().with(("dimensions", i)), Sense::hover())
                .on_hover_text(format!("{dimensions}   ·   {n} bytes"));
        }
    }
    if wipe {
        let handle = Rect::from_x_y_ranges(x - 7. ..=x + 7., r.y_range());
        let res = ui
            .interact(handle, ui.scope_id().with("wipe"), Sense::click_and_drag())
            .on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
        if res.double_clicked() {
            view.fraction = 0.5;
            ui.ctx().request_repaint();
        } else if res.dragged()
            && let Some(pos) = res.interact_pointer_pos()
        {
            view.fraction = ((pos.x - r.left()) / r.width()).clamp(0., 1.);
            ui.ctx().request_repaint();
        }
        p.vline(x, r.y_range(), Stroke::new(1.5, ACCENT));
        p.rect_filled(
            Rect::from_center_size(pos2(x, r.center().y), vec2(6., 30.)),
            3,
            ACCENT,
        );
    } else if split {
        divider(ui, r, split_at, &mut view.split_fraction);
    }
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
