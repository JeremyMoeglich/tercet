//! Draws the part of a page that is on screen: the reader's text and below it
//! all glyphs. The layout comes from the same pass, as it follows from the font.
use super::{Scene, face::Values, text};
use anyhow::{Context, Result, ensure};
use eframe::egui::{Color32, Rect, Vec2, pos2, vec2};
use read_fonts::{
    model::{
        Font,
        glyph::{
            bitmap::{BitmapGlyph, BitmapSource, BitmapStrikes, Pixels},
            color::ColorGlyphs,
            outline::{DrawMemory, DrawOptions, OutlineGlyphs, PathSink},
        },
    },
    types::GlyphId,
};
use std::{collections::HashMap, ops::Range, sync::Arc};
use vello_cpu::{
    Glyph, Image, ImageSource, PixelMetadata, Pixmap, PixmapMut, RasterizerSettings, RenderContext,
    Resources,
    color::AlphaColor,
    kurbo::{self, Affine, BezPath},
    peniko::{FontData, ImageAlphaType, ImageSampler},
};

/// How the reader wants it.
#[derive(Clone, PartialEq)]
pub struct Look {
    pub text: String,
    pub size: f32,
    pub values: Values,
    /// Of one version.
    pub width: f32,
    pub ppp: f32,
}

/// What is at the top of the window, so that it stays there when what is above
/// it gets another height.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spot {
    /// A glyph, or none for the text above all of them.
    pub cell: Option<usize>,
    /// How far down from there.
    pub below: f32,
}

pub const MARGIN: f32 = 24.;
/// The title of a section.
pub const TITLE: f32 = 34.;
/// What a glyph is called, below it.
pub const LABEL: f32 = 20.;
// Smaller glyphs in a list can't be told apart.
const LEAST: f32 = 32.;
const AIR: f32 = 4.;
// A larger bitmap costs more memory than any emoji needs.
const PIXELS: u64 = 16 << 20;

/// Where everything is on the page, in points.
#[derive(Clone, Debug)]
pub struct Layout {
    pub columns: usize,
    pub cell: Vec2,
    /// Of the glyphs.
    pub size: f32,
    /// The cells of each section, and where its title starts.
    pub sections: Vec<(Range<usize>, f64)>,
    pub height: f64,
}

impl Layout {
    fn new(look: &Look, text: f32, sections: impl Iterator<Item = Range<usize>>) -> Self {
        let size = look.size.max(LEAST);
        let round = |v: f32| (v * look.ppp).round() / look.ppp;
        let room = (look.width - 2. * MARGIN).max(1.);
        let columns = (room / (1.5 * size).max(64.)).floor().max(1.);
        let cell = vec2(
            (room / columns * look.ppp).floor() / look.ppp,
            round(1.5 * size + LABEL),
        );
        let columns = columns as usize;
        let mut top = f64::from(round(text + 2. * MARGIN));
        let sections = sections.filter(|cells| !cells.is_empty()).map(|cells| {
            let start = top;
            let rows = cells.len().div_ceil(columns);
            top += f64::from(TITLE) + rows as f64 * f64::from(cell.y) + f64::from(MARGIN);
            (cells, start)
        });
        let sections = sections.collect();
        Self {
            columns,
            cell,
            size,
            sections,
            height: top,
        }
    }

    /// Relative to its version, from the top of the page.
    pub fn place(&self, cell: usize) -> Option<(f32, f64)> {
        let (cells, top) = self
            .sections
            .iter()
            .find(|(cells, _)| cells.contains(&cell))?;
        let at = cell - cells.start;
        let (row, column) = (at / self.columns, at % self.columns);
        let y = top + f64::from(TITLE) + row as f64 * f64::from(self.cell.y);
        Some((MARGIN + column as f32 * self.cell.x, y))
    }

    /// The cells in this part of the page.
    pub fn cells(&self, part: &Range<f64>) -> impl Iterator<Item = usize> {
        let part = part.clone();
        self.sections.iter().flat_map(move |(cells, top)| {
            let row = |y: f64| (y - top - f64::from(TITLE)) / f64::from(self.cell.y);
            let first = row(part.start).floor().max(0.) as usize * self.columns;
            let last = row(part.end).ceil().max(0.) as usize * self.columns;
            let start = cells.start + first.min(cells.len());
            start..cells.start + last.min(cells.len())
        })
    }

    pub fn cell_at(&self, x: f32, y: f64) -> Option<usize> {
        let column = (x - MARGIN) / self.cell.x;
        if column < 0. || column >= self.columns as f32 {
            return None;
        }
        let here = y..y + 0.01;
        let cell = self.cells(&here).nth(column as usize)?;
        let (_, top) = self.place(cell)?;
        (y >= top && y < top + f64::from(self.cell.y)).then_some(cell)
    }

    pub fn top(&self, spot: Spot) -> f64 {
        let start = spot.cell.and_then(|cell| self.place(cell));
        start.map_or(0., |(_, y)| y) + f64::from(spot.below)
    }

    /// What is at this distance from the top.
    pub fn spot(&self, top: f64) -> Spot {
        let start = self.sections.first().map_or(f64::MAX, |(_, top)| *top);
        let cell = (top >= start)
            .then(|| self.cells(&(top..top + 1.)).next())
            .flatten();
        let Some((cell, (_, y))) = cell.and_then(|cell| Some((cell, self.place(cell)?))) else {
            return Spot {
                cell: None,
                below: top as f32,
            };
        };
        Spot {
            cell: Some(cell),
            below: (top - y) as f32,
        }
    }

    pub fn limit(&self, top: f64, window: f32) -> f64 {
        top.min(self.height - f64::from(window)).max(0.)
    }
}

/// What has been drawn, and where it belongs.
pub struct Drawn {
    pub look: Look,
    pub layout: Layout,
    /// The part of the page that it covers.
    pub part: Range<f64>,
    pub versions: [Option<Version>; 2],
}

pub struct Version {
    /// RGBA, multiplied by alpha.
    pub pixels: Vec<u8>,
    pub extent: [u16; 2],
    /// Glyphs that can't be drawn, by cell, and why.
    pub errors: HashMap<usize, String>,
    /// What is wrong with the text.
    pub problem: Option<String>,
}

/// What the window shows of the page and how much more to draw.
#[derive(Clone, Copy)]
pub struct Window {
    pub spot: Spot,
    pub height: f32,
    pub ahead: f32,
    /// How many pixels a texture can have in each direction.
    pub most: u32,
}

pub fn draw(
    scene: &Scene,
    look: Look,
    window: Window,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Drawn {
    let ppp = look.ppp;
    let room = (look.width - 2. * MARGIN).max(1.) * ppp;
    let fonts = scene
        .faces
        .each_ref()
        .map(|face| Some(face.as_ref()?.at(&look.values)));
    let texts = fonts.each_ref().map(|font| {
        let lay_out = || text::lay_out(font.as_ref()?, &look.text, look.size * ppp, room).into();
        let result: Option<Result<text::Layout>> = lay_out();
        result
    });
    let height = |text: &Option<Result<text::Layout>>| match text {
        Some(Ok(text)) => text.height() / ppp,
        _ => 0.,
    };
    let text = height(&texts[0]).max(height(&texts[1]));
    let sections = scene.sections.iter().map(|(_, cells)| cells.clone());
    let layout = Layout::new(&look, text, sections);

    let top = layout.limit(layout.top(window.spot), window.height);
    let ahead = f64::from(window.ahead);
    let most = f64::from(window.most.min(u16::MAX.into())) / f64::from(ppp) - 2.;
    let start = ((top - ahead).max(0.) * f64::from(ppp)).floor() / f64::from(ppp);
    let end = (top + f64::from(window.height) + ahead).min(layout.height);
    let part = start..end.min(start + most).max(start + 1.);
    let extent = [
        (look.width * ppp).round().clamp(1., window.most as f32) as u16,
        ((part.end - part.start) * f64::from(ppp)).ceil() as u16,
    ];
    let versions = std::thread::scope(|scope| {
        let sides = [0, 1].map(|side| {
            let (font, face) = (fonts[side].as_ref()?, scene.faces[side].as_ref()?);
            let (layout, part, look) = (&layout, &part, &look);
            let text = texts[side].as_ref()?;
            Some(scope.spawn(move || {
                let draw = || {
                    let mut canvas = Canvas::new(font, &face.data, extent);
                    let problem = match text {
                        Ok(text) => canvas.text(text, look, part),
                        Err(error) => Err(anyhow::anyhow!("{error:#}")),
                    };
                    let errors = canvas.cells(scene, side, layout, ppp, part, cancel);
                    (canvas.finish(), errors, problem)
                };
                let drawn = crate::work::caught(draw);
                let (pixels, errors, problem) = drawn.unwrap_or_else(|error| {
                    let size = 4 * usize::from(extent[0]) * usize::from(extent[1]);
                    (vec![0; size], HashMap::new(), Err(error))
                });
                Version {
                    pixels,
                    extent,
                    errors,
                    problem: problem.err().map(|error| format!("{error:#}")),
                }
            }))
        });
        sides.map(|side| Some(side?.join().unwrap()))
    });
    Drawn {
        look,
        layout,
        part,
        versions,
    }
}

/// Everything here is in pixels.
struct Canvas<'a> {
    context: RenderContext,
    resources: Resources,
    font: &'a Font,
    data: &'a FontData,
    outlines: OutlineGlyphs<'a>,
    colors: ColorGlyphs<'a>,
    strikes: BitmapStrikes<'a>,
    coords: Vec<i16>,
    path: Path,
}

const INK: Color32 = crate::theme::FG;

impl<'a> Canvas<'a> {
    fn new(font: &'a Font, data: &'a FontData, [width, height]: [u16; 2]) -> Self {
        Self {
            context: RenderContext::new(width, height),
            resources: Resources::new(),
            font,
            data,
            outlines: font.outline_glyphs(),
            colors: font.color_glyphs(),
            strikes: font.bitmap_strikes(),
            coords: font
                .normalized_coords()
                .iter()
                .map(|c| c.to_bits())
                .collect(),
            path: Path::default(),
        }
    }

    fn finish(mut self) -> Vec<u8> {
        let (width, height) = (self.context.width(), self.context.height());
        let mut pixels = vec![0; 4 * usize::from(width) * usize::from(height)];
        self.context.flush();
        let target = PixmapMut::new(width, height, &mut pixels).expect("as large as it says");
        let settings = RasterizerSettings::default();
        self.context
            .render_with(target, &mut self.resources, settings);
        pixels
    }

    fn text(&mut self, text: &text::Layout, look: &Look, part: &Range<f64>) -> Result<()> {
        let ppp = f64::from(look.ppp);
        let size = look.size * look.ppp;
        // A letter can be taller than its line.
        let scale = size / f32::from(self.font.units_per_em());
        let bounds = self.font.metrics().bounds;
        let reach = [bounds.y_max, bounds.y_min].map(|y| y.to_f64().abs() as f32 * scale + size);
        let origin = ((f64::from(MARGIN) - part.start) * ppp).round() as f32;
        let mut result = Ok(());
        for (i, line) in text.lines.iter().enumerate() {
            let y = origin + text.baseline(i);
            if y + reach[1] < 0. || y - reach[0] > f32::from(self.context.height()) {
                continue;
            }
            for glyph in line {
                let x = MARGIN * look.ppp + glyph.x;
                let drawn = self.glyph(glyph.glyph, x, y + glyph.y, size);
                let drawn = drawn.with_context(|| format!("Cannot draw glyph {}", glyph.glyph));
                result = result.and(drawn);
            }
        }
        result
    }

    fn cells(
        &mut self,
        scene: &Scene,
        side: usize,
        layout: &Layout,
        ppp: f32,
        part: &Range<f64>,
        cancel: &dyn Fn() -> bool,
    ) -> HashMap<usize, String> {
        let mut errors = HashMap::new();
        let size = layout.size * ppp;
        let scale = size / f32::from(self.font.units_per_em());
        let line = text::Height::of(self.font, size);
        let metrics = self.font.glyph_metrics();
        for cell in layout.cells(part) {
            let Some(glyph) = scene.cells[cell].glyphs[side] else {
                continue;
            };
            if cancel() {
                break;
            }
            let (x, y) = layout.place(cell).expect("a cell of this page");
            let corner = pos2(x * ppp, ((y - part.start) * f64::from(ppp)) as f32);
            let room = vec2(layout.cell.x, layout.cell.y - LABEL) * ppp;
            let room = Rect::from_min_size(corner, room).shrink(AIR * ppp);
            let id = GlyphId::new(glyph);
            let advance = metrics.h_advance(id) * scale;
            let mut at = pos2(
                room.center().x - advance / 2.,
                room.center().y + (line.above - line.below) / 2.,
            );
            let mut size = size;
            // What doesn't fit is moved, and then drawn smaller.
            if let Some(ink) = metrics.extents(id) {
                let extent = vec2(ink.width, ink.height) * scale;
                let shrink = (room.size() / extent.max(Vec2::splat(1e-3)))
                    .min_elem()
                    .min(1.);
                let scale = scale * shrink;
                let ink = Rect::from_min_size(
                    pos2(ink.x_bearing * scale, -ink.y_bearing * scale),
                    extent * shrink,
                );
                let middle = at - room.center();
                at = room.center() + middle * shrink;
                size *= shrink;
                let shown = ink.translate(at.to_vec2());
                let push = |least: f32, most: f32, from: f32, to: f32| {
                    (least - from).max(0.) + (most - to).min(0.)
                };
                at.x += push(room.left(), room.right(), shown.left(), shown.right());
                at.y += push(room.top(), room.bottom(), shown.top(), shown.bottom());
            }
            if let Err(error) = self.glyph(glyph, at.x, at.y, size) {
                errors.insert(cell, format!("{error:#}"));
            }
        }
        errors
    }

    fn glyph(&mut self, glyph: u32, x: f32, y: f32, size: f32) -> Result<()> {
        let id = GlyphId::new(glyph);
        let colored = self.colors.get(id).is_some();
        let outline = self.outlines.get(id);
        // Small black and white bitmaps are for the screens of their time.
        let old = self.strikes.source() == Some(BitmapSource::Ebdt) && outline.is_some();
        let bitmap = (!colored && !old).then(|| self.strikes.select_bitmap(id, Some(size)));
        let bitmap = bitmap.flatten();
        let scale = size / f32::from(self.font.units_per_em());
        if let Some(bitmap) = &bitmap {
            match bitmap.pixels() {
                Pixels::Png(data) => {
                    let image = image::ImageReader::with_format(
                        std::io::Cursor::new(data),
                        image::ImageFormat::Png,
                    );
                    let (w, h) = image.into_dimensions().context("Its picture is damaged")?;
                    ensure!(
                        u64::from(w) * u64::from(h) <= PIXELS,
                        "Its picture is too large with {w} × {h} pixels"
                    );
                }
                Pixels::Bgra(pixels) => {
                    let rgba = pixels.data().as_chunks::<4>().0.iter();
                    let rgba = rgba.flat_map(|&[b, g, r, a]| [r, g, b, a]).collect();
                    return self.pixels(bitmap, rgba, x, y, scale);
                }
                Pixels::Mask(mask) => {
                    let ink = INK.to_array();
                    let size = u64::from(mask.width()) * u64::from(mask.height());
                    ensure!(size <= PIXELS, "Its bitmap is too large");
                    let rgba = mask.pixels().flat_map(|cover| {
                        ink.map(|c| (u16::from(c) * u16::from(cover) / 255) as u8)
                    });
                    return self.pixels(bitmap, rgba.collect(), x, y, scale);
                }
            }
        }
        let [r, g, b, a] = INK.to_array();
        self.context.set_paint(AlphaColor::from_rgba8(r, g, b, a));
        self.context.reset_paint_transform();
        if colored || bitmap.is_some() {
            self.context.set_transform(Affine::IDENTITY);
            let run = self.context.glyph_run(&mut self.resources, self.data);
            let run = run
                .font_size(size)
                .hint(false)
                .normalized_coords(&self.coords);
            let drawn = run.fill_glyphs(std::iter::once(Glyph { id: glyph, x, y }));
            return drawn.context("Cannot draw its colors");
        }
        let Some(outline) = outline else {
            // A font of bitmaps leaves out what is empty.
            let bitmaps = self.outlines.source().is_none();
            ensure!(bitmaps, "The font has no outline for it");
            return Ok(());
        };
        self.path.0.truncate(0);
        outline.draw(&DrawOptions::new(), DrawMemory::Scratch, &mut self.path)?;
        let (x, y, scale) = (f64::from(x), f64::from(y), f64::from(scale));
        let place = Affine::translate((x, y)) * Affine::scale_non_uniform(scale, -scale);
        self.context.set_transform(place);
        self.context.fill_path(&self.path.0);
        Ok(())
    }

    // The color is multiplied by alpha.
    fn pixels(
        &mut self,
        bitmap: &BitmapGlyph,
        rgba: Vec<u8>,
        x: f32,
        y: f32,
        scale: f32,
    ) -> Result<()> {
        let (width, height) = (bitmap.width(), bitmap.height());
        if width == 0 || height == 0 {
            return Ok(());
        }
        let size = 4 * u64::from(width) * u64::from(height);
        ensure!(rgba.len() as u64 == size, "Its bitmap is cut off");
        let extent = (u16::try_from(width)?, u16::try_from(height)?);
        let metadata = PixelMetadata::new(ImageAlphaType::AlphaPremultiplied, true);
        let pixmap = Pixmap::from_parts(rgba, extent.0, extent.1, metadata);
        let ink = bitmap.extents();
        let [x, y] = [x + ink.x_bearing * scale, y - ink.y_bearing * scale].map(f64::from);
        let [w, h] = [ink.width * scale, ink.height * scale].map(f64::from);
        let place = Affine::translate((x, y))
            * Affine::scale_non_uniform(w / f64::from(width), h / f64::from(height));
        self.context.set_transform(place);
        self.context.reset_paint_transform();
        self.context.set_paint(Image {
            image: ImageSource::Pixmap(Arc::new(pixmap)),
            sampler: ImageSampler::default(),
        });
        let area = kurbo::Rect::new(0., 0., f64::from(width), f64::from(height));
        self.context.fill_rect(&area);
        Ok(())
    }
}

#[derive(Default)]
struct Path(BezPath);

impl PathSink for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to((x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to((x, y));
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.0.quad_to((a, b), (x, y));
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.curve_to((a, b), (c, d), (x, y));
    }
    fn close(&mut self) {
        self.0.close_path();
    }
}
