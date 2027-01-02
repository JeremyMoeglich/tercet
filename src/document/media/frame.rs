//! Draws the visible part of a picture at the resolution of the display.
//! egui then shows the result pixel for pixel.
use super::{Cancel, Picture, Pixels, svg::MAX_EDGE, turn::Turn, vector::Vector};
use crate::paint::pipeline;
use anyhow::{Context, Result, ensure};
use eframe::{
    egui::{self, TextureId, Vec2, vec2},
    egui_wgpu::RenderState,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicU32, Ordering},
    },
};
use wgpu::{TextureFormat, TextureUsages, util::DeviceExt};

/// A texture that egui can draw.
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

    /// Color is multiplied by alpha, as egui expects.
    pub fn new(gpu: &RenderState, w: u32, h: u32, pixels: &[u8]) -> Self {
        let usage = TextureUsages::COPY_DST;
        let texture = texture(gpu, w, h, TextureFormat::Rgba8Unorm, usage);
        upload(&gpu.queue, &texture, pixels);
        Self::register(gpu, &texture.create_view(&Default::default()))
    }
}

fn texture(
    gpu: &RenderState,
    w: u32,
    h: u32,
    format: TextureFormat,
    usage: TextureUsages,
) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("review image"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        view_formats: &[],
        usage: TextureUsages::TEXTURE_BINDING | usage,
    })
}

/// Hand out bitmaps of the same size a few rows at a time, with the number of
/// bytes from one row to the next.
pub(super) fn read<const N: usize>(
    textures: &Textures,
    bitmaps: [&Bitmap; N],
    cancel: Cancel,
    mut take: impl FnMut([&[u8]; N], usize),
) -> Result<()> {
    let gpu = &textures.gpu;
    let (width, height) = (bitmaps[0].texture.width(), bitmaps[0].texture.height());
    let stride = (4 * width).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    // Each part waits for a frame of the window. A picture in 4K is one part.
    let most = ((32 << 20) / stride).clamp(1, height);
    let part = u64::from(stride * most);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Image rows"),
        size: part * N as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    for y in (0..height).step_by(most as usize) {
        ensure!(!cancel(), "Cancelled");
        let rows = most.min(height - y);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        for (i, bitmap) in bitmaps.into_iter().enumerate() {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d { x: 0, y, z: 0 },
                    ..bitmap.texture.as_image_copy()
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: part * i as u64,
                        bytes_per_row: Some(stride),
                        rows_per_image: None,
                    },
                },
                wgpu::Extent3d {
                    width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
        }
        textures.turn.wait(textures.submit(encoder))?;
        let (send, mapped) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| _ = send.send(result));
        gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
        mapped.recv()??;
        {
            let bytes = buffer.get_mapped_range(..)?;
            let used = (stride * rows) as usize;
            let rows = std::array::from_fn(|i| &bytes[part as usize * i..][..used]);
            take(rows, stride as usize);
        }
        buffer.unmap();
    }
    Ok(())
}

// Undo what the shader does to the light of a pixel in sRGB.
fn divide(channel: u8, alpha: u8) -> u8 {
    let srgb = f32::from(channel) / 255.;
    let light = if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    };
    let light = light * 255. / f32::from(alpha);
    let srgb = if light <= 0.0031308 {
        light * 12.92
    } else {
        1.055 * light.powf(1. / 2.4) - 0.055
    };
    (srgb * 255.).round() as u8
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

/// Source pixels in sRGB, with their light multiplied by alpha.
pub struct Bitmap {
    texture: wgpu::Texture,
    // Blend neighboring pixels when enlarged. Otherwise each stays distinct.
    smooth: bool,
    // Counts the frames of a video.
    version: AtomicU32,
}

impl Bitmap {
    pub fn size(&self) -> Vec2 {
        vec2(self.texture.width() as f32, self.texture.height() as f32)
    }

    /// Whether it has shown anything yet.
    pub fn written(&self) -> bool {
        self.version.load(Ordering::Relaxed) > 0
    }

    pub(super) fn pixels(&self, textures: &Textures, cancel: Cancel) -> Result<Vec<u8>> {
        let row = 4 * self.texture.width() as usize;
        let mut pixels = Vec::with_capacity(row * self.texture.height() as usize);
        read(textures, [self], cancel, |[rows], stride| {
            for padded in rows.chunks(stride) {
                pixels.extend_from_slice(&padded[..row]);
            }
        })?;
        Ok(pixels)
    }

    /// Read it back, with the color of each pixel independent of its alpha.
    pub fn image(&self, textures: &Textures, cancel: Cancel) -> Result<image::RgbaImage> {
        let (width, height) = (self.texture.width(), self.texture.height());
        let mut pixels = self.pixels(textures, cancel)?;
        for [color @ .., alpha] in pixels.as_chunks_mut::<4>().0 {
            if !matches!(alpha, 0 | 255) {
                for channel in color {
                    *channel = divide(*channel, *alpha);
                }
            }
        }
        image::RgbaImage::from_raw(width, height, pixels).context("Invalid image")
    }
}

#[derive(Clone)]
pub struct Textures {
    pub gpu: RenderState,
    premultiply: wgpu::RenderPipeline,
    premultiply_light: wgpu::RenderPipeline,
    area: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    turn: Turn<wgpu::CommandBuffer>,
}

impl Textures {
    pub fn new(ctx: egui::Context, gpu: RenderState) -> Self {
        let draw = |fragment, format, blend| {
            pipeline(
                &gpu.device,
                wgpu::include_wgsl!("image.wgsl"),
                "cover",
                fragment,
                &[],
                wgpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: if blend.is_some() {
                        wgpu::ColorWrites::COLOR
                    } else {
                        wgpu::ColorWrites::ALL
                    },
                },
            )
        };
        // Multiply the color by its alpha in place without a second texture.
        // An sRGB target blends in linear light.
        let premultiply = |format| {
            let blend = wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::DstAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent::REPLACE,
            };
            draw("zero", format, Some(blend))
        };
        Self {
            premultiply: premultiply(TextureFormat::Rgba8Unorm),
            premultiply_light: premultiply(TextureFormat::Rgba8UnormSrgb),
            area: draw("area", TextureFormat::Rgba8Unorm, None),
            sampler: gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            turn: Turn::new(ctx),
            gpu,
        }
    }

    fn submit(&self, encoder: wgpu::CommandEncoder) -> u64 {
        let submit = |work| _ = self.gpu.queue.submit(work);
        self.turn.hand(encoder.finish(), submit)
    }

    /// Hand over what other threads have prepared.
    pub fn take_turn(&self) {
        self.turn.take(|work| _ = self.gpu.queue.submit(work));
    }

    /// Before waiting for the threads that prepare more.
    pub fn close(&self) {
        self.turn.close();
    }

    // Vello runs in compute shaders. A processor draws faster with resvg,
    // without compiling those shaders first.
    pub fn compute(&self) -> bool {
        let info = self.gpu.adapter.get_info();
        info.device_type != wgpu::DeviceType::Cpu && info.backend != wgpu::Backend::Gl
    }

    /// The longest side of a texture, which also has to fit in memory.
    pub fn largest(&self) -> u32 {
        self.gpu.device.limits().max_texture_dimension_2d.min(8192)
    }

    /// An empty bitmap to write video frames to.
    pub fn blank(&self, w: u32, h: u32, smooth: bool) -> Bitmap {
        let usage =
            TextureUsages::COPY_DST | TextureUsages::COPY_SRC | TextureUsages::RENDER_ATTACHMENT;
        Bitmap {
            texture: texture(&self.gpu, w, h, TextureFormat::Rgba8UnormSrgb, usage),
            smooth,
            version: AtomicU32::new(0),
        }
    }

    pub fn bitmap(&self, w: u32, h: u32, pixels: &[u8], smooth: bool) -> Bitmap {
        let bitmap = self.blank(w, h, smooth);
        self.write(&bitmap, pixels, false);
        bitmap
    }

    /// Replace what a bitmap shows.
    pub fn write(&self, bitmap: &Bitmap, pixels: &[u8], opaque: bool) {
        upload(&self.gpu.queue, &bitmap.texture, pixels);
        if !opaque {
            let view = bitmap.texture.create_view(&Default::default());
            self.pass(&view, &self.premultiply_light, None, None);
        }
        bitmap.version.fetch_add(1, Ordering::Relaxed);
    }

    fn pass(
        &self,
        view: &wgpu::TextureView,
        pipeline: &wgpu::RenderPipeline,
        bindings: Option<&wgpu::BindGroup>,
        area: Option<egui::Rect>,
    ) {
        let gpu = &self.gpu;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Draw image"),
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
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bindings, &[]);
            if let Some(area) = area {
                let [x, y] = [area.min.x as u32, area.min.y as u32];
                pass.set_scissor_rect(x, y, area.width() as u32, area.height() as u32);
            }
            pass.draw(0..3, 0..1);
        }
        self.submit(encoder);
    }

    // Place the image at `origin` and give it `size`, in pixels of the target.
    // `area` limits what it may change.
    fn sample(
        &self,
        bitmap: &Bitmap,
        target: &wgpu::TextureView,
        origin: Vec2,
        size: Vec2,
        area: Option<egui::Rect>,
    ) {
        let device = &self.gpu.device;
        let source = &bitmap.texture;
        let scale = bitmap.size() / size;
        // Averaging a whole texel or more blends neighbors when enlarged.
        let least = if bitmap.smooth { 1. } else { 0. };
        let place = [origin.x, origin.y, scale.x, scale.y, least, 0., 0., 0.];
        let place = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Image placement"),
            contents: place.map(f32::to_ne_bytes).as_flattened(),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Image"),
            layout: &self.area.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &source.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: place.as_entire_binding(),
                },
            ],
        });
        self.pass(target, &self.area, Some(&bindings), area);
    }
}

struct Frame {
    // What the target shows, so repaints and wipe gestures can reuse it.
    picture: Weak<Picture>,
    version: u32,
    origin: Vec2,
    size: Vec2,
    target: wgpu::TextureView,
    texture: Texture,
}

pub struct Frames {
    textures: Textures,
    // Compiling the shaders takes a moment, so wait for the first vector.
    renderer: Option<vello::Renderer>,
    slots: HashMap<usize, Frame>,
}

impl Frames {
    pub(super) fn new(textures: Textures) -> Self {
        Self {
            textures,
            renderer: None,
            slots: HashMap::new(),
        }
    }

    fn draw_vector(
        &mut self,
        target: &wgpu::TextureView,
        vector: &Vector,
        origin: Vec2,
        scale: Vec2,
    ) -> Result<()> {
        let all = target.texture();
        let size = vec2(all.width() as f32, all.height() as f32);
        let pieces = vector.pieces(size, origin, scale);
        for &piece in &pieces {
            let scene = vector.piece(piece, origin, scale);
            if pieces.len() == 1 {
                self.draw_scene(target, &scene)?;
                continue;
            }
            let gpu = &self.textures.gpu;
            let usage = TextureUsages::STORAGE_BINDING | TextureUsages::COPY_SRC;
            let [w, h] = [piece.width() as u32, piece.height() as u32];
            let part = texture(gpu, w, h, TextureFormat::Rgba8Unorm, usage);
            self.draw_scene(&part.create_view(&Default::default()), &scene)?;
            let gpu = &self.textures.gpu;
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_texture(
                part.as_image_copy(),
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d {
                        x: piece.left() as u32,
                        y: piece.top() as u32,
                        z: 0,
                    },
                    ..all.as_image_copy()
                },
                part.size(),
            );
            self.textures.submit(encoder);
        }
        self.textures
            .pass(target, &self.textures.premultiply, None, None);
        Ok(())
    }

    fn draw_scene(&mut self, target: &wgpu::TextureView, scene: &vello::Scene) -> Result<()> {
        let gpu = &self.textures.gpu;
        if self.renderer.is_none() {
            self.renderer = Some(vello::Renderer::new(
                &gpu.device,
                vello::RendererOptions {
                    use_cpu: false,
                    antialiasing_support: vello::AaSupport::area_only(),
                    ..Default::default()
                },
            )?);
        }
        self.renderer.as_mut().unwrap().render_to_texture(
            &gpu.device,
            &gpu.queue,
            scene,
            target,
            &vello::RenderParams {
                width: target.texture().width(),
                height: target.texture().height(),
                base_color: vello::peniko::Color::TRANSPARENT,
                antialiasing_method: vello::AaConfig::Area,
            },
        )?;
        Ok(())
    }

    /// Draw the part of the image inside `crop`. Both are in points.
    pub fn draw(
        &mut self,
        slot: usize,
        picture: &Arc<Picture>,
        image: egui::Rect,
        crop: egui::Rect,
        ppp: f32,
    ) -> Result<TextureId> {
        let extent = crop.size() * ppp;
        let longest = extent.x.max(extent.y);
        let samples = match picture.pixels {
            Pixels::Vector(..) if longest.round() <= MAX_EDGE as f32 / 2. => 2.,
            Pixels::Vector(..) => (self.textures.largest() as f32 / longest).min(1.),
            _ => 1.,
        };
        let pixels = (extent * samples).round().max(Vec2::splat(1.));
        let [w, h] = [pixels.x as u32, pixels.y as u32];
        let ratio = pixels / crop.size();
        let origin = (image.min - crop.min) * ratio;
        let size = image.size() * ratio;
        let version = match &picture.pixels {
            Pixels::Bitmap(bitmap) => bitmap.version.load(Ordering::Relaxed),
            Pixels::Preview(preview) => preview.version.load(Ordering::Acquire),
            Pixels::Vector(..) => 0,
        };

        let mut frame = self
            .slots
            .remove(&slot)
            .filter(|f| f.target.texture().width() == w && f.target.texture().height() == h)
            .unwrap_or_else(|| {
                let gpu = &self.textures.gpu;
                let mut usage = TextureUsages::RENDER_ATTACHMENT;
                if self.textures.compute() {
                    usage |= TextureUsages::STORAGE_BINDING | TextureUsages::COPY_DST;
                }
                let target = texture(gpu, w, h, TextureFormat::Rgba8Unorm, usage)
                    .create_view(&Default::default());
                Frame {
                    picture: Weak::new(),
                    version,
                    origin,
                    size,
                    texture: Texture::register(gpu, &target),
                    target,
                }
            });
        let weak = Arc::downgrade(picture);
        if !frame.picture.ptr_eq(&weak)
            || (frame.version, frame.origin, frame.size) != (version, origin, size)
        {
            let target = &frame.target;
            match &picture.pixels {
                Pixels::Bitmap(bitmap) => {
                    self.textures.sample(bitmap, target, origin, size, None);
                }
                Pixels::Preview(preview) => {
                    let bitmap = preview.bitmap.lock().unwrap().clone();
                    self.textures.sample(&bitmap, target, origin, size, None);
                    let detail = preview.detail.lock().unwrap().clone();
                    if let Some(detail) = detail {
                        let scale = size / picture.size;
                        let origin = origin + detail.area.min.to_vec2() * scale;
                        let size = detail.area.size() * scale;
                        // Only where it covers all of a pixel.
                        let area = egui::Rect::from_min_size(origin.to_pos2(), size);
                        let area = egui::Rect::from_min_max(area.min.ceil(), area.max.floor());
                        let all = egui::Rect::from_min_size(egui::Pos2::ZERO, pixels);
                        let area = area.intersect(all);
                        if area.is_positive() {
                            let bitmap = &detail.bitmap;
                            self.textures
                                .sample(bitmap, target, origin, size, Some(area));
                        }
                    }
                }
                Pixels::Vector(vector) => {
                    self.draw_vector(target, vector, origin, size / picture.size)?;
                }
            }
            frame.picture = weak;
            (frame.version, frame.origin, frame.size) = (version, origin, size);
        }
        let id = frame.texture.id;
        self.slots.insert(slot, frame);
        Ok(id)
    }

    pub fn textures(&self) -> &Textures {
        &self.textures
    }

    /// Free what is no longer on screen.
    pub fn keep(&mut self, shown: impl Fn(usize) -> bool) {
        self.slots.retain(|slot, _| shown(*slot));
    }
}

#[test]
fn a_translucent_pixel_is_read_as_it_was_written() {
    // As image.wgsl does it, with light in linear steps.
    for (light, alpha, premultiplied) in [(255, 128, 188), (0, 90, 0), (188, 128, 137)] {
        assert!(divide(premultiplied, alpha).abs_diff(light) <= 1);
    }
}
