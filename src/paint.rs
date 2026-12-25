use crate::theme::*;
use eframe::{
    egui::{emath::GuiRounding, epaint::PaintCallbackInfo, *},
    egui_wgpu::{Callback, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor},
};

pub fn pipeline(
    device: &wgpu::Device,
    shader: wgpu::ShaderModuleDescriptor,
    vertex: &str,
    fragment: &str,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    target: wgpu::ColorTargetState,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(shader);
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

// At most one active selection per group. The shader also uses the instance
// index to tell tabs from the file and picker rows.
#[derive(Clone, Copy)]
pub enum Surface {
    File,
    Picker,
    TreeTab,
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
        ctx.request_repaint();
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
            wgpu::include_wgsl!("foil.wgsl"),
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
    /// A tab as tall as its strip. Hovering lights the area that selecting fills.
    pub fn tab(&self, ui: &mut Ui, title: &str, active: bool) -> Response {
        let backdrop = ui.painter().add(Shape::Noop);
        let response = ui.add(
            Button::new(label(title, if active { FG } else { DIM }))
                .stroke(Stroke::NONE)
                .fill(Color32::TRANSPARENT)
                .min_size(vec2(0., ui.max_rect().height())),
        );
        let rect = response.rect;
        if active {
            ui.painter()
                .set(backdrop, self.shape(Surface::TreeTab, rect, 1.));
        } else if response.hovered() || response.has_focus() {
            ui.painter()
                .set(backdrop, Shape::rect_filled(rect, 0, HOVER));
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
