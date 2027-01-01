use super::{Bitmap, Picture, Pixels, Textures, difference::Difference, egui, worker::Task};
use crate::work::caught;
use anyhow::{Context, Result};
use resvg::{tiny_skia, usvg};
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicU32, Ordering},
};
use vello::{Scene, peniko::Fill};
use vello_svg::util;

pub const PREVIEW: u32 = 128;
pub const MAX_EDGE: u32 = 2048;
// Enough for a letter on a page to matter.
const COMPARED: u32 = 1024;

fn parse(data: &[u8]) -> Result<usvg::Tree> {
    let mut opts = usvg::Options::default();
    // A Git blob is self-contained. Allow data: images but never resolve
    // references against the checkout or the process's working directory.
    opts.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let select = usvg::FontResolver::default_font_selector();
    opts.font_resolver.select_font = Box::new(move |font, db| {
        static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
            let mut fonts = usvg::fontdb::Database::new();
            fonts.load_system_fonts();
            Arc::new(fonts)
        });
        if db.is_empty() {
            *db = FONTS.clone();
        }
        select(font, db)
    });
    Ok(usvg::Tree::from_data(data, &opts)?)
}

fn render(tree: &usvg::Tree, edge: u32) -> Result<tiny_skia::Pixmap> {
    let size = tree.size();
    let scale = edge as f32 / size.width().max(size.height());
    let dim = |v: f32| (v * scale).round().clamp(1., edge as f32) as u32;
    draw(tree, [dim(size.width()), dim(size.height())])
}

/// All of it in this many pixels.
fn draw(tree: &usvg::Tree, [width, height]: [u32; 2]) -> Result<tiny_skia::Pixmap> {
    let size = tree.size();
    let mut pixels =
        tiny_skia::Pixmap::new(width, height).context("Invalid SVG preview dimensions")?;
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(
            width as f32 / size.width(),
            height as f32 / size.height(),
        ),
        &mut pixels.as_mut(),
    );
    Ok(pixels)
}

/// A drawing that the graphics card can't do by itself.
pub struct Preview {
    /// All of it, as far as that isn't too large.
    pub bitmap: Mutex<Arc<Bitmap>>,
    pub(super) bytes: Arc<[u8]>,
    tree: usvg::Tree,
    rendered: AtomicU32,
    /// What is on screen once it is larger than that.
    pub detail: Mutex<Option<Arc<Detail>>>,
    // In units of the file, as it was painted last.
    visible: Mutex<egui::Rect>,
    /// Counts up whenever there is something better to show.
    pub version: AtomicU32,
}

pub struct Detail {
    pub bitmap: Bitmap,
    /// In units of the file.
    pub area: egui::Rect,
    scale: f32,
}

impl Preview {
    /// Tell which part is on screen.
    pub fn look(&self, visible: egui::Rect) {
        *self.visible.lock().unwrap() = visible;
    }

    fn lacks(&self, scale: f32) -> Option<egui::Rect> {
        let visible = *self.visible.lock().unwrap();
        let detail = self.detail.lock().unwrap();
        let enough = |detail: &Arc<Detail>| {
            // Painting rounds to whole pixels.
            let area = detail.area.expand(1. / scale);
            detail.scale >= 0.999 * scale && area.contains_rect(visible)
        };
        let lacks = visible.is_positive() && !detail.as_ref().is_some_and(enough);
        lacks.then_some(visible)
    }

    // With some of what is around it, since the reader moves on from here.
    fn zoom(&self, textures: &Textures, visible: egui::Rect, scale: f32) -> Result<()> {
        let area = visible.expand2(visible.size() * 0.25);
        let (pixels, area) = part(&self.tree, area, scale, textures.largest())?;
        *self.detail.lock().unwrap() = Some(Arc::new(Detail {
            bitmap: raster(textures, pixels),
            area,
            scale,
        }));
        self.version.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

/// An area of it in units of the file, grown to whole pixels. Returns where
/// that is.
fn part(
    tree: &usvg::Tree,
    area: egui::Rect,
    scale: f32,
    most: u32,
) -> Result<(tiny_skia::Pixmap, egui::Rect)> {
    let size = egui::vec2(tree.size().width(), tree.size().height());
    let area = area.intersect(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
    let min = (area.min * scale).floor();
    let extent = ((area.max * scale).ceil() - min)
        .clamp(egui::Vec2::splat(1.), egui::Vec2::splat(most as f32));
    let mut pixels = tiny_skia::Pixmap::new(extent.x as u32, extent.y as u32)
        .context("Invalid SVG preview dimensions")?;
    let place = tiny_skia::Transform::from_scale(scale, scale).post_translate(-min.x, -min.y);
    resvg::render(tree, place, &mut pixels.as_mut());
    let area = egui::Rect::from_min_size(min / scale, extent / scale);
    Ok((pixels, area))
}

/// `edge` is how large to draw it for now if the graphics card can't.
pub(super) fn open(textures: &Textures, bytes: &Arc<[u8]>, edge: u32) -> Result<Picture> {
    let tree = parse(bytes)?;
    let size = egui::vec2(tree.size().width(), tree.size().height());
    let pixels = if let Some(scene) = textures.compute().then(|| vector_scene(&tree)).flatten() {
        Pixels::Vector(Box::new(scene), bytes.clone())
    } else {
        let pixels = render(&tree, edge)?;
        Pixels::Preview(Box::new(Preview {
            bitmap: Mutex::new(Arc::new(raster(textures, pixels))),
            bytes: bytes.clone(),
            tree,
            rendered: AtomicU32::new(edge),
            detail: Mutex::default(),
            visible: Mutex::new(egui::Rect::NOTHING),
            version: AtomicU32::new(0),
        }))
    };
    Ok(Picture::new(size, pixels))
}

fn raster(textures: &Textures, pixels: tiny_skia::Pixmap) -> Bitmap {
    let (w, h) = (pixels.width(), pixels.height());
    textures.bitmap(w, h, &pixels.take_demultiplied(), true)
}

/// Draw what is on screen as sharp as the display is. `scale` is in physical
/// pixels per unit of the file.
pub fn refine(picture: &Arc<Picture>, scale: f32) -> Vec<Task> {
    let Pixels::Preview(shown) = &picture.pixels else {
        return vec![];
    };
    let mut tasks: Vec<Task> = vec![];
    let extent = (picture.size.max_elem() * scale).round();
    if extent > MAX_EDGE as f32 && shown.lacks(scale).is_some() {
        let picture = Arc::downgrade(picture);
        tasks.push(Box::new(move |textures| {
            let Some(picture) = picture.upgrade() else {
                return;
            };
            if let Pixels::Preview(shown) = &picture.pixels
                && let Some(visible) = shown.lacks(scale)
            {
                // Without a better one, keep what there is.
                let _ = caught(|| shown.zoom(textures, visible, scale));
            }
        }));
    }
    let edge = extent.min(MAX_EDGE as f32) as u32;
    if edge > shown.rendered.load(Ordering::Relaxed) {
        let picture = Arc::downgrade(picture);
        tasks.push(Box::new(move |textures| {
            let Some(picture) = picture.upgrade() else {
                return;
            };
            let Pixels::Preview(shown) = &picture.pixels else {
                return;
            };
            if shown.rendered.load(Ordering::Relaxed) >= edge {
                return;
            }
            if let Ok(pixels) = caught(|| render(&shown.tree, edge)).flatten() {
                *shown.bitmap.lock().unwrap() = Arc::new(raster(textures, pixels));
            }
            shown.rendered.store(edge, Ordering::Relaxed);
            shown.version.fetch_add(1, Ordering::Release);
        }));
    }
    tasks
}

/// Draw it once in the pixels that it has at its own size.
pub fn fix(picture: &Arc<Picture>) -> Option<Task> {
    picture
        .drawing()
        .filter(|_| picture.fixed.get().is_none())?;
    let picture = Arc::downgrade(picture);
    Some(Box::new(move |textures| {
        let Some(picture) = picture.upgrade() else {
            return;
        };
        if picture.fixed.get().is_some() {
            return;
        }
        let most = textures.largest() as f32;
        let extent = (picture.size.round()).clamp(egui::Vec2::splat(1.), egui::Vec2::splat(most));
        let extent = [extent.x as u32, extent.y as u32];
        let Some(bytes) = picture.drawing() else {
            return;
        };
        if let Ok(pixels) = caught(|| draw(&parse(bytes)?, extent)).flatten() {
            let pixels = pixels.take_demultiplied();
            let bitmap = textures.bitmap(extent[0], extent[1], &pixels, false);
            let pixels = Pixels::Bitmap(Arc::new(bitmap));
            let _ = picture
                .fixed
                .set(Arc::new(Picture::new(picture.size, pixels)));
        }
    }))
}

/// Drawn on its own, as large as it gets on screen.
pub fn image(bytes: &[u8]) -> Result<image::RgbaImage> {
    let pixels = render(&parse(bytes)?, MAX_EDGE)?;
    let (width, height) = (pixels.width(), pixels.height());
    image::RgbaImage::from_raw(width, height, pixels.take_demultiplied()).context("Invalid image")
}

/// Where two drawings of the same size differ.
pub fn difference(pair: [&Picture; 2]) -> Option<Difference> {
    let [before, after] = pair.map(Picture::drawing);
    let (before, after) = (before?, after?);
    let size = pair[0].size;
    if pair[1].size != size {
        return None;
    }
    let draw = |bytes| parse(bytes).and_then(|tree| render(&tree, COMPARED));
    let (before, after) = (draw(before).ok()?, draw(after).ok()?);
    let extent = [before.width() as usize, before.height() as usize];
    Some(Difference::of([before.data(), after.data()], extent, size))
}

// Only submit path artwork that Vello can represent. In particular, adding
// a compositing layer for every transform-only group can exhaust Vello's
// blend stack on large surfaces. usvg already provides absolute transforms.
fn vector_scene(tree: &usvg::Tree) -> Option<Scene> {
    if !tree.filters().is_empty()
        || !tree.masks().is_empty()
        || !tree.patterns().is_empty()
        || tree
            .linear_gradients()
            .iter()
            .any(|g| g.spread_method() != usvg::SpreadMethod::Pad)
        || tree.radial_gradients().iter().any(|g| {
            g.spread_method() != usvg::SpreadMethod::Pad || g.cx() != g.fx() || g.cy() != g.fy()
        })
    {
        return None;
    }
    let mut scene = Scene::new();
    draw_group(&mut scene, tree.root(), 0)?;
    Some(scene)
}

fn draw_group(scene: &mut Scene, group: &usvg::Group, depth: usize) -> Option<()> {
    let layer = group.should_isolate();
    let depth = depth + usize::from(layer);
    // Vello 0.12 keeps four blend levels per pixel before spilling to a
    // fixed-size scratch buffer. Deeper scenes go through resvg intact.
    if depth > 4 || group.blend_mode() != usvg::BlendMode::Normal {
        return None;
    }
    if layer {
        let opacity = group.opacity().get();
        let transform = util::to_affine(&group.abs_transform());
        let blend = vello::peniko::Mix::Normal;
        if let Some(clip) = group.clip_path() {
            let [usvg::Node::Path(path)] = clip.root().children() else {
                return None;
            };
            if clip.clip_path().is_some()
                || !clip.transform().is_identity()
                || !path.abs_transform().is_identity()
                || !path.is_visible()
            {
                return None;
            }
            scene.push_layer(
                fill_rule(path.fill()?),
                blend,
                opacity,
                transform,
                &util::to_bez_path(path),
            );
        } else {
            let b = group.layer_bounding_box();
            let rect = vello::kurbo::Rect::new(
                b.left() as f64,
                b.top() as f64,
                b.right() as f64,
                b.bottom() as f64,
            );
            scene.push_layer(Fill::NonZero, blend, opacity, transform, &rect);
        }
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => draw_group(scene, g, depth)?,
            usvg::Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }
                if !path.rendering_mode().use_shape_antialiasing()
                    || path.paint_order() != usvg::PaintOrder::FillAndStroke
                {
                    return None;
                }
                let shape = util::to_bez_path(path);
                let transform = util::to_affine(&path.abs_transform());
                if let Some(fill) = path.fill() {
                    let (brush, bt) = util::to_brush(fill.paint(), fill.opacity())?;
                    scene.fill(fill_rule(fill), transform, &brush, Some(bt), &shape);
                }
                if let Some(stroke) = path.stroke() {
                    let (brush, bt) = util::to_brush(stroke.paint(), stroke.opacity())?;
                    scene.stroke(
                        &util::to_stroke(stroke),
                        transform,
                        &brush,
                        Some(bt),
                        &shape,
                    );
                }
            }
            // Its letters as paths.
            usvg::Node::Text(text) => draw_group(scene, text.flattened(), depth)?,
            usvg::Node::Image(_) => return None,
        }
    }
    if layer {
        scene.pop_layer();
    }
    Some(())
}

fn fill_rule(fill: &usvg::Fill) -> Fill {
    match fill.rule() {
        usvg::FillRule::EvenOdd => Fill::EvenOdd,
        usvg::FillRule::NonZero => Fill::NonZero,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_stay_without_isolating_coordinate_changes() {
        let tree = parse(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
          <clipPath id="disc"><circle cx="16" cy="16" r="12"/></clipPath>
          <rect width="32" height="32" clip-path="url(#disc)"/></svg>"#,
        )
        .unwrap();
        let scene = vector_scene(&tree).expect("a clip should take the GPU path");
        assert!(scene.encoding().n_clips > 0);
        assert_eq!(scene.encoding().n_open_clips, 0);
        // These five nested transforms would exhaust the per-pixel blend
        // stack if translated into Vello layers.
        let nested = parse(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
          <g transform="translate(2 2)"><g transform="scale(2)"><g transform="translate(2 2)">
          <g transform="scale(2)"><g transform="translate(2 2)"><rect width="2" height="2"/>
          </g></g></g></g></g></svg>"#,
        )
        .unwrap();
        let flat = vector_scene(&nested).unwrap();
        assert_eq!(flat.encoding().n_clips, 0);
        assert!(!flat.encoding().is_empty());
    }

    #[test]
    fn resvg_preserves_the_mask_and_premultiplied_color() {
        let tree = parse(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
          <mask id="half"><rect width="50" height="50" fill="white"/></mask>
          <rect width="100" height="50" fill="red" fill-opacity="0.5" mask="url(#half)"/>
        </svg>"#,
        )
        .unwrap();
        assert!(vector_scene(&tree).is_none());
        let px = render(&tree, 320).unwrap();
        assert_eq!((px.width(), px.height()), (320, 160));
        let red = px.pixel(60, 80).unwrap();
        assert_eq!(red.red(), red.alpha());
        assert!(red.alpha().abs_diff(128) <= 1);
        assert_eq!(px.pixel(270, 80).unwrap().alpha(), 0);
    }

    #[test]
    fn a_part_is_the_same_as_in_the_whole_drawing() {
        let tree = parse(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
          <mask id="m"><rect width="40" height="20" fill="white"/></mask>
          <g mask="url(#m)"><circle cx="21" cy="9" r="7" fill="red"/>
          <path d="M3 2 L37 18" stroke="blue"/></g></svg>"#,
        )
        .unwrap();
        let whole = render(&tree, 400).unwrap();
        let area = egui::Rect::from_min_max(egui::pos2(15.03, 4.), egui::pos2(50., 12.57));
        let (pixels, place) = part(&tree, area, 10., 8192).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (250, 86));
        assert!((place.min - egui::pos2(15., 4.)).length() < 1e-4);
        for (x, y) in (0..250).flat_map(|x| (0..86).map(move |y| (x, y))) {
            let [part, all] = [pixels.pixel(x, y), whole.pixel(x + 150, y + 40)].map(|p| {
                p.map(|p| [p.red(), p.green(), p.blue(), p.alpha()])
                    .unwrap()
            });
            let off = part.iter().zip(all).map(|(a, b)| a.abs_diff(b)).max();
            assert!(off <= Some(2), "{x} {y}: {part:?} {all:?}");
        }
    }

    #[test]
    fn complex_clip_is_not_reduced_to_its_first_path() {
        let tree = parse(br#"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="10">
          <clipPath id="ends"><rect width="10" height="10"/><rect x="40" width="10" height="10"/></clipPath>
          <rect width="50" height="10" clip-path="url(#ends)"/>
        </svg>"#).unwrap();
        assert!(vector_scene(&tree).is_none());
        let px = render(&tree, 50).unwrap();
        assert_eq!(
            [5, 25, 45].map(|x| px.pixel(x, 5).unwrap().alpha()),
            [255, 0, 255]
        );
    }

    #[test]
    fn relative_references_cannot_read_the_checkout() {
        let tree = parse(br#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
          <image width="16" height="16" xlink:href="assets/icon/16.png"/>
        </svg>"#).unwrap();
        assert!(render(&tree, 16).unwrap().data().iter().all(|b| *b == 0));
    }
}
