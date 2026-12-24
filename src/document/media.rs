//! GPU-backed previews. Keep texture registration, playback and decoder
//! lifetimes out of file selection and text loading.
pub mod audio;
pub mod difference;
mod frame;
pub mod raster;
pub mod svg;
pub mod video;
use super::{Document, Side};
use crate::{
    format::{FileInfo, Format, is_svg},
    pages::Source,
};
use anyhow::{Context, Result, ensure};
use difference::Difference;
use eframe::{egui, egui_wgpu::RenderState};
pub use frame::{Bitmap, Frames, Texture, Textures};
use hayro_svg::hayro_syntax::Pdf;
use std::{collections::VecDeque, sync::Arc};

pub struct Pictures {
    pub pics: [Option<Arc<Picture>>; 2],
    pub file_info: FileInfo,
    pub media: Media,
}
pub enum Media {
    /// With how two of the same size compare.
    Image(Option<Difference>),
    Pdf(Pagination),
    Video(Box<video::Player>),
}
impl Pictures {
    pub fn pdf(&self) -> Option<&Pagination> {
        if let Media::Pdf(p) = &self.media {
            Some(p)
        } else {
            None
        }
    }
    /// The larger of both in each direction.
    pub fn size(&self) -> egui::Vec2 {
        let sizes = self.pics.iter().flatten().map(|pic| pic.size);
        sizes.fold(egui::Vec2::ZERO, egui::Vec2::max)
    }
    pub fn difference(&self) -> Option<&Difference> {
        match &self.media {
            Media::Image(difference) => difference.as_ref(),
            _ => None,
        }
    }
    pub fn format(&self) -> Format {
        match self.media {
            Media::Image(_) => Format::Image,
            Media::Pdf(_) => Format::Pdf,
            Media::Video(ref v) if !v.visual => Format::Audio,
            Media::Video(_) => Format::Video,
        }
    }
    pub fn position(&self) -> usize {
        match &self.media {
            Media::Image(_) => 0,
            Media::Pdf(p) => p.page,
            Media::Video(v) => v.position(),
        }
    }
}

pub struct Pagination {
    pub page: usize,
    pub counts: [usize; 2],
    pub source: Arc<PdfPair>,
}

pub struct PdfPair {
    file_info: FileInfo,
    files: [Option<Pdf>; 2],
}

pub struct Picture {
    pub size: egui::Vec2,
    pub pixels: Pixels,
}

impl Picture {
    /// The size in memory if the image had to be reduced to fit there.
    pub fn reduced(&self) -> Option<egui::Vec2> {
        match &self.pixels {
            Pixels::Bitmap(bitmap) => Some(bitmap.size()).filter(|&size| size != self.size),
            _ => None,
        }
    }
}

pub enum Pixels {
    Bitmap(Arc<Bitmap>),
    Vector(Box<vello::Scene>),
    Preview(svg::Preview),
}

// What was shown last or may come next. The exact bytes are the key across
// revisions and working tree edits.
#[derive(Default)]
struct Cache(VecDeque<(Arc<[u8]>, Arc<Picture>)>);

impl Cache {
    fn find(&self, data: &[u8]) -> Option<Arc<Picture>> {
        let (_, picture) = self.0.iter().find(|(key, _)| **key == *data)?;
        Some(picture.clone())
    }

    fn keep(&mut self, data: Arc<[u8]>, picture: Arc<Picture>) {
        self.0.retain(|(key, _)| *key != data);
        self.0.push_front((data, picture));
        self.0.truncate(16);
        let mut total = 0;
        self.0.retain(|(data, picture)| {
            total += data.len()
                + match &picture.pixels {
                    Pixels::Bitmap(bitmap) => (bitmap.size().x * bitmap.size().y) as usize * 4,
                    _ => data.len() * 8,
                };
            total <= 256 << 20
        });
    }
}

type Cancel<'a> = &'a (dyn Fn() -> bool + Sync);

pub struct Decoder {
    textures: Textures,
    cache: Cache,
}

impl Decoder {
    pub fn new(gpu: RenderState) -> Self {
        Self {
            textures: Textures::new(gpu),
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
        files: [Option<Vec<u8>>; 2],
        cancel: Cancel,
    ) -> Result<[Option<Arc<Picture>>; 2]> {
        let (textures, cache) = (&self.textures, &self.cache);
        let opened = std::thread::scope(|scope| {
            let started = files.map(|file| {
                let data: Arc<[u8]> = file?.into();
                Some(scope.spawn(move || {
                    let picture = match cache.find(&data) {
                        Some(picture) => picture,
                        None => Arc::new(open(textures, &data, cancel)?),
                    };
                    anyhow::Ok((data, picture))
                }))
            });
            started.map(|side| {
                Some(side?.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("The decoder cannot handle this file"))
                }))
            })
        });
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
    fn difference(&self, pics: &[Option<Arc<Picture>>; 2], cancel: Cancel) -> Option<Difference> {
        let [Some(before), Some(after)] = pics else {
            return None;
        };
        let (Pixels::Bitmap(a), Pixels::Bitmap(b)) = (&before.pixels, &after.pixels) else {
            return None;
        };
        if before.size != after.size {
            return None;
        }
        Difference::between(&self.textures.gpu, [a, b], before.size, cancel)
    }

    pub fn clear(&mut self) {
        self.cache = Default::default();
    }

    pub fn pdf_page(
        &mut self,
        pdf: &Arc<PdfPair>,
        requested: usize,
        cancel: Cancel,
    ) -> Result<Document> {
        let counts = pdf
            .files
            .each_ref()
            .map(|file| file.as_ref().map_or(0, |f| f.pages().len()));
        let count = counts[0].max(counts[1]);
        ensure!(count > 0, "PDF contains no pages");
        let page = requested.min(count - 1);
        let pages = pdf.files.each_ref().map(|file| {
            let svg = hayro_svg::convert(
                file.as_ref()?.pages().get(page)?,
                &hayro_svg::RenderCache::new(),
                &Default::default(),
                &hayro_svg::SvgRenderSettings { bg_color: [255; 4] },
            );
            Some(svg.into_bytes())
        });
        Ok(Document::Images(Pictures {
            pics: self.pictures(pages, cancel)?,
            file_info: pdf.file_info,
            media: Media::Pdf(Pagination {
                page,
                counts,
                source: pdf.clone(),
            }),
        }))
    }

    pub(super) fn preview(
        &mut self,
        sources: &mut [Option<Source>; 2],
        format: Format,
        file_info: FileInfo,
        page: usize,
        cancel: Cancel,
    ) -> Result<Document> {
        let mut files = [None, None];
        for (i, (file, src)) in files.iter_mut().zip(sources).enumerate() {
            if let Some(src) = src
                && src.size > 0
            {
                *file = Some(src.all().context(Side(i))?);
            }
        }
        ensure!(files.iter().any(Option::is_some), "The file is empty");
        if format == Format::Pdf {
            let mut pair = PdfPair {
                file_info,
                files: [None, None],
            };
            for (i, (pdf, file)) in pair.files.iter_mut().zip(files).enumerate() {
                if let Some(data) = file {
                    *pdf = Some(Pdf::new(data).context(Side(i))?);
                }
            }
            self.pdf_page(&Arc::new(pair), page, cancel)
        } else {
            let pics = self.pictures(files, cancel)?;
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
        cancel: &dyn Fn() -> bool,
    ) -> Result<Document> {
        video::Player::open(&self.textures, sources, info, block, cancel)
            .map(Document::Images)
            .context(video::Problem)
    }
}

fn open(textures: &Textures, data: &Arc<[u8]>, cancel: Cancel) -> Result<Picture> {
    if is_svg(data) {
        return svg::open(textures, data);
    }
    let limit = textures.gpu.device.limits().max_texture_dimension_2d;
    let image = raster::decode(data, limit, cancel)?;
    let bitmap = textures.bitmap(image.width, image.height, &image.pixels, false);
    Ok(Picture {
        size: image.size,
        pixels: Pixels::Bitmap(Arc::new(bitmap)),
    })
}
