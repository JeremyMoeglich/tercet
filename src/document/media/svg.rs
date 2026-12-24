use super::{Bitmap, Picture, Pixels, Textures, egui};
use crate::work::{Generation, Ticket};
use anyhow::{Context, Result};
use resvg::{tiny_skia, usvg};
use std::{
    collections::VecDeque,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
};
use vello::{Scene, peniko::Fill};
use vello_svg::util;

const PREVIEW: u32 = 128;
pub const MAX_EDGE: u32 = 2048;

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
    bytes: Arc<[u8]>,
    pub rendered: AtomicU32,
}

// The exact bytes are the cache key across revisions and working tree edits.
#[derive(Default)]
pub(super) struct Cache(VecDeque<(Arc<[u8]>, Arc<Picture>)>);

impl Cache {
    pub(super) fn open(&mut self, textures: &Textures, bytes: Vec<u8>) -> Result<Arc<Picture>> {
        if let Some(i) = self.0.iter().position(|(data, _)| **data == bytes) {
            let entry = self.0.remove(i).unwrap();
            let picture = entry.1.clone();
            self.0.push_front(entry);
            return Ok(picture);
        }
        let bytes: Arc<[u8]> = bytes.into();
        let tree = parse(&bytes)?;
        let size = egui::vec2(tree.size().width(), tree.size().height());
        let pixels = if let Some(scene) = textures.compute().then(|| vector_scene(&tree)).flatten()
        {
            Pixels::Vector(Box::new(scene))
        } else {
            let pixels = render(&tree, PREVIEW)?;
            Pixels::Preview(Preview {
                bitmap: Mutex::new(Arc::new(raster(textures, pixels))),
                bytes: bytes.clone(),
                rendered: AtomicU32::new(PREVIEW),
            })
        };
        let picture = Arc::new(Picture { size, pixels });
        if bytes.len() <= 4 << 20 {
            self.0.push_front((bytes, picture.clone()));
            self.0.truncate(4);
        }
        Ok(picture)
    }
}

fn raster(textures: &Textures, pixels: tiny_skia::Pixmap) -> Bitmap {
    let (w, h) = (pixels.width(), pixels.height());
    textures.bitmap(w, h, &pixels.take_demultiplied(), true)
}

type Batch = [Option<(Weak<Picture>, u32)>; 2];

// The file loader stays available for navigation during expensive renders.
// Queue both sides together so coalescing a resize never drops one revision.
pub struct Refiner {
    current: Generation,
    last: (u64, [Option<(*const Picture, u32)>; 2]),
    send: Option<mpsc::Sender<(Ticket, Batch)>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Refiner {
    pub fn new(ctx: egui::Context, current: Generation, textures: Textures) -> Self {
        let (send, rx) = mpsc::channel::<(Ticket, Batch)>();
        let worker = thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                let (id, batch) = rx.try_iter().last().unwrap_or(job);
                for (weak, edge) in batch.into_iter().flatten() {
                    if id.stale() {
                        break;
                    }
                    let Some(pic) = weak.upgrade() else { continue };
                    let Pixels::Preview(source) = &pic.pixels else {
                        continue;
                    };
                    if source.rendered.load(Ordering::Relaxed) >= edge {
                        continue;
                    }
                    let Ok(pixels) = parse(&source.bytes).and_then(|tree| render(&tree, edge))
                    else {
                        continue; // Keep the usable preview.
                    };
                    *source.bitmap.lock().unwrap() = Arc::new(raster(&textures, pixels));
                    source.rendered.store(edge, Ordering::Release);
                    ctx.request_repaint();
                }
            }
        });
        Self {
            current,
            last: (0, [None; 2]),
            send: Some(send),
            worker: Some(worker),
        }
    }

    pub fn request(&mut self, pics: &[Option<Arc<Picture>>; 2], scale: f32) {
        let id = self.current.current();
        let targets = pics.each_ref().map(|pic| {
            let p = pic.as_ref()?;
            let Pixels::Preview(src) = &p.pixels else {
                return None;
            };
            let extent = p.size.x.max(p.size.y) * scale;
            let edge = extent.round().min(MAX_EDGE as f32) as u32;
            (edge > src.rendered.load(Ordering::Relaxed)).then_some((Arc::as_ptr(p), edge))
        });
        if self.last == (id.id(), targets) {
            return;
        }
        self.last = (id.id(), targets);
        if targets != [None; 2]
            && let Some(send) = &self.send
        {
            let batch =
                std::array::from_fn(|i| Some((Arc::downgrade(pics[i].as_ref()?), targets[i]?.1)));
            let _ = send.send((id, batch));
        }
    }

    pub fn shutdown(&mut self) {
        self.send.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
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
