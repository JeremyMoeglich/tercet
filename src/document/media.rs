//! GPU-backed previews. Keep texture registration, playback and decoder
//! lifetimes out of file selection and text loading.
pub mod audio;
mod frame;
pub mod svg;
pub mod video;
use super::{Document, Side};
use crate::{
    format::{FileInfo, Format, is_svg},
    pages::Source,
};
use anyhow::{Context, Result, ensure};
use eframe::{egui, egui_wgpu::RenderState};
pub use frame::{Bitmap, Frames, Texture, Textures};
use hayro_svg::hayro_syntax::Pdf;
use std::{io::Cursor, sync::Arc};

pub struct Pictures {
    pub pics: [Option<Arc<Picture>>; 2],
    pub file_info: FileInfo,
    pub media: Media,
}
pub enum Media {
    Image,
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
    pub fn format(&self) -> Format {
        match self.media {
            Media::Image => Format::Image,
            Media::Pdf(_) => Format::Pdf,
            Media::Video(ref v) if !v.visual => Format::Audio,
            Media::Video(_) => Format::Video,
        }
    }
    pub fn position(&self) -> usize {
        match &self.media {
            Media::Image => 0,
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

pub enum Pixels {
    Bitmap(Arc<Bitmap>),
    Vector(Box<vello::Scene>),
    Preview(svg::Preview),
}

pub struct Decoder {
    textures: Textures,
    svgs: svg::Cache,
}

impl Decoder {
    pub fn new(gpu: RenderState) -> Self {
        Self {
            textures: Textures::new(gpu),
            svgs: svg::Cache::default(),
        }
    }

    pub fn frames(&self) -> Frames {
        Frames::new(self.textures.clone())
    }

    pub fn textures(&self) -> Textures {
        self.textures.clone()
    }

    pub(super) fn picture(&mut self, data: Vec<u8>) -> Result<Arc<Picture>> {
        if is_svg(&data) {
            return self.svgs.open(&self.textures, data);
        }
        let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(192 << 20);
        reader.limits(limits);
        let img = reader.decode()?.into_rgba8();
        let (w, h) = img.dimensions();
        ensure!(
            w > 0 && h > 0 && w <= 8192 && h <= 8192,
            "Unsupported image dimensions"
        );
        Ok(Arc::new(Picture {
            size: egui::vec2(w as f32, h as f32),
            pixels: Pixels::Bitmap(Arc::new(self.textures.bitmap(w, h, &img, false))),
        }))
    }

    pub fn clear(&mut self) {
        self.svgs = Default::default();
    }

    pub fn pdf_page(&mut self, pdf: &Arc<PdfPair>, requested: usize) -> Result<Document> {
        let counts = pdf
            .files
            .each_ref()
            .map(|file| file.as_ref().map_or(0, |f| f.pages().len()));
        let count = counts[0].max(counts[1]);
        ensure!(count > 0, "PDF contains no pages");
        let page = requested.min(count - 1);
        let mut pics = [None, None];
        for (i, file) in pdf.files.iter().enumerate() {
            if let Some(p) = file.as_ref().and_then(|f| f.pages().get(page)) {
                let svg = hayro_svg::convert(
                    p,
                    &hayro_svg::RenderCache::new(),
                    &Default::default(),
                    &hayro_svg::SvgRenderSettings { bg_color: [255; 4] },
                );
                pics[i] = Some(
                    self.svgs
                        .open(&self.textures, svg.into_bytes())
                        .context(Side(i))?,
                );
            }
        }
        Ok(Document::Images(Pictures {
            pics,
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
    ) -> Result<Document> {
        if format == Format::Pdf {
            let mut pair = PdfPair {
                file_info,
                files: [None, None],
            };
            for (i, (file, src)) in pair.files.iter_mut().zip(sources).enumerate() {
                if let Some(src) = src
                    && src.size > 0
                {
                    *file = Some(Pdf::new(src.all().context(Side(i))?).context(Side(i))?);
                }
            }
            self.pdf_page(&Arc::new(pair), page)
        } else {
            let mut pics = [None, None];
            for (i, (pic, src)) in pics.iter_mut().zip(sources).enumerate() {
                if let Some(src) = src
                    && src.size > 0
                {
                    *pic = Some(self.picture(src.all().context(Side(i))?).context(Side(i))?);
                }
            }
            ensure!(pics.iter().any(Option::is_some), "Empty image");
            Ok(Document::Images(Pictures {
                pics,
                file_info,
                media: Media::Image,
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
