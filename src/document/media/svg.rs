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
    let mut pixels = tiny_skia::Pixmap::new(dim(size.width()), dim(size.height()))
        .context("Invalid SVG preview dimensions")?;
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(
            pixels.width() as f32 / size.width(),
            pixels.height() as f32 / size.height(),
        ),
        &mut pixels.as_mut(),
    );
    Ok(pixels)
}

pub struct Preview {
    pub bitmap: Mutex<Arc<Bitmap>>,
    pub(super) bytes: Arc<[u8]>,
    pub rendered: AtomicU32,
}

/// `edge` is how large to draw it for now if the graphics card can't.
pub(super) fn open(textures: &Textures, bytes: &Arc<[u8]>, edge: u32) -> Result<Picture> {
    let tree = parse(bytes)?;
    let size = egui::vec2(tree.size().width(), tree.size().height());
    let pixels = if let Some(scene) = textures.compute().then(|| vector_scene(&tree)).flatten() {
        Pixels::Vector(Box::new(scene), bytes.clone())
    } else {
        let pixels = render(&tree, edge)?;
        Pixels::Preview(Preview {
            bitmap: Mutex::new(Arc::new(raster(textures, pixels))),
            bytes: bytes.clone(),
            rendered: AtomicU32::new(edge),
        })
    };
    Ok(Picture {
        size,
        pixels,
        lossy: false,
        animated: false,
    })
}

fn raster(textures: &Textures, pixels: tiny_skia::Pixmap) -> Bitmap {
    let (w, h) = (pixels.width(), pixels.height());
    textures.bitmap(w, h, &pixels.take_demultiplied(), true)
}

/// Redraw a picture that is shown larger than it was drawn. `scale` is in
/// physical pixels per unit of the file.
pub fn refine(picture: &Arc<Picture>, scale: f32) -> Option<Task> {
    let Pixels::Preview(shown) = &picture.pixels else {
        return None;
    };
    let edge = (picture.size.max_elem() * scale)
        .round()
        .min(MAX_EDGE as f32) as u32;
    if edge <= shown.rendered.load(Ordering::Relaxed) {
        return None;
    }
    let picture = Arc::downgrade(picture);
    Some(Box::new(move |textures| {
        let Some(picture) = picture.upgrade() else {
            return;
        };
        let Pixels::Preview(shown) = &picture.pixels else {
            return;
        };
        if shown.rendered.load(Ordering::Relaxed) >= edge {
            return;
        }
        // Without a better one, keep what there is.
        if let Ok(pixels) = caught(|| render(&parse(&shown.bytes)?, edge)).flatten() {
            *shown.bitmap.lock().unwrap() = Arc::new(raster(textures, pixels));
        }
        shown.rendered.store(edge, Ordering::Release);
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
    let [before, after] = pair.map(|picture| match &picture.pixels {
        Pixels::Vector(_, bytes) | Pixels::Preview(Preview { bytes, .. }) => Some(bytes),
        Pixels::Bitmap(_) => None,
    });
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
            usvg::Node::Text(_) | usvg::Node::Image(_) => return None,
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
