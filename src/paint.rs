use crate::theme::*;
use eframe::{
    egui::{emath::GuiRounding, epaint::PaintCallbackInfo, *},
    egui_wgpu::{Callback, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor},
};

fn pipeline(
    device: &wgpu::Device,
    vertex: &str,
    fragment: &str,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    target: wgpu::ColorTargetState,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::include_wgsl!("foil.wgsl"));
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some(vertex),
            buffers,
            compilation_options: Default::default(),
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some(fragment),
            targets: &[Some(target)],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Multiply destination RGB by its alpha in place without a second texture.
pub fn premultiply(device: &wgpu::Device) -> wgpu::RenderPipeline {
    pipeline(
        device,
        "cover",
        "zero",
        &[],
        wgpu::ColorTargetState {
            format: wgpu::TextureFormat::Rgba8Unorm,
            blend: Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::DstAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent::REPLACE,
            }),
            write_mask: wgpu::ColorWrites::COLOR,
        },
    )
}

// At most one active selection per group. The shader also uses the instance
// index to tell tabs from the file and picker rows.
#[derive(Clone, Copy)]
pub enum Surface {
    File,
    Picker,
    TreeTab,
    ModeTab,
    Field,
}
const STRIDE: u64 = 6 * 4;

// One transient timestamp per list. Scrolling the same selection never
// restarts the sweep. Rapid navigation and held arrows leave it still.
fn sweep(ctx: &Context, surface: Surface, selected: Id) -> f32 {
    let key = Id::unique(("selection light", surface as u32));
    let (now, repeat) = ctx.input(|i| {
        (
            i.time,
            i.raw
                .events
                .iter()
                .filter_map(crate::keys::press)
                .any(|(_, _, repeat)| repeat),
        )
    });
    let phase = ctx.data_mut(|d| {
        let (last, start, moving) = d.get_temp_mut_or(key, (selected, 0., false));
        if *last != selected {
            *moving = !repeat && now - *start > 0.10;
            *last = selected;
            *start = now;
        }
        if *moving {
            ((now - *start) / 0.25).clamp(0., 1.) as f32
        } else {
            1.
        }
    });
    if phase < 1. {
        ctx.request_repaint_after_secs(1. / 120.);
    }
    phase
}

#[derive(Clone)]
pub struct Foil {
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
}

impl Foil {
    pub fn new(gpu: &RenderState) -> Self {
        let pipeline = pipeline(
            &gpu.device,
            "strip",
            if gpu.target_format.is_srgb() {
                "foil_srgb"
            } else {
                "foil"
            },
            &[Some(wgpu::VertexBufferLayout {
                array_stride: STRIDE,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32, 2 => Float32],
            })],
            wgpu::ColorTargetState {
                format: gpu.target_format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            },
        );
        let instances = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Selection rectangles"),
            size: STRIDE * (Surface::Field as u64 + 1),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            instances,
        }
    }
    fn shape(&self, surface: Surface, rect: Rect, phase: f32) -> Shape {
        Callback::new_paint_callback(
            rect,
            Draw {
                foil: self.clone(),
                rect,
                surface,
                phase,
            },
        )
        .into()
    }
    pub fn tab(
        &self,
        ui: &mut Ui,
        surface: Surface,
        title: &str,
        active: bool,
        sense: Sense,
    ) -> Response {
        let backdrop = ui.painter().add(Shape::Noop);
        let button = Button::new(label(title, if active { FG } else { DIM }))
            .stroke(Stroke::NONE)
            .min_size(vec2(0., 27.))
            .sense(sense);
        let response = ui.add(if active {
            button.fill(Color32::TRANSPARENT)
        } else {
            button.frame_when_inactive(false)
        });
        if active {
            let bounds =
                Rect::from_x_y_ranges(response.rect.shrink(2.).x_range(), ui.max_rect().y_range());
            ui.painter().set(backdrop, self.shape(surface, bounds, 1.));
        }
        response
    }
    pub fn row(
        &self,
        p: &Painter,
        surface: Surface,
        rect: Rect,
        selected: Option<Id>,
        hovered: bool,
    ) -> RowInk {
        if let Some(selected) = selected {
            p.add(self.shape(surface, rect, sweep(p.ctx(), surface, selected)));
            SELECTED
        } else {
            if hovered {
                let radius = if matches!(surface, Surface::File | Surface::Field) {
                    0
                } else {
                    4
                };
                p.rect_filled(rect, radius, HOVER);
            }
            NORMAL
        }
    }
}

struct Draw {
    foil: Foil,
    rect: Rect,
    surface: Surface,
    phase: f32,
}

impl CallbackTrait for Draw {
    fn prepare(
        &self,
        _: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        _: &mut wgpu::CommandEncoder,
        _: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let r = self.rect.round_to_pixels(screen.pixels_per_point);
        let data = [
            r.left(),
            r.top(),
            r.width(),
            r.height(),
            screen.pixels_per_point,
            self.phase,
        ];
        queue.write_buffer(
            &self.foil.instances,
            self.surface as u64 * STRIDE,
            data.map(f32::to_ne_bytes).as_flattened(),
        );
        Vec::new()
    }
    fn paint(
        &self,
        _: PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _: &CallbackResources,
    ) {
        let i = self.surface as u32;
        pass.set_pipeline(&self.foil.pipeline);
        pass.set_vertex_buffer(0, self.foil.instances.slice(..));
        pass.draw(0..3, i..i + 1);
    }
}
