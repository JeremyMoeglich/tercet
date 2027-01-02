//! GPU-backed previews. Keep texture registration, playback and decoder
//! lifetimes out of file selection and text loading.
mod align;
pub mod audio;
pub mod difference;
mod frame;
pub mod pdf;
pub mod raster;
pub mod svg;
mod texture;
mod turn;
pub mod vector;
pub mod video;
pub mod worker;
use super::{Document, Side};
use crate::{
    format::{FileInfo, Format, is_svg},
    pages::{Source, secret::Passwords},
    work::caught,
};
use anyhow::{Context, Result, ensure};
use difference::Difference;
use eframe::{egui, egui_wgpu::RenderState};
pub use frame::{Bitmap, Frames, Texture, Textures};
use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock, Weak},
};

pub struct Pictures {
    pub pics: [Option<Arc<Picture>>; 2],
    pub file_info: FileInfo,
    pub media: Media,
}
pub enum Media {
    Image(Option<Arc<Difference>>),
    Video(Box<video::Player>),
}
impl Pictures {
    /// What a refresh can go on with.
    pub fn clips(&self) -> video::Clips {
        match &self.media {
            Media::Image(_) => Default::default(),
            Media::Video(player) => player.clips(),
        }
    }
    /// Replace what was open before a refresh without a visible break.
    pub fn follow(&mut self, old: &mut Self) {
        if let (Media::Video(new), Media::Video(player)) = (&mut self.media, &mut old.media) {
            new.follow(player);
            // The first frame of a new file takes a moment.
            for (new, old) in self.pics.iter_mut().zip(&old.pics) {
                if new.is_some() && old.is_some() {
                    new.clone_from(old);
                }
            }
        }
    }
    /// Let a video go on to the frame that is due.
    pub fn advance(&mut self, ctx: &egui::Context) -> Result<()> {
        if let Media::Video(player) = &mut self.media {
            player.advance(ctx)?;
            for (shown, picture) in self.pics.iter_mut().zip(player.pictures()) {
                if let Some(picture) = picture {
                    *shown = Some(picture.clone());
                }
            }
        }
        Ok(())
    }
    /// The larger of both in each direction.
    pub fn size(&self) -> egui::Vec2 {
        let sizes = self.pics.iter().flatten().map(|pic| pic.size);
        sizes.fold(egui::Vec2::ZERO, egui::Vec2::max)
    }
    pub fn difference(&self) -> Option<&Difference> {
        match &self.media {
            Media::Image(difference) => difference.as_deref(),
            _ => None,
        }
    }
    /// Where a version starts within the size of both.
    pub fn corner(&self, side: usize) -> egui::Vec2 {
        match (self.difference(), &self.pics[side]) {
            (Some(difference), _) => difference.corners[side],
            (None, Some(pic)) => (self.size() - pic.size) / 2.,
            _ => egui::Vec2::ZERO,
        }
    }
    /// Whether what is behind them can show through.
    pub fn transparent(&self) -> bool {
        match &self.media {
            Media::Image(_) => true,
            Media::Video(player) => player.animation,
        }
    }
    pub fn format(&self) -> Format {
        match self.media {
            Media::Image(_) => Format::Image,
            Media::Video(ref v) if !v.visual => Format::Audio,
            Media::Video(_) => Format::Video,
        }
    }
    pub fn position(&self) -> usize {
        match &self.media {
            Media::Image(_) => 0,
            Media::Video(v) => v.position(),
        }
    }
}

pub struct Picture {
    pub size: egui::Vec2,
    pub pixels: Pixels,
    /// The format changes what it stores.
    pub lossy: bool,
    /// The file has more frames than this one.
    pub animated: bool,
    /// A drawing in the pixels that it has at its own size, if somebody asked.
    pub fixed: OnceLock<Arc<Self>>,
}

impl Picture {
    pub fn new(size: egui::Vec2, pixels: Pixels) -> Self {
        Self {
            size,
            pixels,
            lossy: false,
            animated: false,
            fixed: OnceLock::new(),
        }
    }

    /// The source of one that has no pixels of its own.
    pub fn drawing(&self) -> Option<&Arc<[u8]>> {
        match &self.pixels {
            Pixels::Bitmap(_) => None,
            Pixels::Vector(vector) => Some(&vector.source),
            Pixels::Preview(preview) => Some(&preview.bytes),
        }
    }

    /// The size in memory if the image had to be reduced to fit there.
    pub fn reduced(&self) -> Option<egui::Vec2> {
        match &self.pixels {
            Pixels::Bitmap(bitmap) => Some(bitmap.size()).filter(|&size| size != self.size),
            _ => None,
        }
    }

    /// To use outside of Tercet. A drawing has no pixels of its own and comes
    /// out large.
    pub fn image(&self, textures: &Textures, cancel: Cancel) -> Result<image::RgbaImage> {
        match &self.pixels {
            Pixels::Bitmap(bitmap) => bitmap.image(textures, cancel),
            Pixels::Vector(vector) => svg::image(&vector.source),
            Pixels::Preview(preview) => svg::image(&preview.bytes),
        }
    }
}

pub enum Pixels {
    Bitmap(Arc<Bitmap>),
    Vector(Box<vector::Vector>),
    Preview(Box<svg::Preview>),
}

type Compared = ([Weak<Picture>; 2], Option<Arc<Difference>>);

// What was shown last or may come next. The exact bytes are the key across
// revisions and edits on disk.
#[derive(Default)]
struct Cache {
    pictures: VecDeque<(Arc<[u8]>, Arc<Picture>)>,
    compared: VecDeque<Compared>,
}

impl Cache {
    fn find(&self, data: &[u8]) -> Option<Arc<Picture>> {
        let (_, picture) = self.pictures.iter().find(|(key, _)| **key == *data)?;
        Some(picture.clone())
    }

    fn keep(&mut self, data: Arc<[u8]>, picture: Arc<Picture>) {
        self.pictures.retain(|(key, _)| *key != data);
        self.pictures.push_front((data, picture));
        self.pictures.truncate(16);
        let mut total = 0;
        self.pictures.retain(|(data, picture)| {
            total += data.len()
                + match &picture.pixels {
                    Pixels::Bitmap(bitmap) => (bitmap.size().x * bitmap.size().y) as usize * 4,
                    _ => data.len() * 8,
                };
            total <= 256 << 20
        });
    }
}

pub type Cancel<'a> = &'a (dyn Fn() -> bool + Sync);

pub struct Decoder {
    ctx: egui::Context,
    textures: Textures,
    cache: Cache,
}

impl Decoder {
    pub fn new(ctx: egui::Context, gpu: RenderState) -> Self {
        Self {
            textures: Textures::new(ctx.clone(), gpu),
            ctx,
            cache: Cache::default(),
        }
    }

    pub fn frames(&self) -> Frames {
        Frames::new(self.textures.clone())
    }

    pub fn textures(&self) -> Textures {
        self.textures.clone()
    }

    // Decode both versions at once. Starting a program for each takes longer
    // than most images do.
    pub(super) fn pictures(
        &mut self,
        mut files: [Option<Vec<u8>>; 2],
        secret: [bool; 2],
        cancel: Cancel,
    ) -> Result<[Option<Arc<Picture>>; 2]> {
        let (textures, cache) = (&self.textures, &self.cache);
        let opened = std::thread::scope(|scope| {
            let started = [0, 1].map(|i| {
                let data: Arc<[u8]> = files[i].take()?.into();
                let secret = secret[i];
                Some(scope.spawn(move || {
                    let picture = match cache.find(&data) {
                        Some(picture) => picture,
                        None => {
                            Arc::new(caught(|| open(textures, &data, secret, cancel)).flatten()?)
                        }
                    };
                    anyhow::Ok((data, picture))
                }))
            });
            started.map(|side| Some(side?.join().unwrap()))
        });
        // Whatever keeps both from opening, such as a missing program, isn't
        // the fault of one of them.
        let opened = match opened {
            [Some(Err(_)), Some(Err(error))] => return Err(error),
            opened => opened,
        };
        let mut pics = [None, None];
        for (i, side) in opened.into_iter().enumerate() {
            if let Some((data, picture)) = side.transpose().context(Side(i))? {
                self.cache.keep(data, picture.clone());
                pics[i] = Some(picture);
            }
        }
        Ok(pics)
    }

    // Pictures decoded earlier are only left on the graphics card, so both are
    // read back from there.
    fn difference(
        &mut self,
        pics: &[Option<Arc<Picture>>; 2],
        cancel: Cancel,
    ) -> Option<Arc<Difference>> {
        let [Some(before), Some(after)] = pics else {
            return None;
        };
        let (Pixels::Bitmap(a), Pixels::Bitmap(b)) = (&before.pixels, &after.pixels) else {
            return None;
        };
        let pair = [before, after].map(Arc::downgrade);
        let compared = &mut self.cache.compared;
        let mut known = compared.iter();
        if let Some((_, difference)) =
            known.find(|(known, _)| (0..2).all(|i| pair[i].ptr_eq(&known[i])))
        {
            return difference.clone();
        }
        let (textures, bitmaps) = (&self.textures, [&**a, &**b]);
        let lossy = before.lossy || after.lossy;
        let same = before.size == after.size && a.size() == b.size();
        let reduced = before.reduced().or(after.reduced()).is_some();
        let difference = if same {
            Difference::between(textures, bitmaps, before.size, lossy, cancel)
        } else if !reduced {
            Difference::aligned(textures, bitmaps, lossy, cancel)
        } else {
            None
        };
        let difference = difference.map(Arc::new);
        if !cancel() {
            compared.push_front((pair, difference.clone()));
            compared.truncate(16);
        }
        difference
    }

    pub fn clear(&mut self) {
        self.cache = Default::default();
    }

    pub(super) fn preview(
        &mut self,
        sources: &mut [Option<Source>; 2],
        format: Format,
        file_info: FileInfo,
        passwords: &Passwords,
        cancel: Cancel,
    ) -> Result<Document> {
        let secret = [0, 1].map(|i| sources[i].as_ref().is_some_and(|s| s.secret));
        let files = contents(sources)?;
        if format == Format::Pdf {
            pdf::Preview::open(&self.ctx, files, file_info, passwords)
                .map(|pages| Document::Pdf(Box::new(pages)))
        } else {
            let pics = self.pictures(files, secret, cancel)?;
            Ok(Document::Images(Pictures {
                media: Media::Image(self.difference(&pics, cancel)),
                pics,
                file_info,
            }))
        }
    }

    pub(super) fn video(
        &self,
        sources: [Option<Source>; 2],
        info: FileInfo,
        block: usize,
        known: &video::Clips,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Document> {
        video::Player::open(&self.textures, sources, info, block, known, cancel)
            .map(Document::Images)
            .context(video::Problem)
    }
}

/// Both versions as a whole. An empty one counts as missing.
pub(super) fn contents(sources: &mut [Option<Source>; 2]) -> Result<[Option<Vec<u8>>; 2]> {
    let mut files = [None, None];
    for (i, (file, src)) in files.iter_mut().zip(sources).enumerate() {
        if let Some(src) = src
            && src.size > 0
        {
            *file = Some(src.all().context(Side(i))?);
        }
    }
    ensure!(files.iter().any(Option::is_some), "The file is empty");
    Ok(files)
}

fn open(textures: &Textures, data: &Arc<[u8]>, secret: bool, cancel: Cancel) -> Result<Picture> {
    if is_svg(data) {
        return svg::open(textures, data, svg::PREVIEW);
    }
    let limit = textures.gpu.device.limits().max_texture_dimension_2d;
    let image = raster::decode(data, secret, limit, cancel)?;
    let bitmap = textures.bitmap(image.width, image.height, &image.pixels, false);
    Ok(Picture {
        lossy: raster::lossy(data),
        animated: raster::animated(data),
        ..Picture::new(image.size, Pixels::Bitmap(Arc::new(bitmap)))
    })
}
