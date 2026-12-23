//! GPU-backed previews. Keep texture registration, playback and decoder
//! lifetimes out of file selection and text loading.
pub mod svg;
pub mod video;
use super::{Document, Side};
use crate::pages::{FileInfo, Format, Source, is_svg};
use anyhow::{Context, Result, ensure};
use eframe::{
    egui::{self, TextureId},
    egui_wgpu::RenderState,
};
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
    Bitmap(Texture),
    Vector(vello::Scene),
    Preview(svg::Preview),
}

pub struct Texture {
    pub id: TextureId,
    state: RenderState,
}

impl Drop for Texture {
    fn drop(&mut self) {
        self.state.renderer.write().free_texture(&self.id);
    }
}

impl Texture {
    fn register(gpu: &RenderState, view: &wgpu::TextureView) -> Self {
        let id = gpu.renderer.write().register_native_texture(
            &gpu.device,
            view,
            wgpu::FilterMode::Linear,
        );
        Self {
            id,
            state: gpu.clone(),
        }
    }
}

fn texture(gpu: &RenderState, w: u32, h: u32, usage: wgpu::TextureUsages) -> wgpu::Texture {
    let extent = wgpu::Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("review image"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        view_formats: &[],
        usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
    })
}

fn rgba(
    gpu: &RenderState,
    w: u32,
    h: u32,
    pixels: &[u8],
    usage: wgpu::TextureUsages,
) -> wgpu::TextureView {
    let texture = texture(gpu, w, h, wgpu::TextureUsages::COPY_DST | usage);
    upload(&gpu.queue, &texture, pixels);
    texture.create_view(&Default::default())
}

fn upload(queue: &wgpu::Queue, texture: &wgpu::Texture, pixels: &[u8]) {
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * texture.width()),
            rows_per_image: None,
        },
        texture.size(),
    );
}

#[derive(Clone)]
struct Textures {
    gpu: RenderState,
    premultiply: wgpu::RenderPipeline,
}
impl Textures {
    // Vello and bitmap decoders need this pass. resvg
    // already produces the premultiplied RGBA that egui samples.
    fn premultiply(&self, view: &wgpu::TextureView) {
        let gpu = &self.gpu;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Premultiply image"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.premultiply);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit([encoder.finish()]);
    }
}

pub struct Decoder {
    textures: Textures,
    svgs: svg::Cache,
}

impl Decoder {
    pub fn new(gpu: RenderState) -> Self {
        let premultiply = crate::paint::premultiply(&gpu.device);
        Self {
            textures: Textures { gpu, premultiply },
            svgs: svg::Cache::default(),
        }
    }

    pub fn vectors(&self) -> Result<svg::Vectors> {
        svg::Vectors::new(self.textures.clone())
    }

    fn picture(&mut self, data: Vec<u8>) -> Result<Arc<Picture>> {
        if is_svg(&data) {
            return self.svgs.open(&self.textures.gpu, data);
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
        let view = rgba(
            &self.textures.gpu,
            w,
            h,
            &img,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        self.textures.premultiply(&view);
        Ok(Arc::new(Picture {
            size: egui::vec2(w as f32, h as f32),
            pixels: Pixels::Bitmap(Texture::register(&self.textures.gpu, &view)),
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
                        .open(&self.textures.gpu, svg.into_bytes())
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
        video::Player::open(&self.textures.gpu, sources, info, block, cancel)
            .map(Document::Images)
            .context(video::Problem)
    }
}
